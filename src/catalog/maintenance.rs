use super::*;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
};
use tokio::io::AsyncReadExt;

pub(super) fn report(c: &Connection) -> Result<Value> {
    let day = now() / 86400;
    Ok(
        json!({"paused":db::get(c,"paused")?.as_deref()==Some("1"),"bytes":db::get(c,&format!("read{day}"))?.unwrap_or_default(),
 "counts":db::rows(c,"SELECT json_array(health,count(*)) FROM files WHERE present GROUP BY health",[])?,
 "duplicates":db::rows(c,"SELECT json_object('hash',sha,'size',size,'count',count(*),'paths',substr(group_concat(path,' · '),1,1024)) FROM files WHERE present AND sha IS NOT NULL GROUP BY sha,size HAVING count(*)>1 LIMIT 100",[])?,
 "similar":db::rows(c,"SELECT json_array(title,count(*)) FROM books b WHERE EXISTS(SELECT 1 FROM files WHERE book=b.id AND present=1) GROUP BY title,meta->>'authors' HAVING count(*)>1 LIMIT 50",[])?,
 "problems":db::rows(c,"SELECT json_array(path,health) FROM files WHERE present AND health NOT IN ('pending','ok','hashed') LIMIT 100",[])?}),
    )
}
pub(super) fn change(c: &Connection, v: &Value) -> Result<Value> {
    match string(v, "action")? {
        "pause" => db::set(c, "paused", "1")?,
        "resume" => db::set(c, "paused", "0")?,
        "recheck" => {
            c.execute("UPDATE files SET checked=0,health='pending' WHERE present", [])?;
        }
        _ => bail!("未知操作"),
    };
    report(c)
}
pub(super) fn epub(path: &Path, deep: bool) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)?;
    spine(&mut zip, deep)?;
    Ok(())
}
pub(super) fn spine(zip: &mut zip::ZipArchive<std::fs::File>, deep: bool) -> Result<Vec<String>> {
    let mut xml = String::new();
    zip.by_name("META-INF/container.xml")?
        .take(128 * 1024)
        .read_to_string(&mut xml)?;
    let tree = roxmltree::Document::parse(&xml)?;
    let opf = tree
        .descendants()
        .find_map(|n| n.attribute("full-path"))
        .context("missing OPF")?;
    let mut text = String::new();
    zip.by_name(opf)?.take(2 * 1024 * 1024).read_to_string(&mut text)?;
    let tree = roxmltree::Document::parse(&text)?;
    let items = tree
        .descendants()
        .filter(|n| n.has_tag_name("item"))
        .filter_map(|n| Some((n.attribute("id")?, n.attribute("href")?)))
        .collect::<std::collections::HashMap<_, _>>();
    let base = reqwest::Url::parse("https://epub.invalid/")?.join(opf)?;
    let mut sections = Vec::new();
    let check = |href: &str| -> Result<String> {
        let url = base.join(href)?;
        let name = percent_encoding::percent_decode_str(url.path().trim_start_matches('/')).decode_utf8()?;
        ensure!(zip.index_for_name(&name).is_some(), "missing resource");
        Ok(name.into_owned())
    };
    for n in tree.descendants().filter(|n| n.has_tag_name("itemref")) {
        sections.push(check(
            items
                .get(n.attribute("idref").context("missing idref")?)
                .context("missing chapter")?,
        )?);
    }
    ensure!(!sections.is_empty(), "empty spine");
    if deep {
        for href in items.values().filter(|x| !x.contains("://")) {
            check(href)?;
        }
        let mut remaining = 2 * 1024 * 1024 * 1024u64;
        for i in 0..zip.len() {
            let mut e = zip.by_index(i)?;
            ensure!(e.size() <= remaining, "EPUB 解压超限");
            remaining -= e.size();
            std::io::copy(&mut e, &mut std::io::sink())?;
        }
    }
    Ok(sections)
}
pub(super) fn health(path: &Path, deep: bool) -> Result<&'static str> {
    match crate::paths::extension(&path.to_string_lossy()).as_str() {
        "epub" | "kepub" => Ok(if epub(path, deep).is_ok() { "ok" } else { "invalid_epub" }),
        "pdf" => {
            let mut file = std::fs::File::open(path)?;
            let len = file.metadata()?.len();
            let mut head = [0; 5];
            if len < 10 || file.read_exact(&mut head).is_err() || &head != b"%PDF-" {
                return Ok("invalid_pdf");
            }
            file.seek(SeekFrom::Start(len.saturating_sub(8192)))?;
            let mut tail = vec![];
            file.read_to_end(&mut tail)?;
            let tail = String::from_utf8_lossy(&tail);
            if !tail.contains("%%EOF") {
                return Ok("truncated");
            }
            if tail.contains("/Encrypt") {
                return Ok("encrypted");
            }
            if deep
                && !std::process::Command::new("qpdf")
                    .arg("--check")
                    .arg(path)
                    .output()?
                    .status
                    .success()
            {
                return Ok("pdf_warning");
            }
            Ok("ok")
        }
        _ => Ok("hashed"),
    }
}
async fn budget(s: &Service, n: u64) -> Result<()> {
    let rate = number("HASH_KIB_S", 1024).max(1) * 1024;
    let limit = number("HASH_DAILY_MIB", 2048) * 1048576;
    loop {
        let key = format!("read{}", now() / 86400);
        let allowed = s.db.run(|c| {
            let used = db::get(c, &key)?.and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
            if used + n > limit || db::get(c, "paused")?.as_deref() == Some("1") {
                return Ok(false);
            }
            db::set(c, &key, &(used + n).to_string())?;
            Ok(true)
        })?;
        if allowed {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    tokio::time::sleep(Duration::from_secs_f64(n as f64 / rate as f64)).await;
    Ok(())
}
async fn check(s: &Service, f: &Value) -> Result<()> {
    let fid = string(f, "id")?;
    let len = f["size"].as_u64().unwrap();
    let remote = f["source"] == "dav";
    let mut sha = Sha256::new();
    let p = if remote {
        let path = s.app.config.data_dir.join(".checking");
        let mut out = tokio::fs::File::create(&path).await?;
        let mut res = storage::fetch(s, f).await?;
        let mut size = 0;
        use tokio::io::AsyncWriteExt;
        while let Some(chunk) = res.chunk().await? {
            size += chunk.len() as u64;
            ensure!(size <= len, "数据超长");
            budget(s, chunk.len() as u64).await?;
            sha.update(&chunk);
            out.write_all(&chunk).await?;
        }
        ensure!(size == len, "文件不完整");
        out.flush().await?;
        drop(out);
        let named = path.with_extension(crate::paths::extension(string(f, "path")?));
        std::fs::rename(path, &named)?;
        named
    } else {
        let p = storage::materialize(s, f, false).await?;
        let mut reader = tokio::fs::File::open(&p).await?;
        let mut buf = vec![0; 65536];
        loop {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            budget(s, n as u64).await?;
            sha.update(&buf[..n]);
        }
        ensure!(storage::stamp(&p.metadata()?) == f["stamp"], "文件已更改");
        p
    };
    let hash = format!("{:x}", sha.finalize());
    let thumbnail = remote
        .then(|| storage::thumb_path(s, f))
        .transpose()?
        .map(|path| path.with_extension(crate::covers::CARD_CACHE));
    let store = s.app.library.store().clone();
    let cover_guard = if remote {
        Some(s.cover.clone().lock_owned().await)
    } else {
        None
    };
    let (mut status, doc, meta, cover) = tokio::task::spawn_blocking(move || -> Result<_> {
        let _guard = cover_guard;
        let result = (|| -> Result<_> {
            let status = health(&p, false)?;
            let doc = crate::progress::partial_md5(&p)?;
            let meta = remote.then(|| crate::metadata::read_metadata(&p));
            // Reuse the file already downloaded for hashing. Extracting a
            // cover is optional and must not invalidate the checksum result.
            let cover = thumbnail.map(|path| {
                path.is_file()
                    || meta
                        .as_ref()
                        .and_then(|m| m.cover.as_ref())
                        .and_then(|src| crate::covers::catalog_render(&store, &p, src))
                        .is_some_and(|bytes| crate::store::write_atomic(&path, &bytes).is_ok())
            });
            Ok((status, doc, meta, cover))
        })();
        if remote {
            std::fs::remove_file(p)?;
        }
        result
    })
    .await??;
    if f["sha"].is_string() && f["sha"] != hash {
        status = "hash_changed";
    }
    s.db.run(|c| {
        let tx = c.transaction()?;
        let book = string(f, "book")?;
        tx.execute(
            "UPDATE files SET sha=coalesce(sha,?),health=?,doc=?,cover=coalesce(?,cover),checked=unixepoch() WHERE id=? AND present",
            params![hash, status, doc, cover, fid],
        )?;
        if let Some(mut m) = meta {
            m.description = m.description.map(|x| x.chars().take(4000).collect());
            let mut data: Value = tx.query_row("SELECT meta FROM books WHERE id=?", [book], |r| r.get(0))?;
            let raw = serde_json::to_value(m)?;
            for (key, val) in raw.as_object().unwrap() {
                if !val.is_null()
                    && (data[key].is_null()
                        || data[key] == json!([])
                        || (key == "title" && data[key] == crate::paths::stem(string(f, "path")?)))
                {
                    data[key] = val.clone();
                }
            }
            tx.execute("UPDATE books SET meta=? WHERE id=?", params![data, book])?;
        } else {
            db::touch(&tx, book)?;
        }
        tx.commit()?;
        Ok(())
    })
}
pub(super) async fn run(s: Service) {
    loop {
        let next = s.db.run(|c| {
            if db::get(c, "paused")?.as_deref() == Some("1") {
                return Ok(None);
            }
            let fid: Option<String> = c
                .query_row("SELECT id FROM files WHERE present=1 AND checked=0 LIMIT 1", [], |r| {
                    r.get(0)
                })
                .optional()?;
            fid.map(|i| storage::file(c, &i)).transpose()
        });
        if let Ok(Some(f)) = next {
            if check(&s, &f).await.is_ok() {
                continue;
            }
            let _ = s.db.run(|c| {
                c.execute(
                    "UPDATE files SET health='unavailable',checked=unixepoch() WHERE id=?",
                    [string(&f, "id")?],
                )?;
                db::touch(c, string(&f, "book")?)
            });
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

pub(super) fn relink(c: &mut Connection, v: &Value) -> Result<Value> {
    let tx = c.transaction()?;
    let file = string(v, "file")?;
    let op = string(v, "action")?;
    if op == "candidates" {
        let term = v["q"].as_str().unwrap_or_default();
        return Ok(json!(db::rows(&tx,"SELECT json_object('file',n.id,'path',n.path,'book',n.book,'title',b.title,'verified',coalesce(n.sha=m.sha,0))
            FROM files m JOIN files n ON n.size=m.size AND n.format=m.format JOIN books b ON b.id=n.book
            WHERE m.id=?1 AND m.source='dav' AND NOT m.present AND n.source='dav' AND n.present AND n.book<>m.book
            AND (m.sha IS NULL OR n.sha IS NULL OR n.sha=m.sha) AND (m.doc IS NULL OR n.doc IS NULL OR n.doc=m.doc)
            AND instr(lower(n.path),lower(?2))>0 AND NOT EXISTS(SELECT 1 FROM dav_links WHERE file=n.id)
            ORDER BY n.sha=m.sha DESC,n.path LIMIT 50",params![file,term])?));
    }
    let (from, to): (String, String) = match op {
        "link" => {
            let missing = string(v, "missing")?;
            let pair: (String, String) = tx
                .query_row(
                    "SELECT n.book,m.book FROM files n,files m WHERE n.id=? AND m.id=? AND n.book=? AND m.book=?
               AND n.path=? AND n.source='dav' AND m.source='dav' AND n.present AND NOT m.present AND n.book<>m.book
               AND n.size=m.size AND n.format=m.format AND (m.sha IS NULL OR n.sha IS NULL OR n.sha=m.sha)
               AND (m.doc IS NULL OR n.doc IS NULL OR n.doc=m.doc)",
                    params![file, missing, string(v, "from")?, string(v, "to")?, string(v, "path")?],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .context("文件已变更或内容不一致，请刷新")?;
            tx.execute(
                "INSERT INTO dav_links VALUES(?,?,?,?)",
                params![file, pair.0, pair.1, missing],
            )?;
            pair
        }
        "undo" => tx.query_row(
            "DELETE FROM dav_links WHERE file=? RETURNING target,original",
            [file],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?,
        _ => bail!("未知合并操作"),
    };
    ensure!(
        tx.execute("UPDATE files SET book=? WHERE id=? AND book=?", params![to, file, from])? == 1,
        "文件归属已变化"
    );
    db::touch(&tx, &from)?;
    db::touch(&tx, &to)?;
    tx.commit()?;
    Ok(json!(true))
}
