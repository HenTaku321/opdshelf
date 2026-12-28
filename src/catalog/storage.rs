use super::*;
use crate::{metadata, paths, progress};
use md5::{Digest, Md5};
use reqwest::{Client, RequestBuilder};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use tokio::io::AsyncWriteExt;

#[derive(Clone)]
pub struct Dav {
    url: String,
    client: Client,
    user: String,
    password: String,
}
impl Dav {
    pub fn from_env() -> Result<Option<Self>> {
        let Some(url) = env("WEBDAV_URL") else { return Ok(None) };
        check_url(&url)?;
        Ok(Some(Self {
            url: format!("{}/", url.trim_end_matches('/')),
            client: http()?,
            user: env("WEBDAV_USER").unwrap_or_default(),
            password: env("WEBDAV_PASSWORD").unwrap_or_default(),
        }))
    }
    pub fn request(&self, method: &str, path: &str) -> Result<RequestBuilder> {
        ensure!(
            path.is_empty() || paths::sanitize(path).as_deref() == Some(path),
            "无效路径"
        );
        let mut r = self
            .client
            .request(method.parse()?, format!("{}{}", self.url, paths::url_encode(path)));
        if !self.user.is_empty() {
            r = r.basic_auth(&self.user, Some(&self.password))
        }
        Ok(r)
    }
    async fn list(&self, s: &Service, scan: &str) -> Result<()> {
        s.db.run(|c| {
            c.execute("DELETE FROM listing", [])?;
            Ok(())
        })?;
        let mut dirs = vec![String::new()];
        let prefix = reqwest::Url::parse(&self.url)?.path().to_owned();
        while let Some(dir) = dirs.pop() {
            let req=self.request("PROPFIND",&dir)?.header("Depth","1").header("Content-Type","application/xml").body(r#"<propfind xmlns="DAV:"><prop><resourcetype/><getcontentlength/><getlastmodified/><getetag/></prop></propfind>"#);
            let response = req.send().await?;
            ensure!(response.status().as_u16() == 207, "WebDAV 目录读取失败");
            let xml = bounded(response, 5 * 1024 * 1024).await?;
            let tree = roxmltree::Document::parse(std::str::from_utf8(&xml)?)?;
            let mut seen = false;
            for r in tree.descendants().filter(|n| n.has_tag_name("response")) {
                let prop = |name: &str| r.descendants().find(|n| n.has_tag_name(name)).and_then(|n| n.text());
                let href = reqwest::Url::parse(&self.url)?.join(prop("href").context("missing href")?)?;
                let raw = href.path().trim_end_matches('/');
                if raw == prefix.trim_end_matches('/') {
                    seen = true;
                    continue;
                }
                let path = percent_encoding::percent_decode_str(raw.strip_prefix(&prefix).context("目录范围异常")?)
                    .decode_utf8()?
                    .into_owned();
                if path == dir {
                    seen = true;
                    continue;
                }
                if paths::sanitize(&path).as_deref() != Some(&path) {
                    continue;
                }
                ensure!(paths::parent(&path) == dir, "WebDAV Depth 异常");
                ensure!(
                    prop("status").is_some_and(|x| x.contains(" 200")),
                    "WebDAV 属性读取失败"
                );
                if r.descendants().any(|x| x.has_tag_name("collection")) {
                    dirs.push(path);
                    continue;
                }
                if !s.app.library.is_allowed(&path) {
                    continue;
                }
                let size: i64 = prop("getcontentlength").context("missing size")?.parse()?;
                let mtime = prop("getlastmodified")
                    .and_then(|v| chrono::DateTime::parse_from_rfc2822(v).ok())
                    .map_or(0, |d| d.timestamp());
                let stamp = prop("getetag")
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{mtime}:{path}"));
                ensure!(size >= 0, "invalid WebDAV length");
                s.db.run(|c| {
                    c.execute("INSERT INTO listing VALUES(?,?,?,?)", params![path, stamp, size, mtime])?;
                    Ok(())
                })?;
            }
            ensure!(seen, "不完整的 WebDAV 响应");
        }
        // Wait for the entire tree, including every subfolder, before inferring moves.
        let worker = s.clone();
        let key = scan.to_owned();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut after = String::new();
            loop {
                let page = worker.db.run(|c| {
                    db::rows(
                        c,
                        "SELECT json_array(path,stamp,size,mtime) FROM listing WHERE path>? ORDER BY path LIMIT 100",
                        [&after],
                    )
                })?;
                if page.is_empty() {
                    break;
                }
                for row in page {
                    after = row[0].as_str().unwrap().to_owned();
                    register(
                        &worker,
                        Entry {
                            source: "dav",
                            path: &after,
                            stamp: row[1].as_str().unwrap(),
                            size: row[2].as_i64().unwrap(),
                            mtime: row[3].as_i64().unwrap(),
                        },
                        &key,
                        None,
                    )?;
                }
            }
            Ok(())
        })
        .await??;
        Ok(())
    }
}
pub async fn bounded(mut r: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut out = vec![];
    while let Some(bytes) = r.chunk().await? {
        ensure!(bytes.len() + out.len() <= limit, "响应超出限制");
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}
pub fn stamp(m: &fs::Metadata) -> String {
    format!("{}:{}:{}:{}", m.dev(), m.ino(), m.mtime(), m.mtime_nsec())
}
pub fn local(root: &Path, rel: &str) -> Result<PathBuf> {
    let p = paths::resolve(root, rel).context("无效路径")?.canonicalize()?;
    ensure!(p.starts_with(root.canonicalize()?) && p.is_file(), "文件不可用");
    Ok(p)
}
pub(super) struct Entry<'a> {
    pub source: &'a str,
    pub path: &'a str,
    pub stamp: &'a str,
    pub size: i64,
    pub mtime: i64,
}
pub(super) fn register(s: &Service, entry: Entry<'_>, scan: &str, parent: Option<&str>) -> Result<String> {
    let Entry {
        source,
        path,
        stamp,
        size,
        mtime,
    } = entry;
    let existing = s.db.run(|c| {
        let old: Option<(String, String, i64)> = c
            .query_row(
                "SELECT id,stamp,size FROM files WHERE source=? AND path=? AND present=1",
                params![source, path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((fid, version, len)) = old {
            if version == stamp && len == size {
                c.execute("INSERT OR IGNORE INTO seen VALUES(?,?)", params![scan, fid])?;
                return Ok(Some(fid));
            }
        }
        Ok(None)
    })?;
    if let Some(fid) = existing {
        return Ok(fid);
    }
    let (mut meta, doc) = if source == "local" {
        let p = local(&s.app.config.books_dir, path)?;
        let mut m = metadata::read_metadata(&p);
        if let Some(edit) = s.app.library.store().get(path) {
            edit.apply(&mut m);
        }
        (m, Some(progress::partial_md5(&p)?))
    } else {
        (metadata::BookMeta::default(), None)
    };
    let has_cover = meta.cover.is_some();
    meta.description = meta.description.map(|x| x.chars().take(4000).collect());
    // A restore can change inode and device without changing the contents. Verify the
    // previous full digest before retaining the exact file identity across a restore.
    if source == "local" && parent.is_none() {
        let previous=s.db.run(|c| Ok(c.query_row("SELECT id,sha FROM files WHERE source='local' AND path=? AND present=1 AND doc=? AND size=? AND sha IS NOT NULL",params![path,doc,size],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?))?;
        if let Some((fid, sha)) = previous {
            let mut reader = fs::File::open(local(&s.app.config.books_dir, path)?)?;
            let mut digest = sha2::Sha256::new();
            std::io::copy(&mut reader, &mut digest)?;
            if format!("{:x}", digest.finalize()) == sha {
                s.db.run(|c| {
                    let tx = c.transaction()?;
                    tx.execute(
                        "UPDATE files SET stamp=?,modified=? WHERE id=?",
                        params![stamp, mtime, fid],
                    )?;
                    tx.execute("INSERT OR IGNORE INTO seen VALUES(?,?)", params![scan, fid])?;
                    tx.commit()?;
                    Ok(())
                })?;
                return Ok(fid);
            }
        }
    }
    let mut data = serde_json::to_value(&meta)?;
    data["title"] = json!(meta.title.unwrap_or_else(|| paths::stem(path)));
    data["tags"] = json!(meta.subjects);
    data["shelves"] = json!([]);
    data["status"] = json!("unread");
    data["favorite"] = json!(false);
    if let Some(d) = &doc {
        if let Some(record) = s.app.progress.current(d) {
            data["progress"] = json!(record.percentage);
            if let Some((status, _)) = crate::opds::effective_status(&record, s.app.marks.get(d).as_ref()) {
                data["status"] = json!(status.as_str());
            }
        }
        if s.app.marks.get(d).is_some_and(|m| m.state == crate::marks::State::Read) {
            data["status"] = json!("finished");
        }
    }
    let digest = format!("{:x}", Md5::digest(paths::file_name(path)));
    s.db.run(|c| {
        let tx=c.transaction()?;
        let old: Option<(String,String,Option<String>,i64)>=tx.query_row(
            "SELECT id,book,doc,size FROM files WHERE source=? AND path=? AND present=1",
            params![source,path], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        if let Some((fid,book,_,_))=&old {
            tx.execute("UPDATE files SET present=0 WHERE id=?",[fid])?;
            db::touch(&tx,book)?;
        }
        let matches=db::rows(&tx,
          "SELECT json_array(id,book,path,present) FROM files WHERE source=? AND stamp=? AND size=? AND (doc IS ? OR source='dav') ORDER BY present DESC LIMIT 2",
          params![source,stamp,size,doc])?;
        if matches.len()==1 && parent.is_none() {
            let prev=&matches[0];let name=prev[2].as_str().unwrap();
            let moved=if source=="local" {
                !s.app.config.books_dir.join(name).try_exists()?
            } else {
                stamp.starts_with('"') && tx.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM listing WHERE path=?) AND (SELECT count(*) FROM listing WHERE stamp=? AND size=?)=1",
                    params![name,stamp,size],|r|r.get::<_,bool>(0))?
            };
            if (prev[3]==0 && name==path) || moved {
                let fid=prev[0].as_str().unwrap().to_string();
                tx.execute("UPDATE files SET path=?,filename_md5=?,present=1,modified=? WHERE id=?",params![path,digest,mtime,fid])?;
                db::touch(&tx,prev[1].as_str().unwrap())?;
                tx.execute("INSERT OR IGNORE INTO seen VALUES(?,?)",params![scan,fid])?;
                tx.commit()?;return Ok(fid);
            }
        }
        let same_doc=old.as_ref().filter(|(_,_,d,n)|doc.is_some() && *d==doc && *n==size);
        let book=parent.map(str::to_string).or_else(||same_doc.map(|o|o.1.clone())).unwrap_or_else(id);
        let fid=id();
        tx.execute("INSERT OR IGNORE INTO books(id,meta,added) VALUES(?,?,?)",params![book,data,mtime])?;
        tx.execute("INSERT INTO files(id,book,path,source,stamp,size,modified,format,doc,filename_md5,cover) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
             params![fid,book,path,source,stamp,size,mtime,paths::extension(path).to_uppercase(),doc,digest,has_cover])?;
        if parent.is_some(){db::touch(&tx,&book)?;}
        tx.execute("INSERT OR IGNORE INTO seen VALUES(?,?)",params![scan,fid])?;
        tx.commit()?;
        Ok(fid)
    })
}
pub fn register_local(s: &Service, path: &str, parent: Option<&str>) -> Result<String> {
    let m = local(&s.app.config.books_dir, path)?.metadata()?;
    register(
        s,
        Entry {
            source: "local",
            path,
            stamp: &stamp(&m),
            size: m.len() as i64,
            mtime: m.mtime(),
        },
        "upload",
        parent,
    )
}
fn scan_local(s: &Service, scan: &str) -> Result<()> {
    let root = &s.app.config.books_dir;
    ensure!(root.is_dir(), "书库目录不可用");
    for e in walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .filter_entry(|e| !paths::is_ignored(&e.file_name().to_string_lossy()))
    {
        let e = e?;
        if !e.file_type().is_file() {
            continue;
        }
        let path = e.path().strip_prefix(root)?.to_str().context("invalid UTF-8 path")?;
        if !s.app.library.is_allowed(path) {
            continue;
        }
        let m = e.metadata()?;
        register(
            s,
            Entry {
                source: "local",
                path,
                stamp: &stamp(&m),
                size: m.len() as i64,
                mtime: m.mtime(),
            },
            scan,
            None,
        )?;
    }
    Ok(())
}
pub async fn scan(s: &Service) -> Result<()> {
    let _guard = s.scan.try_lock().map_err(|_| anyhow!("正在扫描"))?;
    let token = id();
    let worker = s.clone();
    let key = token.clone();
    s.db.run(|c| {
        c.execute("DELETE FROM seen", [])?;
        Ok(())
    })?;
    tokio::task::spawn_blocking(move || scan_local(&worker, &key)).await??;
    finish(&s.db, "local", &token)?;
    if let Some(dav) = &s.dav {
        dav.list(s, &token).await?;
        finish(&s.db, "dav", &token)?;
    }
    Ok(())
}
fn finish(db: &Db, source: &str, scan: &str) -> Result<()> {
    db.run(|c|{let tx=c.transaction()?;
    tx.execute("UPDATE books SET meta=meta WHERE id IN(SELECT book FROM files WHERE present AND source=? AND id NOT IN (SELECT fid FROM seen WHERE scan=? OR scan='upload'))",params![source,scan])?;
    tx.execute("UPDATE files SET present=0 WHERE present AND source=? AND id NOT IN (SELECT fid FROM seen WHERE scan=? OR scan='upload')",params![source,scan])?;
    tx.commit()?;Ok(())})
}
pub fn file(c: &Connection, fid: &str) -> Result<Value> {
    Ok(c.query_row("SELECT json_object('id',id,'book',book,'path',path,'source',source,'format',format,'size',size,'stamp',stamp,'sha',sha,'doc',doc,'pinned',pinned) FROM files WHERE id=? AND present",[fid],|r|r.get(0))?)
}
fn file_id(f: &Value) -> Result<&str> {
    let fid = string(f, "id")?;
    ensure!(
        fid.len() == 32 && fid.bytes().all(|b| b.is_ascii_hexdigit()),
        "无效文件 ID"
    );
    Ok(fid)
}
pub(super) fn thumb_path(s: &Service, f: &Value) -> Result<PathBuf> {
    Ok(s.app
        .config
        .data_dir
        .join("thumbs")
        .join(format!("{}.jpg", file_id(f)?)))
}
pub fn cached(s: &Service, f: &Value) -> Result<PathBuf> {
    let fid = file_id(f)?;
    let ext = paths::extension(string(f, "path")?);
    ensure!(s.app.library.is_allowed(string(f, "path")?), "不支持此格式");
    Ok(s.app.config.data_dir.join("assets").join(format!("{fid}.{ext}")))
}
pub async fn fetch(s: &Service, f: &Value) -> Result<reqwest::Response> {
    let request = if f["source"] == "dav" && s.dav.is_some() {
        let mut r = s.dav.as_ref().unwrap().request("GET", string(f, "path")?)?;
        if let Some(etag) = f["stamp"].as_str().filter(|x| x.starts_with('"')) {
            r = r.header("If-Match", etag);
        }
        r
    } else {
        s.remote("GET", &format!("assets/{}", string(f, "id")?))?
    };
    let r = request.send().await?.error_for_status()?;
    ensure!(r.status() == 200, "远端下载失败");
    Ok(r)
}
pub async fn materialize(s: &Service, f: &Value, pin: bool) -> Result<PathBuf> {
    if f["source"] == "local" {
        let p = local(&s.app.config.books_dir, string(f, "path")?)?;
        ensure!(stamp(&p.metadata()?) == f["stamp"], "文件已变动，请重新扫描");
        return Ok(p);
    }
    let _guard = s.cache.lock().await;
    let p = cached(s, f)?;
    if !p.is_file() {
        let len = f["size"].as_u64().context("文件大小未知")?;
        if !pin {
            evict(s, len)?;
        }
        let mut req = fetch(s, f).await?;
        let temp = p.with_extension("part");
        let mut file = tokio::fs::File::create(&temp).await?;
        let mut bytes = 0;
        let mut hash = sha2::Sha256::new();
        while let Some(chunk) = req.chunk().await? {
            bytes += chunk.len() as u64;
            ensure!(bytes <= len, "文件大小异常");
            hash.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        ensure!(bytes == len, "文件不完整");
        if let Some(sha) = f["sha"].as_str() {
            ensure!(format!("{:x}", hash.finalize()) == sha, "哈希不匹配");
        }
        fs::rename(temp, &p)?;
    }
    if pin {
        s.db.run(|c| {
            c.execute("UPDATE files SET pinned=1 WHERE id=?", [string(f, "id")?])?;
            Ok(())
        })?;
    }
    Ok(p)
}
fn evict(s: &Service, len: u64) -> Result<()> {
    let cap = number("CACHE_MIB", 1024) * 1048576;
    ensure!(len <= cap, "文件超过缓存上限");
    let mut files = vec![];
    let mut used = len;
    for e in fs::read_dir(s.app.config.data_dir.join("assets"))? {
        let e = e?;
        let p = e.path();
        let fid = p.file_stem().unwrap().to_string_lossy();
        if s.db.run(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM files WHERE id=? AND pinned)",
                [&*fid],
                |r| r.get::<_, bool>(0),
            )?)
        })? {
            continue;
        }
        let m = e.metadata()?;
        used += m.len();
        files.push((m.modified()?, p, m.len()));
    }
    files.sort();
    for (_, p, size) in files {
        if used <= cap {
            break;
        }
        fs::remove_file(p)?;
        used -= size;
    }
    Ok(())
}
