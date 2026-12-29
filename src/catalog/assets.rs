use super::*;
use crate::{covers, paths};
use axum::{body::Body, extract::OriginalUri};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tower::ServiceExt;
use tower_http::services::ServeFile;

fn find(s: &Service, path: &str) -> Result<Value> {
    s.db.run(|c| {
        let fid: String = c.query_row(
            "SELECT id FROM files WHERE present AND (path=?1 OR id=?1) ORDER BY source DESC LIMIT 1",
            [path],
            |r| r.get(0),
        )?;
        storage::file(c, &fid)
    })
}
pub(super) async fn read(State(s): State<Service>, headers: HeaderMap, Path(path): Path<String>) -> Api<Response> {
    let f = find(&s, &path)?;
    let name = string(&f, "path")?;
    if !matches!(paths::extension(name).as_str(), "pdf" | "epub" | "kepub") {
        return Ok(reader::read(State(s.app), headers, Path(name.into())).await);
    }
    let meta: Value =
        s.db.run(|c| Ok(c.query_row("SELECT meta FROM books WHERE id=?", [string(&f, "book")?], |r| r.get(0))?))?;
    let doc = if let Some(d) = f["doc"].as_str() {
        d.to_owned()
    } else {
        let path = storage::materialize(&s, &f, false).await?;
        let d = tokio::task::spawn_blocking(move || crate::progress::partial_md5(&path)).await??;
        s.db.run(|c| {
            c.execute("UPDATE files SET doc=? WHERE id=?", params![d, string(&f, "id")?])?;
            db::touch(c, string(&f, "book")?)
        })?;
        d
    };
    let authors = meta["authors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("、");
    let data = json!({"book":{"path":f["id"],"title":meta["title"],"authors":authors},"document":doc});
    Ok(web::page_with_layout(
        &s.app,
        &headers,
        if f["format"] == "PDF" {
            "reader_pdf"
        } else {
            "reader_epub"
        },
        "layouts/reader",
        string(&meta, "title")?,
        data,
    ))
}
pub(super) async fn asset(State(s): State<Service>, Path(fid): Path<String>, req: Request) -> Api<Response> {
    download(State(s), Path(fid), req).await
}
pub(super) async fn download(State(s): State<Service>, Path(path): Path<String>, req: Request) -> Api<Response> {
    let f = find(&s, &path)?;
    let name = string(&f, "path")?;
    let mime = crate::library::mime_for(name);
    let inline =
        req.uri().query() == Some("inline=1") && matches!(f["format"].as_str(), Some("PDF" | "EPUB" | "KEPUB" | "TXT"));
    let disposition = format!(
        "{}; filename*=UTF-8''{}",
        if inline { "inline" } else { "attachment" },
        paths::url_encode(paths::file_name(name))
    );
    if f["source"] == "dav" && !s.mirror() && !storage::cached(&s, &f)?.exists() {
        let dav = s.dav.as_ref().context("WebDAV 未配置")?;
        let mut r = dav.request(req.method().as_str(), name)?;
        if let Some(range) = req.headers().get("range") {
            r = r.header("Range", range);
        }
        if let Some(tag) = f["stamp"].as_str().filter(|t| t.starts_with('"')) {
            r = r.header("If-Match", tag);
        }
        let res = r.send().await?;
        if !res.status().is_success() {
            return Ok(res.status().into_response());
        }
        let mut out = Response::builder()
            .status(res.status())
            .header("content-type", mime)
            .header("content-disposition", disposition);
        for key in ["content-length", "content-range", "accept-ranges", "etag"] {
            if let Some(v) = res.headers().get(key) {
                out = out.header(key, v);
            }
        }
        return Ok(out.body(Body::from_stream(res.bytes_stream()))?);
    }
    let p = storage::materialize(&s, &f, false).await?;
    let res = ServeFile::new_with_mime(p, &mime.parse()?).oneshot(req).await?;
    let mut res = res.map(Body::new);
    res.headers_mut().insert("content-disposition", disposition.parse()?);
    Ok(res)
}
const MAX_THUMB_BYTES: usize = 512 * 1024;

// Book-level artwork is independent of the files' embedded covers. Use the
// content digest as both a cache key and a stable, same-origin URL on mirrors.
fn artwork_key(name: &str) -> Option<&str> {
    let key = name.strip_prefix("art-")?;
    (key.len() == 64 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then_some(key)
}

pub(super) fn is_artwork_url(url: &str) -> bool {
    url.strip_prefix("/thumb/").and_then(artwork_key).is_some()
}

async fn artwork(s: &Service, key: &str) -> Result<Option<Vec<u8>>> {
    let path = s.app.config.data_dir.join("artwork").join(format!("{key}.jpg"));
    let mut bytes = Vec::new();
    if let Ok(file) = tokio::fs::File::open(&path).await {
        file.take(MAX_THUMB_BYTES as u64 + 1).read_to_end(&mut bytes).await?;
        if bytes.len() <= MAX_THUMB_BYTES
            && bytes.starts_with(b"\xff\xd8")
            && format!("{:x}", Sha256::digest(&bytes)) == key
        {
            return Ok(Some(bytes));
        }
    }
    if s.mirror() {
        if let Ok(bytes) = remote_thumb(s, &format!("art-{key}")).await {
            if format!("{:x}", Sha256::digest(&bytes)) == key {
                return save_master(path, bytes).await.map(Some);
            }
        }
    }
    Ok(None)
}

async fn save_master(path: std::path::PathBuf, bytes: Vec<u8>) -> Result<Vec<u8>> {
    Ok(tokio::task::spawn_blocking(move || {
        if let Err(err) = crate::store::write_atomic(&path, &bytes) {
            tracing::debug!("cannot cache thumbnail: {err}");
        }
        bytes
    })
    .await?)
}

async fn remote_thumb(s: &Service, fid: &str) -> Result<Vec<u8>> {
    let _permit = s.cards.downloads.acquire().await?;
    let response = s
        .remote("GET", &format!("thumb/{fid}?master=2"))?
        .timeout(Duration::from_secs(8))
        .send()
        .await?;
    ensure!(
        response.status() == StatusCode::OK
            && response
                .headers()
                .get("content-type")
                .is_some_and(|v| v == "image/jpeg"),
        "缩略图不可用"
    );
    let bytes = storage::bounded(response, MAX_THUMB_BYTES).await?;
    tokio::task::spawn_blocking(move || {
        let format = image::ImageFormat::Jpeg;
        let reader = image::ImageReader::with_format(std::io::Cursor::new(&bytes), format);
        let (w, h) = reader.into_dimensions()?;
        ensure!(w <= covers::CARD_WIDTH && h <= covers::CARD_HEIGHT, "缩略图过大");
        image::load_from_memory_with_format(&bytes, format)?;
        Ok(bytes)
    })
    .await?
}

#[derive(serde::Deserialize)]
pub(super) struct ThumbQuery {
    w: Option<u32>,
    h: Option<u32>,
    master: Option<u8>,
}

pub(super) async fn thumb(
    State(s): State<Service>,
    headers: HeaderMap,
    Path(path): Path<String>,
    Query(query): Query<ThumbQuery>,
) -> Api<Response> {
    let art = artwork_key(&path);
    // Resolve the current, present file even on a cache hit. File IDs change
    // on replacement; artwork URLs already contain their content digest.
    let file = if art.is_none() { find(&s, &path)? } else { Value::Null };
    let id = match art {
        Some(_) => path.clone(),
        None => format!("{}:{}", string(&file, "id")?, string(&file, "stamp")?),
    };
    // Keep the digest-addressed artwork and the mirror's source byte-exact.
    let size = query.w.zip(query.h);
    let original = query.master == Some(2) || (art.is_some() && size.is_none());
    let variant = match size {
        _ if original => "master".to_string(),
        Some((w, h)) => format!("{w}x{h}"),
        None => "thumb".to_string(),
    };
    let _guard = s.cards.lock(&id).await;
    let mut cacheable = !original
        && size.is_none_or(|(w, h)| (1..=covers::CARD_WIDTH).contains(&w) && (1..=covers::CARD_HEIGHT).contains(&h));
    let key = format!("{}:{variant}:{id}", covers::CARD_CACHE);
    if cacheable {
        if let Some((etag, bytes)) = s.cards.get(&key).await {
            return Ok(jpeg_response(&headers, etag, bytes));
        }
    }
    let _load = s.cards.loads.acquire().await?;
    let source = if let Some(key) = art {
        artwork(&s, key).await?
    } else {
        embedded(&s, &file, &id).await?
    };
    let bytes = match source {
        Some(bytes) => bytes,
        None if art.is_none() && file["source"] != "local" => {
            // Do not persist a v1 offline fallback over a future v2 download.
            cacheable = false;
            let Ok(bytes) = tokio::fs::read(storage::thumb_path(&s, &file)?).await else {
                return Ok(StatusCode::NOT_FOUND.into_response());
            };
            bytes
        }
        None => return Ok(StatusCode::NOT_FOUND.into_response()),
    };
    let etag = format!(r#""{:x}-{}-{variant}""#, Sha256::digest(&bytes), covers::CARD_CACHE);
    if original || headers.get("if-none-match").is_some_and(|v| v == etag.as_str()) {
        return Ok(jpeg_response(&headers, etag, bytes));
    }
    let cards = s.cards.clone();
    let permit = cards.resize.clone().acquire_owned().await?;
    let response = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let output = covers::card_jpeg(&bytes, size).unwrap_or(bytes);
        if cacheable && output.len() <= MAX_THUMB_BYTES {
            cards.put(&key, &etag, &output);
        }
        jpeg_response(&headers, etag, output)
    })
    .await?;
    Ok(response)
}

fn jpeg_response(headers: &HeaderMap, etag: String, bytes: Vec<u8>) -> Response {
    if headers.get("if-none-match").is_some_and(|v| v == etag.as_str()) {
        return (StatusCode::NOT_MODIFIED, [("etag", etag)]).into_response();
    }
    (
        [
            ("content-type", "image/jpeg"),
            ("cache-control", "private, max-age=86400"),
            ("etag", etag.as_str()),
        ],
        bytes,
    )
        .into_response()
}

async fn embedded(s: &Service, f: &Value, id: &str) -> Result<Option<Vec<u8>>> {
    let store = s.app.library.store().clone();
    if f["source"] == "local" {
        // The old path-based thumbnail key needs the EPUB's internal cover
        // name. A file-identity hit avoids reopening the archive altogether.
        let key = format!("{}:master:{id}", covers::CARD_CACHE);
        if let Some((_, bytes)) = s.cards.get(&key).await {
            return Ok(Some(bytes));
        }
        let guard = s.cover.clone().lock_owned().await;
        let file = storage::materialize(s, f, false).await?;
        let Some(book) = s.app.library.book(string(f, "path")?).await else {
            return Ok(None);
        };
        let cards = s.cards.clone();
        return Ok(tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let bytes = covers::catalog_thumbnail(&store, &book, &file)?;
            if bytes.len() <= MAX_THUMB_BYTES {
                cards.put(&key, "", &bytes);
            }
            Some(bytes)
        })
        .await?);
    }

    let old = storage::thumb_path(s, f)?;
    let cache = old.with_extension(covers::CARD_CACHE);
    if let Ok(bytes) = tokio::fs::read(&cache).await {
        return Ok(Some(bytes));
    }
    // Use a pinned file offline, but never download a book to draw a card.
    let file = storage::cached(s, f)?;
    let mut source = None;
    if tokio::fs::metadata(&file).await.is_ok_and(|m| m.is_file()) {
        let guard = s.cover.clone().lock_owned().await;
        source = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let cover = crate::metadata::read_metadata(&file).cover?;
            covers::catalog_render(&store, &file, &cover)
        })
        .await?;
    }
    if source.is_none() && s.mirror() {
        source = remote_thumb(s, string(f, "id")?).await.ok();
    }
    if let Some(bytes) = source {
        return save_master(cache, bytes).await.map(Some);
    }
    Ok(None)
}

pub(super) async fn feed(
    State(s): State<Service>,
    h: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Query(mut query): Query<std::collections::BTreeMap<String, String>>,
) -> Api<Response> {
    let base = web::base_url(&s.app, &h);
    let esc = crate::opds::escape;
    let page = query
        .remove("page")
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(1)
        .clamp(1, 10000000);
    if matches!(
        uri.path(),
        "/" | "/opds/" | "/opds/authors" | "/opds/series" | "/opds/folders"
    ) {
        let path = if uri.path() == "/opds/" {
            "/".to_owned()
        } else {
            uri.path().to_owned()
        };
        let limit = s.app.config.page_size.clamp(1, 100) as u64;
        return Ok(s.db.task(move |c| navigation(c, &base, &path, page, limit)).await?);
    }
    let mut q =
        json!({"page":page,"q":query.get("q"),"sort":query.get("sort"),"limit":s.app.config.page_size.min(100)});
    let mut rules = vec![json!({"field":"present","value":1})];
    if !matches!(
        uri.path(),
        "/opds/books" | "/opds/reading" | "/opds/search" | "/opds/random"
    ) && !["/opds/folders/", "/opds/series/", "/opds/authors/"]
        .iter()
        .any(|prefix| uri.path().strip_prefix(prefix).is_some_and(|v| !v.is_empty()))
    {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    if uri.path() == "/opds/reading" {
        query.insert("status".into(), "reading".into());
    }
    if uri.path() == "/opds/random" {
        q["sort"] = json!("random");
        q["limit"] = json!(1);
    }
    for (param, k) in [("lang", "language"), ("status", "status"), ("format", "format")] {
        if let Some(v) = query.get(param) {
            if k == "language" && v.bytes().all(|b| b.is_ascii_alphabetic()) && !v.is_empty() {
                rules.push(json!({"field":k,"op":"primary","value":v}));
            } else {
                rules.push(json!({"field":k,"value":v}));
            }
        }
    }
    for (prefix, k) in [
        ("/opds/authors/", "authors"),
        ("/opds/series/", "series"),
        ("/opds/folders/", "folder"),
    ] {
        if let Some(v) = uri.path().strip_prefix(prefix) {
            let name = percent_encoding::percent_decode_str(v).decode_utf8()?;
            let value = if k == "folder" {
                format!("{}/", name.trim_end_matches('/'))
            } else {
                name.into_owned()
            };
            rules.push(json!({"field":k,"value":value}));
        }
    }
    q["filter"] = json!({"op":"and","rules":rules});
    let result = s.db.task(move |c| db::page(c, &q)).await?;
    let mut xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><feed xmlns="http://www.w3.org/2005/Atom" xmlns:opdshelf="https://github.com/danielpereod/opdshelf/ns" xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/"><id>urn:opdshelf:books:{}</id><title>OPDShelf</title><author><name>OPDShelf</name></author><link rel="start" type="{NAV}" href="{}/"/><updated>{}</updated><link rel="search" type="application/opensearchdescription+xml" href="{}/opds/opensearch.xml"/><opensearch:totalResults>{}</opensearch:totalResults>"#,
        esc(uri.path()),
        esc(&base),
        chrono::Utc::now().to_rfc3339(),
        esc(&base),
        result["total"]
    );
    for (rel, n) in [("self", page), ("next", page + 1), ("previous", page - 1)] {
        if n == 0 || (n > page && page * result["limit"].as_u64().unwrap() >= result["total"].as_u64().unwrap()) {
            continue;
        }
        let params = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(&query)
            .append_pair("page", &n.to_string())
            .finish();
        xml += &format!(
            r#"<link rel="{rel}" type="application/atom+xml;profile=opds-catalog;kind=acquisition" href="{}{}?{}"/>"#,
            esc(&base),
            esc(uri.path()),
            esc(&params)
        );
    }
    for b in result["items"].as_array().unwrap() {
        let m = &b["meta"];
        let title = esc(m["title"].as_str().unwrap_or_default());
        let updated = chrono::DateTime::from_timestamp(b["added"].as_i64().unwrap_or(0), 0).unwrap_or_default();
        xml += &format!(
            "<entry><id>urn:opdshelf:{}</id><title>{title}</title><updated>{}</updated>",
            esc(string(b, "id")?),
            updated.to_rfc3339()
        );
        for a in m["authors"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            xml += &format!("<author><name>{}</name></author>", esc(a));
        }
        let artwork = m["cover_url"].as_str().filter(|url| is_artwork_url(url));
        if let Some(url) = artwork {
            xml += &format!(
                r#"<link rel="http://opds-spec.org/image/thumbnail" type="image/jpeg" href="{}{url}"/>"#,
                esc(&base)
            );
        }
        for f in b["files"].as_array().unwrap().iter().filter(|f| f["present"] == 1) {
            let id = esc(string(f, "id")?);
            let mime = crate::library::mime_for(string(f, "path")?);
            if let Some(doc) = f["doc"].as_str() {
                xml += &format!("<opdshelf:document>{}</opdshelf:document>", esc(doc));
            }
            xml += &format!(
                r#"<link rel="http://opds-spec.org/acquisition" type="{mime}" href="{}/download/{id}" length="{}"/>"#,
                esc(&base),
                f["size"]
            );
            if artwork.is_none() && f["cover"] == 1 {
                xml += &format!(
                    r#"<link rel="http://opds-spec.org/image/thumbnail" href="{}/thumb/{id}"/>"#,
                    esc(&base)
                );
            }
        }
        xml += "</entry>";
    }
    xml += "</feed>";
    Ok((
        [(
            "content-type",
            "application/atom+xml;profile=opds-catalog;kind=acquisition;charset=utf-8",
        )],
        xml,
    )
        .into_response())
}

const NAV: &str = "application/atom+xml;profile=opds-catalog;kind=navigation";
const ACQ: &str = "application/atom+xml;profile=opds-catalog;kind=acquisition";

fn navigation(c: &Connection, base: &str, path: &str, page: u64, limit: u64) -> Result<Response> {
    let esc = crate::opds::escape;
    let base = esc(base);
    let date = chrono::Utc::now().to_rfc3339();
    let mut entries = Vec::new();
    let mut more = false;
    if path == "/" {
        for (name, title, kind) in [
            ("books", "全部书籍", ACQ),
            ("reading", "在读", ACQ),
            ("authors", "作者", NAV),
            ("series", "系列", NAV),
            ("folders", "目录", NAV),
        ] {
            entries.push((title.to_owned(), format!("/opds/{name}"), kind));
        }
    } else {
        let sql=match path {
            "/opds/authors"=>"SELECT a.value AS name FROM books b,json_each(b.meta,'$.authors') a WHERE a.type='text' AND EXISTS(SELECT 1 FROM files WHERE book=b.id AND present)",
            "/opds/series"=>"SELECT meta->>'series' AS name FROM books b WHERE EXISTS(SELECT 1 FROM files WHERE book=b.id AND present)",
            "/opds/folders"=>"SELECT coalesce(nullif(rtrim(path,replace(path,'/','')),''),'./') AS name FROM files WHERE present",
            _=>bail!("未知导航")
        };
        let mut stmt=c.prepare(&format!("SELECT DISTINCT name FROM ({sql}) WHERE typeof(name)='text' AND trim(name)<>'' ORDER BY name COLLATE NOCASE,name LIMIT ? OFFSET ?"))?;
        let mut rows = stmt.query(params![(limit + 1) as i64, ((page - 1) * limit) as i64])?;
        while let Some(row) = rows.next()? {
            if entries.len() == limit as usize {
                more = true;
                break;
            }
            let name: String = row.get(0)?;
            let encoded = paths::url_encode(&name).replace('/', "%2F");
            let title = if name == "./" { "根目录".to_string() } else { name };
            entries.push((title, format!("{path}/{encoded}"), ACQ));
        }
    }
    let mut xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><feed xmlns="http://www.w3.org/2005/Atom"><id>urn:opdshelf:nav:{path}</id><title>OPDShelf</title><author><name>OPDShelf</name></author><updated>{date}</updated><link rel="start" type="{NAV}" href="{base}/"/><link rel="search" type="application/opensearchdescription+xml" href="{base}/opds/opensearch.xml"/>"#
    );
    for (rel, n, show) in [
        ("self", page, true),
        ("next", page + 1, more),
        ("previous", page - 1, page > 1 && path != "/"),
    ] {
        if show {
            xml += &format!(r#"<link rel="{rel}" type="{NAV}" href="{base}{path}?page={n}"/>"#);
        }
    }
    for (title, href, kind) in entries {
        xml += &format!(
            r#"<entry><id>urn:opdshelf:nav:{href}</id><title>{}</title><updated>{date}</updated><link rel="subsection" type="{kind}" href="{base}{href}"/></entry>"#,
            esc(&title)
        );
    }
    xml += "</feed>";
    Ok(([("content-type", NAV)], xml).into_response())
}
