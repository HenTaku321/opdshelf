use super::*;
use crate::paths;
use axum::body::Body;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

pub(super) fn convertible(format: &str) -> bool {
    matches!(format, "PDF" | "DOCX" | "HTM" | "HTML")
}

fn pdf_has_text(text: &[u8]) -> bool {
    // pdftotext separates pages with FF. A searchable title page or running
    // page numbers do not mean that the rest of a scan has a text layer.
    let text = String::from_utf8_lossy(text);
    let mut pages = 0;
    let mut readable = 0;
    for page in text.split_terminator(char::from(12)) {
        pages += 1;
        if page.chars().filter(|c| c.is_alphanumeric()).take(12).count() == 12 {
            readable += 1;
        }
    }
    pages > 0 && readable * 4 >= pages * 3
}

pub(super) async fn action(s: &Service, v: &Value, worker: bool) -> Result<Value> {
    if s.mirror() {
        ensure!(v["action"] == "create", "仅桌面工作进程可领取任务");
        return mirror::post(s, "jobs", v).await;
    }
    s.db.run(|c|{
    let a=string(v,"action")?;
    if a=="create"{let fid=string(v,"file")?;let f=storage::file(c,fid)?;let kind=string(v,"kind")?;
        ensure!(kind=="check" || (kind=="convert" && convertible(string(&f,"format")?)),"只支持 PDF、DOCX、HTM 和 HTML 转 EPUB");
        c.execute("INSERT OR IGNORE INTO jobs(id,file,kind) VALUES(?,?,?)",params![id(),fid,kind])?;
        return Ok(json!({"id":c.query_row("SELECT id FROM jobs WHERE file=? AND kind=? AND state IN('waiting','running')",params![fid,kind],|r|r.get::<_,String>(0))?}));}
    ensure!(worker,"需要桌面令牌");
    if a=="claim"{
        let lease=id();let job=c.query_row("UPDATE jobs SET state='running',lease=?1,expires=unixepoch()+180,attempts=attempts+1 WHERE id=(SELECT j.id FROM jobs j JOIN files f ON f.id=j.file WHERE f.present AND (state='waiting' OR (state='running' AND expires<unixepoch())) ORDER BY j.rowid LIMIT 1) RETURNING json_object('id',id,'lease',lease,'kind',kind,'file',file)",[lease],|r|r.get::<_,Value>(0)).optional()?;
        let Some(mut job)=job else{return Ok(Value::Null)};job["asset"]=storage::file(c,string(&job,"file")?)?;return Ok(job);
    }
    let job=string(v,"id")?;let lease=string(v,"lease")?;
    if a=="heartbeat"{ensure!(c.execute("UPDATE jobs SET expires=unixepoch()+180 WHERE id=? AND lease=? AND state='running' AND expires>=unixepoch()",params![job,lease])?==1,"租约失效");return Ok(json!(true));}
    ensure!(a=="finish","未知任务操作");let result=string(v,"result")?;
    let tx=c.transaction()?;
    let (state,kind,fid):(String,String,String)=tx.query_row("SELECT state,kind,file FROM jobs WHERE id=? AND lease=? AND (state!='running' OR expires>=unixepoch())",params![job,lease],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    if state!="running"{return Ok(json!(true));}
    if kind=="check" && result!="failed"{let f=storage::file(&tx,&fid)?;tx.execute("UPDATE files SET health=? WHERE id=?",params![result,fid])?;db::touch(&tx,string(&f,"book")?)?;}
    else{ensure!(matches!(result,"needs_ocr"|"failed"),"转换任务需要上传结果");}
    tx.execute("UPDATE jobs SET state=?,result=? WHERE id=?",params![if result=="failed"{"failed"}else{"done"},result,job])?;tx.commit()?;Ok(json!(true))
 })
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub(super) enum Origin<'a> {
    Upload,
    Conversion(&'a str, &'a str),
    GitHub(&'a github::Item),
}
pub(super) async fn publish(State(s): State<Service>, Path(name): Path<String>, req: Request) -> Api {
    let (parts, body) = req.into_parts();
    let origin = if let Some(job) = parts.headers.get("x-job") {
        let lease = parts.headers.get("x-lease").context("缺少租约")?.to_str()?;
        Origin::Conversion(job.to_str()?, lease)
    } else {
        Origin::Upload
    };
    if matches!(origin, Origin::Conversion(..)) && !s.trusted(&parts.headers) {
        return Err(anyhow!("需要桌面令牌").into());
    }
    Ok(Json(ingest(&s, &name, body, origin).await?))
}

// Bound the final file name in bytes without cutting a UTF-8 character in half.
fn suffixed(name: &str, suffix: &str) -> Result<String> {
    let tail = format!("-{suffix}.{}", paths::extension(name));
    ensure!(tail.len() < 255, "文件扩展名过长");
    let mut stem = paths::stem(name);
    stem.truncate(stem.floor_char_boundary(255 - tail.len()));
    Ok(stem + &tail)
}
pub(super) async fn ingest(s: &Service, name: &str, body: Body, origin: Origin<'_>) -> Result<Value> {
    let name = paths::sanitize_name(name).context("无效文件名")?;
    ensure!(s.app.library.is_allowed(&name), "不支持的格式");
    let mut verifier = match origin {
        Origin::GitHub(item) => Some(item.verifier()),
        _ => None,
    };
    if let Origin::Conversion(job, _) = origin {
        ensure!(
            job.len() == 32 && job.bytes().all(|b| b.is_ascii_hexdigit()) && paths::extension(&name) == "epub",
            "无效任务或 EPUB 文件"
        );
    }
    let root = &s.app.config.books_dir;
    let path = root.join(match origin {
        Origin::GitHub(item) => item.staging()?,
        _ => format!(".upload-{}", id()),
    });
    let mut file = tokio::fs::File::create_new(&path).await?;
    let tmp = Temp(path);
    let mut bytes = 0;
    let mut sha = Sha256::new();
    let mut stream = body.into_data_stream();
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let b = chunk?;
        bytes += b.len();
        ensure!(bytes <= s.app.config.max_upload_bytes, "文件超过大小限制");
        if let Some(check) = &mut verifier {
            check.push(&b, bytes)?;
        }
        file.write_all(&b).await?;
        sha.update(&b);
    }
    ensure!(bytes > 0, "空文件");
    if let Some(check) = verifier {
        check.finish(bytes)?;
    }
    file.sync_all().await?;
    drop(file);
    let hash = format!("{:x}", sha.finalize());
    let _guard = s.publish.lock().await;
    let mut parent = None;
    if let Origin::Conversion(job, lease) = origin {
        let data=s.db.run(|c|Ok(c.query_row("SELECT json_array(j.state,f.book,j.result) FROM jobs j JOIN files f ON f.id=j.file WHERE j.id=? AND j.kind='convert' AND j.lease=? AND f.present AND (j.state='done' OR (j.state='running' AND j.expires>=unixepoch()))",params![job,lease],|r|r.get::<_,Value>(0))?))?;
        if data[0] == "done" {
            return Ok(json!({"file":data[2]}));
        }
        parent = data[1].as_str().map(str::to_owned);
        let check = tmp.0.clone();
        ensure!(
            tokio::task::spawn_blocking(move || maintenance::epub(&check, false))
                .await?
                .is_ok(),
            "EPUB 结构无效"
        );
    }
    let _scan = s.scan.lock().await;
    let webdav = !s.mirror() && env("PUBLISH_TO").as_deref() == Some("webdav");
    let source = if webdav { "dav" } else { "local" };
    let path = match origin {
        Origin::Conversion(job, _) => suffixed(&name, job)?,
        Origin::Upload => name,
        Origin::GitHub(item) => {
            let duplicate = s.db.run(|c| Ok(c.query_row(
                "SELECT id FROM files WHERE sha=? AND size=? AND present AND health NOT IN ('hash_changed','unavailable') LIMIT 1",
                params![hash,bytes as i64], |r|r.get::<_,String>(0)).optional()?))?;
            if let Some(fid) = duplicate {
                if github::reusable(s, &fid).await? {
                    return Ok(json!({"file":fid,"reused":true}));
                }
            }
            parent = s.db.run(|c| item.parent(c))?;
            let exists = if webdav {
                let dav = s.dav.as_ref().context("未配置 WebDAV")?;
                dav.request("HEAD", &name)?.send().await?.status().is_success()
            } else {
                root.join(&name).try_exists()?
            };
            if exists {
                suffixed(&name, &hash[..12])?
            } else {
                name
            }
        }
    };
    // GitHub has already checked the indexed digest and the actual file above.
    let known = if matches!(origin, Origin::GitHub(_)) {
        None
    } else {
        s.db.run(|c| {
            Ok(c.query_row(
                "SELECT id FROM files WHERE path=? AND source=? AND present AND sha=?",
                params![path, source, hash],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })?
    };
    let fid = if let Some(fid) = known {
        fid
    } else if webdav {
        let dav = s.dav.as_ref().context("未配置 WebDAV")?;
        let status = dav.request("HEAD", &path)?.send().await?.status();
        ensure!(status == 404, "网盘同名文件已存在或无法检查，未覆盖");
        let file = tokio::fs::File::open(&tmp.0).await?;
        let res = dav
            .request("PUT", &path)?
            .header("If-None-Match", "*")
            .header("Content-Length", bytes)
            .body(reqwest::Body::wrap_stream(ReaderStream::new(file)))
            .send()
            .await?;
        ensure!(res.status().is_success(), "网盘上传失败");
        let head = dav.request("HEAD", &path)?.send().await?.error_for_status()?;
        ensure!(
            head.headers()
                .get("content-length")
                .and_then(|n| n.to_str().ok())
                .and_then(|n| n.parse::<usize>().ok())
                == Some(bytes),
            "上传大小不匹配"
        );
        let stamp = head
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .context("网盘没有提供 ETag")?;
        storage::register(
            s,
            storage::Entry {
                source: "dav",
                path: &path,
                stamp,
                size: bytes as i64,
                mtime: now(),
            },
            "upload",
            parent.as_deref(),
        )?
    } else {
        let dest = root.join(&path);
        ensure!(!dest.try_exists()?, "同名文件已存在，未覆盖");
        std::fs::hard_link(&tmp.0, &dest)?;
        let worker = s.clone();
        tokio::task::spawn_blocking(move || storage::register_local(&worker, &path, parent.as_deref())).await??
    };
    s.db.run(|c| {
        let tx = c.transaction()?;
        tx.execute("UPDATE files SET sha=? WHERE id=?", params![hash, fid])?;
        if let Origin::Conversion(job, lease) = origin {
            ensure!(
                tx.execute(
                    "UPDATE jobs SET state='done',result=? WHERE id=? AND lease=? AND state='running'",
                    params![fid, job, lease]
                )? == 1,
                "租约已变动"
            );
        }
        if s.mirror() {
            db::set(&tx, &format!("import:{fid}"), "pending")?;
        }
        tx.commit()?;
        Ok(())
    })?;
    Ok(json!({"file":fid}))
}
pub(super) async fn send(s: &Service, path: &std::path::Path, name: &str, job: Option<&Value>) -> Result<Value> {
    let mut req = s.remote("PUT", &format!("upload/{}", paths::url_encode(name)))?;
    if let Some(j) = job {
        req = req
            .header("x-job", string(j, "id")?)
            .header("x-lease", string(j, "lease")?);
    }
    let file = tokio::fs::File::open(path).await?;
    let response = req
        .header("content-length", file.metadata().await?.len())
        .body(reqwest::Body::wrap_stream(ReaderStream::new(file)))
        .send()
        .await?
        .error_for_status()?;
    Ok(response.json().await?)
}
async fn execute(s: &Service, j: &Value) -> Result<String> {
    let mut asset = j["asset"].clone();
    if asset["source"] == "local" {
        asset["source"] = json!("server");
    }
    let f = &asset;
    let path = storage::materialize(s, f, false).await?.canonicalize()?;
    if j["kind"] == "check" {
        return Ok(tokio::task::spawn_blocking(move || maintenance::health(&path, true))
            .await??
            .into());
    }
    let format = string(f, "format")?;
    ensure!(convertible(format), "不支持的转换格式");
    let mut input = format!("/input.{}", format.to_ascii_lowercase());
    let has_pdf_text = if format == "PDF" {
        let text = tokio::process::Command::new("pdftotext")
            .args(["-f", "1", "-l", "20"])
            .arg(&path)
            .arg("-")
            .output()
            .await?;
        ensure!(text.status.success(), "无法提取 PDF 文字");
        pdf_has_text(&text.stdout)
    } else {
        true
    };
    let out = s.app.config.data_dir.canonicalize()?.join(format!("convert-{}", id()));
    std::fs::create_dir(&out)?;
    let _out = TempDir(out.clone());
    let uid = std::os::unix::fs::MetadataExt::uid(&out.metadata()?);
    let image = env("CONVERTER_IMAGE").unwrap_or_else(|| "opdshelf-cn:converter".into());
    let mut conversion_input = path.clone();
    if format == "PDF" && !has_pdf_text {
        let ocr = tokio::process::Command::new("docker")
            .args([
                "run",
                "--rm",
                "--network=none",
                "--read-only",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--memory=2g",
                "--cpus=2",
                "--pids-limit=256",
                "--tmpfs",
                "/tmp:rw,nosuid,size=768m",
                "--user",
                &uid.to_string(),
                "-v",
                &format!("{}:/input.pdf:ro", path.display()),
                "-v",
                &format!("{}:/out", out.display()),
                "--entrypoint=ocrmypdf",
                &image,
                "--skip-text",
                "--deskew",
                "--rotate-pages",
                "--jobs",
                "2",
                "--optimize",
                "0",
                "--output-type",
                "pdf",
                "--language",
                "chi_sim+eng",
                "/input.pdf",
                "/out/ocr.pdf",
            ])
            .status()
            .await?;
        ensure!(ocr.success(), "扫描版 PDF 的 OCR 失败");
        // Calibre's PDF input drops invisible OCR text. Feed it UTF-8 instead.
        conversion_input = out.join("recognized.txt");
        let check = tokio::process::Command::new("pdftotext")
            .args(["-enc", "UTF-8", "-nopgbrk"])
            .arg(out.join("ocr.pdf"))
            .arg(&conversion_input)
            .status()
            .await?;
        ensure!(check.success(), "OCR 结果无法读取");
        let mut sample = vec![0; 65536];
        use tokio::io::AsyncReadExt;
        let n = tokio::fs::File::open(&conversion_input)
            .await?
            .read(&mut sample)
            .await?;
        if !pdf_has_text(&sample[..n]) {
            return Ok("needs_ocr".into());
        }
        input = "/input.txt".into();
    }
    let status = tokio::process::Command::new("docker")
        .args([
            "run",
            "--rm",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--memory=2g",
            "--cpus=2",
            "--pids-limit=256",
            "--tmpfs",
            "/tmp:rw,nosuid,size=768m",
            "--user",
            &uid.to_string(),
            "-v",
            &format!("{}:{input}:ro", conversion_input.display()),
            "-v",
            &format!("{}:/out", out.display()),
            "--entrypoint=ebook-convert",
            &image,
            &input,
            "/out/book.epub",
            "--language",
            "zh",
            "--no-default-epub-cover",
        ])
        .args(if input == "/input.txt" {
            vec!["--input-encoding", "utf-8", "--paragraph-type", "auto"]
        } else {
            vec![]
        })
        .status()
        .await?;
    let p = out.join("book.epub");
    ensure!(
        status.success() && maintenance::health(&p, true)? == "ok",
        "转换或校验失败"
    );
    send(s, &p, &format!("{}.epub", paths::stem(string(f, "path")?)), Some(j)).await?;
    Ok("published".into())
}
pub(super) async fn worker(s: Service) {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let Ok(job) = mirror::post(&s, "jobs", &json!({"action":"claim"})).await else {
            continue;
        };
        if job.is_null() {
            continue;
        }
        let mut v = json!({"id":job["id"],"lease":job["lease"],"action":"heartbeat"});
        let task = execute(&s, &job);
        tokio::pin!(task);
        let res = loop {
            tokio::select! {r=&mut task=>break r,_=tokio::time::sleep(Duration::from_secs(45))=>{if mirror::post(&s,"jobs",&v).await.is_err(){break Err(anyhow!("租约失效"));}}}
        };
        let result = res.unwrap_or_else(|e| {
            tracing::warn!("转换失败: {e}");
            "failed".into()
        });
        if result != "published" {
            v["action"] = json!("finish");
            v["result"] = json!(result);
            let _ = mirror::post(&s, "jobs", &v).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pdf_has_text;

    #[test]
    fn distinguishes_text_pdfs_from_scans() {
        assert!(!pdf_has_text(b"     "));
        assert!(!pdf_has_text(b"Title page with text\x0c1\x0c2\x0c3\x0c"));
        assert!(!pdf_has_text(b".............."));
        assert!(pdf_has_text(
            b"\x0cfirst page with text\x0csecond page with text\x0cthird page with text\x0c"
        ));
        assert!(!pdf_has_text("这本书".as_bytes()));
        assert!(pdf_has_text("这本扫描后识别出的中文书籍".as_bytes()));
        assert!(pdf_has_text(b"A PDF with a real text layer"));
    }
}
