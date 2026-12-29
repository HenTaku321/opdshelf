use super::*;
use std::fs;
use tempfile::TempDir;

const REV: &str = "0123456789abcdef0123456789abcdef01234567";

fn service(tmp: &TempDir) -> Result<Service> {
    let cfg = Config::from_lookup(|key| match key {
        "BOOKS_DIR" => Some(tmp.path().join("books").display().to_string()),
        "DATA_DIR" => Some(tmp.path().join("data").display().to_string()),
        _ => None,
    });
    fs::create_dir_all(&cfg.books_dir)?;
    let db = Db::open(&cfg.data_dir)?;
    Ok(Service {
        cards: Arc::new(cards::Cards::new(&cfg.data_dir)),
        app: web::make_state(cfg, true),
        db,
        dav: None,
        scan: Arc::default(),
        cache: Arc::default(),
        cover: Arc::default(),
        publish: Arc::default(),
        github: Arc::default(),
        upstream: None,
        token: None,
        // Unexpected outbound requests must fail locally, even if the machine is online.
        client: reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1")?)
            .build()?,
    })
}

fn entry(path: &str, text: &str) -> Entry {
    Entry {
        path: path.into(),
        mode: "100644".into(),
        kind: "blob".into(),
        sha: format!("{:x}", Sha1::digest(format!("blob {}\0{text}", text.len()))),
        size: text.len() as u64,
    }
}

fn list(s: &Service, tree: Vec<Entry>) -> Result<Preview> {
    manifest(s, "user/books".into(), REV.into(), "", Tree { truncated: false, tree })
}

async fn start(s: &Service, entries: Vec<Entry>, shelf: &str, convert: bool) -> Result<Value> {
    let p = list(s, entries)?;
    let req = json!({"action":"start", "preview":p.token, "shelf":shelf, "convert":convert,
                    "paths":p.entries.iter().map(|e|&e.path).collect::<Vec<_>>()});
    *s.github.preview.lock().await = Some(p);
    let batch = action(s, &req).await?;
    assert!(action(s, &req).await.is_err());
    Ok(batch)
}

async fn publish(s: &Service, item: &Item, text: &str) -> Result<Value> {
    let result = jobs::ingest(
        s,
        paths::file_name(&item.path),
        Body::from(text.to_owned()),
        jobs::Origin::GitHub(item),
    )
    .await?;
    s.db.run(|c| {
        let fid = string(&result, "file")?;
        item.complete(c, fid, result["reused"] == true)?;
        storage::file(c, fid)
    })
}

#[test]
fn accepts_public_repos_and_normalized_tree_links_only() -> Result<()> {
    assert_eq!(
        parse(" https://github.com/user/books.git/ ")?,
        ("user/books".into(), "HEAD".into())
    );
    assert_eq!(
        parse("https://github.com/user/books/tree/release/v2/%E4%B9%A6%20%E5%BA%93/?ref=x#y")?.1,
        "release/v2/书 库"
    );
    for url in [
        "http://github.com/user/books",
        "https://github.com.evil.invalid/user/books",
        "https://github.com@127.0.0.1/user/books",
        "https://github.com/../books",
        "https://github.com/user/books/blob/main/book.epub",
        "https://github.com/user/books/tree/",
        "https://github.com/user/books/tree/main/%2e%2e/private",
        "https://github.com/user/books/tree/main/%5Csecret",
        "https://github.com/user/books/tree/main/%00",
        "https://github.com/user/books/tree/main/.git",
    ] {
        assert!(parse(url).is_err(), "{url}");
    }
    Ok(())
}

#[tokio::test]
async fn bounded_manifest_skips_non_books_and_never_publishes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = service(&tmp)?;
    let (rev, dir) = resolve(&s, "", &format!("{REV}/文集")).await?;
    assert_eq!(rev, REV);
    let tree: Tree = serde_json::from_value(json!({"truncated":false,"tree":[
        {"type":"tree","mode":"040000","path":"卷一","sha":REV},
        {"type":"blob","mode":"100644","path":"卷一/书.EPUB","size":42,"sha":REV},
        {"type":"blob","mode":"120000","path":"link.pdf","size":7,"sha":REV},
        {"type":"commit","mode":"160000","path":"sub.pdf","sha":REV},
        {"type":"blob","mode":"100644","path":"../other.pdf","size":4,"sha":REV},
        {"type":"blob","mode":"100644","path":"README.md","size":3,"sha":REV},
        {"type":"blob","mode":"100644","path":"empty.pdf","size":0,"sha":REV},
        {"type":"blob","mode":"100644","path":"bad.pdf","size":4,"sha":"invalid"},
        {"type":"blob","mode":"100644","path":"large.pdf","size":MAX_BYTES+1,"sha":REV}
    ]}))?;
    let p = manifest(&s, "user/books".into(), rev, &dir, tree)?;
    let response = s.db.run(|c| p.response(c))?;
    assert_eq!(
        response["items"],
        json!([{"path":"文集/卷一/书.EPUB","size":42,"format":"EPUB","known":false}])
    );
    assert_eq!(response["skipped"], 7);
    assert!(manifest(
        &s,
        "user/books".into(),
        REV.into(),
        "",
        Tree {
            truncated: true,
            tree: vec![]
        }
    )
    .is_err());
    assert!(list(&s, (0..=MAX_FILES).map(|i| entry(&format!("{i}.pdf"), "x")).collect()).is_err());
    assert!(fs::read_dir(&s.app.config.books_dir)?.next().is_none());
    assert!(action(&s, &json!({"action":"status"})).await?.is_null());
    Ok(())
}

#[tokio::test]
async fn rejects_invalid_selections_before_writing_anything() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = service(&tmp)?;
    let mut p = list(&s, vec![entry("a.txt", "a"), entry("b.txt", "b"), entry("c.txt", "c")])?;
    s.db.run(|c| {
        db::shelf(c, &json!({"name":"想读","rule":{"field":"status","value":"want"}}))?;
        for paths in [
            json!([]),
            json!([null]),
            json!(["x.txt"]),
            json!(["a.txt", "a.txt"]),
            json!(vec!["a.txt"; MAX_BATCH + 1]),
        ] {
            assert!(p.start(c, &json!({"preview":p.token,"paths":paths})).is_err());
        }
        assert!(p.start(c, &json!({"preview":"old","paths":["a.txt"]})).is_err());
        assert!(p
            .start(c, &json!({"preview":p.token,"paths":["a.txt"],"shelf":"想读"}))
            .is_err());
        for e in &mut p.entries {
            e.size = MAX_BYTES / 2;
        }
        assert!(p
            .start(c, &json!({"preview":p.token,"paths":["a.txt","b.txt","c.txt"]}))
            .is_err());
        p.created -= 1801;
        assert!(p.start(c, &json!({"preview":p.token,"paths":["a.txt"]})).is_err());
        assert!(status(c)?.is_null());
        Ok(())
    })
}

#[tokio::test]
async fn verifies_chunked_blobs_and_discards_partial_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = service(&tmp)?;
    start(&s, vec![entry("hello.txt", "hello\n")], "", false).await?;
    let i = s.db.run(claim)?.unwrap();
    assert_eq!(i.blob, "ce013625030ba8dba906f756967f9e9ca394464a");
    let mut v = i.verifier();
    v.push(b"hel", 3)?;
    v.push(b"lo\n", 6)?;
    v.finish(6)?;
    for text in ["hello", "123456", "1234567"] {
        assert!(publish(&s, &i, text).await.is_err());
    }
    let mut lfs = i;
    lfs.size = LFS.len() as u64;
    let mut v = lfs.verifier();
    v.push(&LFS[..5], 5)?;
    assert!(v.push(&LFS[5..], LFS.len()).unwrap_err().to_string().contains("LFS"));
    assert!(fs::read_dir(&s.app.config.books_dir)?.next().is_none());
    Ok(())
}

#[tokio::test]
async fn groups_formats_across_batches_and_queues_one_conversion_per_book() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = service(&tmp)?;
    start(
        &s,
        vec![
            entry("a/书.htm", "htm"),
            entry("a/书.docx", "docx"),
            entry("b/书.docx", "other"),
            entry("另一本.docx", "third"),
            entry("另一本.epub", "epub"),
        ],
        "文集",
        true,
    )
    .await?;
    let mut files = vec![];
    for text in ["epub", "docx", "other", "third", "htm"] {
        let i = s.db.run(claim)?.unwrap();
        files.push(publish(&s, &i, text).await?);
    }
    assert_eq!(files[1]["book"], files[4]["book"]);
    assert_eq!(files[0]["book"], files[3]["book"]);
    assert_ne!(files[1]["book"], files[2]["book"]);
    assert_eq!(fs::read_to_string(s.app.config.books_dir.join("书.docx"))?, "docx");
    assert!(string(&files[2], "path")?.starts_with("书-"));
    storage::scan(&s).await?;
    let again = list(&s, vec![entry("copy.docx", "docx")])?;
    assert_eq!(s.db.run(|c| again.response(c))?["items"][0]["known"], true);
    start(
        &s,
        vec![entry("copy.docx", "docx"), entry("a/书.html", "html")],
        "待看",
        true,
    )
    .await?;
    let i = s.db.run(claim)?.unwrap();
    let (fid, reused) = i.download(&s).await?;
    assert!(reused && files[1]["id"] == fid);
    s.db.run(|c| i.complete(c, &fid, reused))?;
    let i = s.db.run(claim)?.unwrap();
    assert_eq!(publish(&s, &i, "html").await?["book"], files[1]["book"]);
    s.db.run(|c| {
        assert_eq!(status(c)?["reused"], 1);
        assert_eq!(db::page(c, &json!({"shelf":"文集"}))?["total"], 3);
        let page = db::page(c, &json!({"shelf":"待看"}))?;
        assert_eq!(page["total"], 1);
        assert_eq!(page["items"][0]["files"].as_array().unwrap().len(), 3);
        let jobs = db::rows(
            c,
            "SELECT json_quote(format) FROM jobs j JOIN files f ON j.file=f.id WHERE j.state='waiting'",
            [],
        )?;
        assert_eq!(jobs, vec![json!("DOCX"), json!("DOCX")]);
        Ok(())
    })
}

#[tokio::test]
async fn reuses_local_upload_by_hash_but_not_after_replacement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = service(&tmp)?;
    let upload = jobs::ingest(&s, "old.txt", Body::from("same"), jobs::Origin::Upload).await?;
    start(&s, vec![entry("new.txt", "same")], "", false).await?;
    let i = s.db.run(claim)?.unwrap();
    assert_eq!(publish(&s, &i, "same").await?["id"], upload["file"]);
    let root = &s.app.config.books_dir;
    assert!(!root.join("new.txt").exists());
    fs::rename(root.join("old.txt"), root.join("moved.txt"))?;
    assert!(!reusable(&s, string(&upload, "file")?).await?);
    fs::write(root.join("old.txt"), "xxxx")?;
    assert!(!reusable(&s, string(&upload, "file")?).await?);
    start(&s, vec![entry("old.txt", "same")], "", false).await?;
    let i = s.db.run(claim)?.unwrap();
    let new = publish(&s, &i, "same").await?;
    assert_ne!(new["id"], upload["file"]);
    assert_eq!(fs::read_to_string(root.join("old.txt"))?, "xxxx");
    assert_eq!(fs::read_to_string(root.join(string(&new, "path")?))?, "same");
    Ok(())
}

#[tokio::test]
async fn restart_cancellation_and_retry_leave_completed_files_alone() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = service(&tmp)?;
    let b = start(
        &s,
        vec![entry("a.txt", "a"), entry("b.txt", "b"), entry("c.txt", "c")],
        "",
        false,
    )
    .await?;
    assert!(start(&s, vec![entry("x.txt", "x")], "", false).await.is_err());
    let i = s.db.run(claim)?.unwrap();
    publish(&s, &i, "a").await?;
    let i = s.db.run(claim)?.unwrap();
    let scratch = s.app.config.books_dir.join(i.staging()?);
    let unrelated = s.app.config.books_dir.join(".upload-other");
    fs::write(&scratch, "partial")?;
    fs::write(&unrelated, "keep")?;
    drop(s);
    let s = service(&tmp)?;
    recover(&s)?;
    assert!(!scratch.exists() && unrelated.exists());
    let i = s.db.run(claim)?.unwrap();
    assert_eq!(i.path, "b.txt");
    assert!(action(&s, &json!({"action":"cancel","id":"old"})).await.is_err());
    let stop = action(&s, &json!({"action":"cancel","id":b["id"]})).await?;
    assert_eq!(stop["running"], "b.txt");
    assert_eq!(stop["cancelled"], 1);
    s.db.run(|c| {
        c.execute(
            "UPDATE github_items SET state='failed',note='interrupted' WHERE state='running'",
            [],
        )?;
        assert_eq!(status(c)?["errors"][0]["path"], "b.txt");
        Ok(())
    })?;
    let retry = action(&s, &json!({"action":"retry","id":b["id"]})).await?;
    assert_eq!(retry["waiting"], 1);
    assert_eq!(retry["errors"], json!([]));
    let i = s.db.run(claim)?.unwrap();
    publish(&s, &i, "b").await?;
    assert!(s.db.run(claim)?.is_none());
    assert_eq!(action(&s, &json!({"action":"status"})).await?["done"], 2);
    Ok(())
}

#[tokio::test]
async fn watches_only_completed_selected_paths_and_retains_previous_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = service(&tmp)?;
    let mut p = list(&s, vec![entry("a.txt", "first"), entry("b.txt", "skip")])?;
    p.url = "https://github.com/user/books".into();
    s.db.run(|c| p.start(c, &json!({"preview":p.token,"paths":["a.txt"],"watch":true})))?;
    let first = s.db.run(claim)?.unwrap();
    let original = publish(&s, &first, "first").await?;
    let mut next = list(
        &s,
        vec![entry("a.txt", "second"), entry("b.txt", "new"), entry("c.txt", "added")],
    )?;
    next.url = p.url.clone();
    next.revision = "a".repeat(40);
    s.db.run(|c| {
        assert_eq!(queue_updates(c, &p.token, &p)?, 0);
        assert_eq!(queue_updates(c, &p.token, &next)?, 1);
        Ok(())
    })?;
    let update = s.db.run(claim)?.unwrap();
    assert_eq!(update.path, "a.txt");
    let newer = publish(&s, &update, "second").await?;
    assert_ne!(original["id"], newer["id"]);
    assert_eq!(
        fs::read_to_string(s.app.config.books_dir.join(string(&original, "path")?))?,
        "first"
    );
    action(&s, &json!({"action":"unwatch","id":p.token})).await?;
    assert!(s.db.run(|c| queue_updates(c, &p.token, &next)).is_err());
    Ok(())
}
