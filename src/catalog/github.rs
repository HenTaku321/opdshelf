//! Public GitHub repositories. Only the server's pinned preview can create a batch; the browser
//! never supplies a download URL, checksum or destination path.
use super::*;
use crate::paths;
use axum::body::Body;
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use tokio::sync::Notify;

#[cfg(test)]
mod tests;

const MAX_TREE: usize = 3 * 1024 * 1024;
const MAX_FILES: usize = 1000;
const MAX_BATCH: usize = 200;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const SMALLER: &str = "目录过大或清单不完整，请改用更小的 GitHub 子目录链接";

#[derive(Default)]
pub(super) struct Importer {
    // A single bounded preview for this single-user library. Confirmed tasks live in SQLite.
    preview: Mutex<Option<Preview>>,
    wake: Notify,
}
struct Preview {
    url: String,
    token: String,
    repo: String,
    revision: String,
    entries: Vec<Entry>,
    skipped: usize,
    created: i64,
}
#[derive(Deserialize)]
struct Tree {
    truncated: bool,
    tree: Vec<Entry>,
}
#[derive(Deserialize)]
struct GitObject {
    sha: String,
}
#[derive(Deserialize)]
struct GitCommit {
    tree: GitObject,
}
#[derive(Deserialize)]
struct Entry {
    path: String,
    mode: String,
    #[serde(rename = "type")]
    kind: String,
    sha: String,
    #[serde(default)]
    size: u64,
}
fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn safe_path(path: &str) -> bool {
    path.len() <= 1024 && !path.chars().any(char::is_control) && paths::sanitize(path).as_deref() == Some(path)
}
fn parse(link: &str) -> Result<(String, String)> {
    let error = "请粘贴 https://github.com/作者/仓库 或其 /tree/ 分支目录链接";
    let raw = link.trim().split(['?', '#']).next().unwrap_or_default();
    let path = raw
        .strip_prefix("https://github.com/")
        .context(error)?
        .trim_end_matches('/');
    let mut parts = path.splitn(4, '/');
    let owner = parts.next().context(error)?;
    let repo = parts.next().context(error)?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    for name in [owner, repo] {
        ensure!(
            !name.is_empty()
                && name.len() <= 100
                && !matches!(name, "." | "..")
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "{error}"
        );
    }
    let tail = match parts.next() {
        None => "HEAD".to_string(),
        Some("tree") => percent_encoding::percent_decode_str(parts.next().context(error)?)
            .decode_utf8()?
            .into_owned(),
        _ => bail!("{error}"),
    };
    ensure!(safe_path(&tail), "无效分支或目录");
    Ok((format!("{owner}/{repo}"), tail))
}
fn success(r: reqwest::Response) -> Result<reqwest::Response> {
    match r.status().as_u16() {
        200 => Ok(r),
        403 | 429 => bail!("GitHub 暂时限制访问，请稍后再试（匿名请求有额度限制）"),
        404 | 422 => bail!("找不到此公开仓库、分支、目录或文件，请检查链接"),
        301..=308 => bail!("GitHub 地址已变更，请使用跳转后的仓库链接"),
        status => bail!("GitHub 请求失败（HTTP {status}）"),
    }
}

// GitHub tree URLs don't delimit a slash-containing branch name. Only try a longer
// prefix if GitHub says the shorter ref does not exist. Never download a moving ref.
async fn resolve(s: &Service, base: &str, tail: &str) -> Result<(String, String)> {
    for end in tail.match_indices('/').map(|(n, _)| n).chain([tail.len()]).take(5) {
        let reference = &tail[..end];
        let dir = tail[end..].trim_start_matches('/');
        if is_sha(reference) {
            return Ok((reference.to_ascii_lowercase(), dir.into()));
        }
        let encoded = paths::url_encode(reference).replace('/', "%2F");
        let r = s
            .client
            .get(format!("{base}/commits/{encoded}"))
            .header("Accept", "application/vnd.github.sha")
            .send()
            .await?;
        if matches!(r.status().as_u16(), 404 | 422) && !dir.is_empty() {
            continue;
        }
        let bytes = storage::bounded(success(r)?, 128).await?;
        let commit = std::str::from_utf8(&bytes)?.trim();
        ensure!(is_sha(commit), "GitHub 未返回有效提交号");
        return Ok((commit.to_ascii_lowercase(), dir.into()));
    }
    bail!("无法解析分支，请改用含完整提交号的目录链接")
}

// The Trees endpoint accepts a tree SHA, not `commit_sha:path`. Resolve each
// directory component through its parent tree, then request the selected tree.
async fn resolve_tree(s: &Service, base: &str, revision: &str, dir: &str) -> Result<String> {
    let r = s.client.get(format!("{base}/git/commits/{revision}")).send().await?;
    let bytes = storage::bounded(success(r)?, MAX_TREE).await.context(SMALLER)?;
    let commit: GitCommit = serde_json::from_slice(&bytes).context("GitHub 提交响应无效")?;
    ensure!(is_sha(&commit.tree.sha), "GitHub 未返回有效根目录 SHA");
    let mut tree_sha = commit.tree.sha;
    for component in dir.split('/').filter(|part| !part.is_empty()) {
        let r = s.client.get(format!("{base}/git/trees/{tree_sha}")).send().await?;
        let bytes = storage::bounded(success(r)?, MAX_TREE).await.context(SMALLER)?;
        let tree: Tree = serde_json::from_slice(&bytes).context("GitHub 目录响应无效")?;
        ensure!(!tree.truncated, "{SMALLER}");
        let entry = tree
            .tree
            .iter()
            .find(|entry| entry.kind == "tree" && entry.path == component)
            .with_context(|| format!("找不到 GitHub 子目录：{component}"))?;
        ensure!(is_sha(&entry.sha), "GitHub 未返回有效目录 SHA");
        tree_sha.clone_from(&entry.sha);
    }
    Ok(tree_sha)
}

async fn preview(s: &Service, link: &str) -> Result<Preview> {
    let (repo, tail) = parse(link)?;
    let base = format!("https://api.github.com/repos/{repo}");
    let (revision, dir) = resolve(s, &base, &tail).await?;
    let tree_sha = resolve_tree(s, &base, &revision, &dir).await?;
    let r = s
        .client
        .get(format!("{base}/git/trees/{tree_sha}?recursive=1"))
        .send()
        .await?;
    let bytes = storage::bounded(success(r)?, MAX_TREE).await.context(SMALLER)?;
    let tree = serde_json::from_slice(&bytes).context("GitHub 目录响应无效")?;
    let mut list = manifest(s, repo, revision, &dir, tree)?;
    list.url = link.trim().split(['?', '#']).next().unwrap().to_owned();
    Ok(list)
}
fn manifest(s: &Service, repo: String, revision: String, dir: &str, tree: Tree) -> Result<Preview> {
    ensure!(!tree.truncated, "{SMALLER}");
    let mut entries = Vec::new();
    let mut skipped = 0;
    for mut e in tree.tree {
        if e.kind == "tree" {
            continue;
        }
        if !dir.is_empty() {
            e.path = format!("{dir}/{}", e.path);
        }
        if e.kind != "blob"
            || !matches!(e.mode.as_str(), "100644" | "100755")
            || !is_sha(&e.sha)
            || !safe_path(&e.path)
            || paths::file_name(&e.path).len() > 255
            || !s.app.library.is_allowed(&e.path)
            || e.size == 0
            || e.size > (s.app.config.max_upload_bytes as u64).min(MAX_BYTES)
        {
            skipped += 1;
            continue;
        }
        ensure!(entries.len() < MAX_FILES, "{SMALLER}");
        entries.push(e);
    }
    Ok(Preview {
        url: String::new(),
        token: id(),
        repo,
        revision,
        entries,
        skipped,
        created: now(),
    })
}
fn known(c: &Connection, blob: &str, size: u64) -> Result<Option<String>> {
    Ok(c.prepare_cached(
        "SELECT f.id FROM github_items i JOIN files f ON i.file=f.id
        WHERE i.blob=? AND i.state='done' AND f.present AND f.size=? AND f.sha IS NOT NULL
        AND f.health NOT IN ('unavailable','hash_changed') LIMIT 1",
    )?
    .query_row(params![blob, i64::try_from(size)?], |r| r.get(0))
    .optional()?)
}
// The catalogue can lag behind a manual move or replacement. Check the original,
// not the thumbnail/offline cache, before skipping a download or publication.
pub(super) async fn reusable(s: &Service, fid: &str) -> Result<bool> {
    let f = s.db.run(|c| storage::file(c, fid))?;
    let path = string(&f, "path")?;
    match f["source"].as_str() {
        Some("local") => {
            let Ok(p) = storage::local(&s.app.config.books_dir, path) else {
                return Ok(false);
            };
            let m = tokio::fs::metadata(p).await?;
            Ok(f["size"] == m.len() && f["stamp"] == storage::stamp(&m))
        }
        Some("dav") => {
            let Some(dav) = &s.dav else { return Ok(false) };
            let head = dav.request("HEAD", path)?.send().await?;
            if head.status() == StatusCode::NOT_FOUND {
                return Ok(false);
            }
            let head = head.error_for_status()?;
            let tag = head.headers().get("etag").and_then(|h| h.to_str().ok());
            let len = head
                .headers()
                .get("content-length")
                .and_then(|h| h.to_str().ok())
                .and_then(|x| x.parse::<u64>().ok());
            Ok(head.status() == StatusCode::OK && tag == f["stamp"].as_str() && len == f["size"].as_u64())
        }
        _ => Ok(false),
    }
}
impl Preview {
    fn response(&self, c: &Connection) -> Result<Value> {
        let mut items = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            items.push(
                json!({"path":e.path,"size":e.size,"format":paths::extension(&e.path).to_ascii_uppercase(),
                "known":known(c,&e.sha,e.size)?.is_some()}),
            );
        }
        Ok(
            json!({"preview":self.token,"repo":self.repo,"revision":self.revision,"items":items,
            "skipped":self.skipped,"maxCount":MAX_BATCH,"maxBytes":MAX_BYTES}),
        )
    }
    fn start(&self, c: &mut Connection, v: &Value) -> Result<()> {
        ensure!(
            v["preview"] == self.token && now() - self.created < 1800,
            "预览已失效，请重新预览"
        );
        let selected = v["paths"].as_array().context("请选择文件")?;
        ensure!(
            (1..=MAX_BATCH).contains(&selected.len()),
            "每批请选择 1–{MAX_BATCH} 个文件"
        );
        let paths: HashSet<_> = selected.iter().filter_map(Value::as_str).collect();
        let mut chosen: Vec<_> = self
            .entries
            .iter()
            .filter(|e| paths.contains(e.path.as_str()))
            .collect();
        ensure!(
            chosen.len() == selected.len() && paths.len() == selected.len(),
            "请从预览清单中选择文件，不要重复提交"
        );
        ensure!(
            chosen.iter().map(|e| e.size).sum::<u64>() <= MAX_BYTES,
            "每批最多 2 GiB，请分批导入"
        );
        // Prefer an existing EPUB to a conversion, then a structured source over PDF.
        chosen.sort_by_key(|e| match paths::extension(&e.path).as_str() {
            "epub" | "kepub" => 0,
            "docx" => 1,
            "htm" | "html" => 2,
            _ => 3,
        });
        let shelf = v["shelf"].as_str().unwrap_or_default().trim();
        let tx = c.transaction()?;
        idle(&tx)?;
        check_shelf(&tx, shelf)?;
        tx.execute(
            "INSERT INTO github_batches(id,repo,revision,shelf,convert) VALUES(?,?,?,?,?)",
            params![self.token, self.repo, self.revision, shelf, v["convert"] == true],
        )?;
        if v["watch"] == true {
            let (_, tail) = parse(&self.url)?;
            ensure!(
                !is_sha(tail.split('/').next().unwrap()),
                "固定提交不能订阅，请使用分支链接"
            );
            tx.execute(
                "INSERT INTO github_watches(batch,url,due) VALUES(?,?,?)",
                params![self.token, self.url, now() + 21600],
            )?;
        }
        for e in chosen {
            let stem = format!("{}/{}", paths::parent(&e.path), paths::stem(&e.path));
            tx.execute(
                "INSERT INTO github_items(batch,path,stem,blob,size) VALUES(?,?,?,?,?)",
                params![self.token, e.path, stem, e.sha, i64::try_from(e.size)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
fn idle(c: &Connection) -> Result<()> {
    ensure!(
        !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM github_items WHERE state IN ('waiting','running'))",
            [],
            |r| r.get::<_, bool>(0)
        )?,
        "已有导入任务正在进行"
    );
    Ok(())
}
fn check_shelf(c: &Connection, shelf: &str) -> Result<()> {
    ensure!(
        shelf.len() <= 256 && !shelf.chars().any(char::is_control),
        "书架名过长或含无效字符"
    );
    ensure!(
        !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM shelves WHERE name=? AND rule IS NOT NULL)",
            [shelf],
            |r| r.get::<_, bool>(0)
        )?,
        "不能手动添加到智能书架，请换一个书架名"
    );
    Ok(())
}
fn status(c: &Connection) -> Result<Value> {
    let mut summary = c
        .query_row(
            "SELECT json_object('id',b.id,'repo',b.repo,'revision',b.revision,
        'shelf',b.shelf,'convert',b.convert,'total',count(*),'done',sum(i.state='done'),'reused',sum(i.reused),
        'failed',sum(i.state='failed'),'cancelled',sum(i.state='cancelled'),'waiting',sum(i.state='waiting'),
        'running',max(CASE WHEN i.state='running' THEN i.path END))
        FROM github_batches b JOIN github_items i ON b.id=i.batch
        WHERE b.rowid=(SELECT max(rowid) FROM github_batches) GROUP BY b.id",
            [],
            |r| r.get::<_, Value>(0),
        )
        .optional()?;
    if let Some(v) = &mut summary {
        v["errors"] = json!(db::rows(c, "SELECT json_object('path',path,'note',note) FROM github_items WHERE batch=? AND state='failed' ORDER BY rowid", [string(v,"id")?])?);
    }
    Ok(summary.unwrap_or(Value::Null))
}
pub(super) async fn action(s: &Service, v: &Value) -> Result<Value> {
    if s.mirror() {
        let r = s.remote("POST", "github")?.json(v).send().await?;
        if r.status() == StatusCode::BAD_REQUEST {
            let body: Value = r.json().await?;
            bail!("{}", body["error"].as_str().unwrap_or("服务器拒绝请求"));
        }
        return Ok(r.error_for_status()?.json().await?);
    }
    match string(v, "action")? {
        "watches" => {
            return s.db.run(|c| {
                Ok(json!(db::rows(
                    c,
                    "SELECT json_object('id',batch,'url',url,'note',note) FROM github_watches ORDER BY rowid DESC",
                    []
                )?))
            })
        }
        "unwatch" | "refresh" => {
            return s.db.run(|c| {
                let sql = if v["action"] == "refresh" {
                    "UPDATE github_watches SET due=0,note='等待检查' WHERE batch=?"
                } else {
                    "DELETE FROM github_watches WHERE batch=?"
                };
                ensure!(c.execute(sql, [string(v, "id")?])? == 1, "订阅已变更");
                Ok(json!(true))
            })
        }
        "preview" => {
            let mut slot = s
                .github
                .preview
                .try_lock()
                .map_err(|_| anyhow!("正在获取其他预览，请稍后再试"))?;
            let list = tokio::time::timeout(Duration::from_secs(35), preview(s, string(v, "url")?))
                .await
                .context("GitHub 预览超时，请重试")??;
            let out = s.db.run(|c| list.response(c))?;
            *slot = Some(list);
            return Ok(out);
        }
        "start" => {
            let mut slot = s.github.preview.lock().await;
            let list = slot.as_ref().context("预览已失效，请重新预览")?;
            s.db.run(|c| list.start(c, v))?;
            *slot = None;
        }
        "cancel" | "retry" => s.db.run(|c| {
            let batch = string(v, "id")?;
            ensure!(
                c.query_row("SELECT id FROM github_batches ORDER BY rowid DESC LIMIT 1", [], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
                .as_deref()
                    == Some(batch),
                "任务已变更，请刷新"
            );
            if v["action"] == "cancel" {
                c.execute(
                    "UPDATE github_items SET state='cancelled' WHERE batch=? AND state='waiting'",
                    [batch],
                )?;
            } else {
                idle(c)?;
                c.execute(
                    "UPDATE github_items SET state='waiting',note=NULL WHERE batch=? AND state='failed'",
                    [batch],
                )?;
            }
            Ok(())
        })?,
        "status" => return s.db.run(|c| status(c)),
        _ => bail!("未知导入操作"),
    }
    s.github.wake.notify_one();
    s.db.run(|c| status(c))
}

pub(super) struct Item {
    batch: String,
    repo: String,
    revision: String,
    path: String,
    stem: String,
    blob: String,
    size: u64,
    shelf: String,
    convert: bool,
}
fn claim(c: &mut Connection) -> Result<Option<Item>> {
    let tx = c.transaction()?;
    let next = tx
        .query_row(
            "SELECT i.batch,b.repo,b.revision,i.path,i.stem,i.blob,i.size,b.shelf,b.convert
        FROM github_items i JOIN github_batches b ON i.batch=b.id WHERE i.state='waiting' ORDER BY i.rowid LIMIT 1",
            [],
            |r| {
                Ok(Item {
                    batch: r.get(0)?,
                    repo: r.get(1)?,
                    revision: r.get(2)?,
                    path: r.get(3)?,
                    stem: r.get(4)?,
                    blob: r.get(5)?,
                    size: r.get::<_, i64>(6)? as u64,
                    shelf: r.get(7)?,
                    convert: r.get(8)?,
                })
            },
        )
        .optional()?;
    if let Some(i) = &next {
        tx.execute(
            "UPDATE github_items SET state='running' WHERE batch=? AND path=?",
            params![i.batch, i.path],
        )?;
    }
    tx.commit()?;
    Ok(next)
}
impl Item {
    pub(super) fn staging(&self) -> Result<String> {
        staging(&self.batch)
    }
    pub(super) fn parent(&self, c: &Connection) -> Result<Option<String>> {
        let ext = paths::extension(&self.path).to_ascii_uppercase();
        Ok(c.query_row(
            "SELECT f.book FROM github_items i JOIN files f ON f.id=i.file
            JOIN github_batches b ON i.batch=b.id
            WHERE b.repo=? AND b.revision=? AND i.stem=? AND i.state='done' AND f.present
            AND f.health NOT IN ('hash_changed','unavailable')
            AND NOT EXISTS(SELECT 1 FROM files g WHERE g.book=f.book AND g.present AND g.format=?)
            ORDER BY i.rowid DESC LIMIT 1",
            params![self.repo, self.revision, self.stem, ext],
            |r| r.get(0),
        )
        .optional()?)
    }
    pub(super) fn verifier(&self) -> Verifier<'_> {
        let mut hash = Sha1::new();
        hash.update(format!("blob {}\0", self.size));
        Verifier {
            item: self,
            hash,
            prefix: Vec::new(),
        }
    }
    async fn download(&self, s: &Service) -> Result<(String, bool)> {
        ensure!(
            safe_path(&self.path)
                && is_sha(&self.revision)
                && s.app.library.is_allowed(&self.path)
                && self.size <= s.app.config.max_upload_bytes as u64,
            "文件超出当前允许范围"
        );
        if let Some(fid) = s.db.run(|c| known(c, &self.blob, self.size))? {
            if reusable(s, &fid).await? {
                return Ok((fid, true));
            }
        }
        let url = format!(
            "https://raw.githubusercontent.com/{}/{}/{}",
            paths::url_encode(&self.repo),
            self.revision,
            paths::url_encode(&self.path)
        );
        let r = success(s.client.get(url).timeout(Duration::from_secs(600)).send().await?)?;
        let body = Body::from_stream(r.bytes_stream());
        let result = jobs::ingest(s, paths::file_name(&self.path), body, jobs::Origin::GitHub(self)).await?;
        Ok((string(&result, "file")?.to_owned(), result["reused"] == true))
    }
    fn complete(&self, c: &mut Connection, fid: &str, reused: bool) -> Result<()> {
        let f = storage::file(c, fid)?;
        let book = string(&f, "book")?;
        if !self.shelf.is_empty() {
            check_shelf(c, &self.shelf)?;
            c.execute("INSERT OR IGNORE INTO shelves(name) VALUES(?)", [&self.shelf])?;
            db::edit(
                c,
                &json!({"ids":[book],"patch":{"shelves":[self.shelf]},"append":true}),
                false,
            )?;
        }
        let tx = c.transaction()?;
        if self.convert && jobs::convertible(string(&f, "format")?) {
            tx.execute(
                "INSERT OR IGNORE INTO jobs(id,file,kind) SELECT ?1,?2,'convert'
                WHERE NOT EXISTS(SELECT 1 FROM files WHERE book=?3 AND present AND format IN ('EPUB','KEPUB'))
                AND NOT EXISTS(SELECT 1 FROM jobs j JOIN files f ON j.file=f.id
                  WHERE f.book=?3 AND f.present AND j.kind='convert' AND j.state IN ('waiting','running'))",
                params![id(), fid, book],
            )?;
        }
        tx.execute(
            "UPDATE github_items SET state='done',file=?,reused=? WHERE batch=? AND path=?",
            params![fid, reused, self.batch, self.path],
        )?;
        tx.commit()?;
        Ok(())
    }
}

// Git hashes the header and the original bytes. Also recognize LFS pointers even
// if their first line is split across HTTP chunks and the blob ID matches.
const LFS: &[u8] = b"version https://git-lfs.github.com/spec/v1";
pub(super) struct Verifier<'a> {
    item: &'a Item,
    hash: Sha1,
    prefix: Vec<u8>,
}
impl Verifier<'_> {
    pub(super) fn push(&mut self, data: &[u8], total: usize) -> Result<()> {
        ensure!(total as u64 <= self.item.size, "文件超过清单大小，可能为 Git LFS 对象");
        self.prefix
            .extend_from_slice(&data[..data.len().min(LFS.len() - self.prefix.len())]);
        ensure!(self.prefix != LFS, "不支持 Git LFS 指针，请手动上传原件");
        self.hash.update(data);
        Ok(())
    }
    pub(super) fn finish(self, total: usize) -> Result<()> {
        ensure!(
            total as u64 == self.item.size && format!("{:x}", self.hash.finalize()) == self.item.blob,
            "文件大小或 Git 内容校验不符"
        );
        Ok(())
    }
}

// Only one item runs at a time. Its scratch file is scoped to the randomly generated
// batch ID, so restarting never requires walking or sweeping the user's directory.
fn staging(batch: &str) -> Result<String> {
    ensure!(
        batch.len() == 32 && batch.bytes().all(|b| b.is_ascii_hexdigit()),
        "无效批次"
    );
    Ok(format!(".opdshelf-github-{batch}.part"))
}
fn recover(s: &Service) -> Result<()> {
    s.db.run(|c| {
        let mut stmt = c.prepare("SELECT DISTINCT batch FROM github_items WHERE state='running'")?;
        for batch in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let path = s.app.config.books_dir.join(staging(&batch?)?);
            if let Err(e) = std::fs::remove_file(path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("GitHub staging: {e}");
                }
            }
        }
        c.execute("UPDATE github_items SET state='waiting' WHERE state='running'", [])?;
        Ok(())
    })
}

pub(super) async fn run(s: Service) {
    if let Err(e) = recover(&s) {
        tracing::error!("GitHub queue recovery: {e}");
        return;
    }
    loop {
        let item = match s.db.run(claim) {
            Ok(Some(i)) => i,
            Ok(None) => {
                s.github.wake.notified().await;
                continue;
            }
            Err(e) => {
                tracing::warn!("GitHub queue: {e}");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        let result = match item.download(&s).await {
            Ok((fid, reused)) => s.db.run(|c| item.complete(c, &fid, reused)),
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            let msg = if e.is::<reqwest::Error>() || e.is::<axum::Error>() {
                "网络传输失败，请重试".into()
            } else if e.is::<rusqlite::Error>() {
                "书库记录发生变化，请重试".into()
            } else {
                e.to_string()
            };
            if let Err(err) = s.db.run(|c| {
                Ok(c.execute(
                    "UPDATE github_items SET state='failed',note=? WHERE batch=? AND path=?",
                    params![msg, item.batch, item.path],
                )?)
            }) {
                tracing::error!("GitHub queue: {err}");
            }
        }
    }
}

// A watch follows only the confirmed paths. The original batch is immutable;
// a successful download, not a preview, is evidence that a blob was imported.
fn queue_updates(c: &mut Connection, batch: &str, list: &Preview) -> Result<usize> {
    let (shelf, convert): (String, bool) = c.query_row(
        "SELECT shelf,convert FROM github_batches JOIN github_watches ON id=batch WHERE id=? AND repo=? AND url=?",
        params![batch, list.repo, list.url],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut paths = Vec::new();
    let mut stmt = c.prepare(
        "SELECT EXISTS(SELECT 1 FROM github_items WHERE batch=?1 AND path=?2 AND state='done')
        AND NOT EXISTS(SELECT 1 FROM github_items i JOIN github_batches b ON b.id=i.batch
        WHERE b.repo=?3 AND i.path=?2 AND i.blob=?4 AND i.state='done' AND b.shelf=?5)",
    )?;
    for e in &list.entries {
        if stmt.query_row(params![batch, e.path, list.repo, e.sha, shelf], |r| r.get::<_, bool>(0))? {
            paths.push(&e.path);
        }
    }
    drop(stmt);
    if !paths.is_empty() {
        list.start(
            c,
            &json!({"preview":list.token,"paths":paths,"shelf":shelf,"convert":convert}),
        )?;
    }
    Ok(paths.len())
}
async fn check_watch(s: &Service) -> Result<()> {
    let watch: Option<(String, String)> = s.db.run(|c| {
        if idle(c).is_err() {
            return Ok(None);
        }
        Ok(c.query_row(
            "SELECT batch,url FROM github_watches WHERE due<=unixepoch() ORDER BY due LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
    })?;
    let Some((batch, url)) = watch else { return Ok(()) };
    let result = async {
        let list = tokio::time::timeout(Duration::from_secs(35), preview(s, &url)).await??;
        s.db.run(|c| queue_updates(c, &batch, &list))
    }
    .await;
    let note = match result {
        Ok(n) => {
            if n > 0 {
                s.github.wake.notify_one();
            }
            format!("已检查，更新入队 {n} 项")
        }
        Err(_) => "检查失败或队列忙，稍后重试".into(),
    };
    s.db.run(|c| {
        c.execute(
            "UPDATE github_watches SET due=?,note=? WHERE batch=?",
            params![now() + 21600, note, batch],
        )?;
        Ok(())
    })
}
pub(super) async fn watch(s: Service) {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if let Err(e) = check_watch(&s).await {
            tracing::warn!("GitHub watch: {e}");
        }
    }
}
