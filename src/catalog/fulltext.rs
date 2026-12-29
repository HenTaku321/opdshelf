//! The text index is a disposable sidecar. Never hold the catalog mutex while
//! decompressing chapters, merging FTS segments, or searching the corpus.
use super::*;
use html5ever::tokenizer::{
    BufferQueue, CharacterTokens, StartTag, TagToken, Token, TokenSink, TokenSinkResult, Tokenizer,
};
use rusqlite::params_from_iter;
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::Read,
    path::Path,
};

const ELIGIBLE: &str = "f.present=1 AND f.source='local' AND f.format IN ('EPUB','KEPUB')";
const CURRENT: &str = "i.fid=f.id AND i.stamp=f.stamp AND i.size=f.size";
fn open(dir: &Path) -> Result<Connection> {
    let c = Connection::open(dir.join("text-v1.sqlite3"))?;
    c.busy_timeout(Duration::from_secs(5))?;
    c.execute_batch(
        "PRAGMA cache_size=-1024; PRAGMA temp_store=FILE; PRAGMA mmap_size=0;
        PRAGMA synchronous=NORMAL;",
    )?;
    c.execute(
        "ATTACH DATABASE ? AS lib",
        [dir.join("library.sqlite3").to_str().context("目录无效")?],
    )?;
    c.execute_batch("PRAGMA lib.cache_size=-512;")?;
    Ok(c)
}
fn init(c: &Connection) -> Result<()> {
    c.execute_batch("PRAGMA main.journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS indexed(fid TEXT PRIMARY KEY,stamp TEXT,size INTEGER,first INTEGER,last INTEGER,state TEXT);
        CREATE VIRTUAL TABLE IF NOT EXISTS passages USING fts5(body,fid UNINDEXED,section UNINDEXED,tokenize='unicode61',columnsize=0);")?;
    Ok(())
}

// Word boundaries for unsegmented Han text. U+200B is a unicode61 separator;
// remove it from the returned snippets. Keep Western words intact.
fn segment(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut prev_han = false;
    for ch in input
        .chars()
        .filter(|x| !matches!(x, '\u{200b}' | '\u{1}' | '\u{2}' | '\0'))
    {
        let han = matches!(ch,'\u{3400}'..='\u{9fff}'|'\u{f900}'..='\u{faff}'|'\u{20000}'..='\u{323af}');
        if (han || prev_han) && !result.is_empty() {
            result.push('\u{200b}');
        }
        prev_han = han;
        result.push(ch);
    }
    result
}
#[derive(Default)]
struct Body {
    visible: Cell<bool>,
    hidden: Cell<usize>,
    text: RefCell<String>,
}
impl TokenSink for Body {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        match token {
            TagToken(t) => {
                let start = t.kind == StartTag;
                match &*t.name {
                    "body" | "xhtml:body" => self.visible.set(start),
                    "script" | "style" | "template" | "noscript" | "svg" => {
                        if !t.self_closing {
                            self.hidden.set(if start {
                                self.hidden.get() + 1
                            } else {
                                self.hidden.get().saturating_sub(1)
                            });
                        }
                    }
                    "p" | "br" | "div" | "li" | "td" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote"
                    | "section" => self.text.borrow_mut().push(' '),
                    _ => {}
                }
            }
            CharacterTokens(s) if self.visible.get() && self.hidden.get() == 0 => self.text.borrow_mut().push_str(&s),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}
fn extract(input: &str) -> String {
    let queue = BufferQueue::default();
    let tokenizer = Tokenizer::new(Body::default(), Default::default());
    // Small tendrils so the tokenizer doesn't retain a copy of the full chapter.
    let mut rest = input;
    while !rest.is_empty() {
        let mut n = rest.len().min(32768);
        while !rest.is_char_boundary(n) {
            n -= 1;
        }
        queue.push_back(rest[..n].into());
        let _ = tokenizer.feed(&queue);
        rest = &rest[n..];
    }
    tokenizer.end();
    tokenizer.sink.text.into_inner()
}
fn insert(c: &Connection, path: &Path, fid: &str) -> Result<(i64, i64)> {
    let mut archive = zip::ZipArchive::new(File::open(path)?)?;
    let spine = maintenance::spine(&mut archive, false)?;
    let mut put = c.prepare_cached("INSERT INTO passages(body,fid,section) VALUES(?,?,?)")?;
    let mut budget = 128 * 1024 * 1024u64;
    let mut first = 0;
    let mut last = 0;
    for (idx, name) in spine.iter().enumerate() {
        let file = archive.by_name(name)?;
        let limit = budget.min(8 * 1024 * 1024);
        ensure!(file.size() <= limit, "章节解压超限");
        let mut raw = String::new();
        file.take(limit + 1).read_to_string(&mut raw)?;
        ensure!(raw.len() as u64 <= limit, "章节解压超限");
        budget -= raw.len() as u64;
        let text = extract(&raw);
        drop(raw);
        // Overlap adjacent chunks for phrases up to the query length. Prefer
        // whitespace at the boundary to avoid manufacturing half-words.
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let mut end = rest.char_indices().nth(3200).map_or(rest.len(), |(i, _)| i);
            if end < rest.len() {
                end += rest[end..]
                    .chars()
                    .take(100)
                    .take_while(|x| x.is_alphanumeric() && x.is_ascii())
                    .map(char::len_utf8)
                    .sum::<usize>();
            }
            let piece = rest[..end].split_whitespace().collect::<Vec<_>>().join(" ");
            if !piece.is_empty() {
                put.execute(params![segment(&piece), fid, idx as i64])?;
                last = c.last_insert_rowid();
                if first == 0 {
                    first = last;
                }
            }
            if end == rest.len() {
                break;
            }
            let mut at = rest[..end].char_indices().rev().nth(100).unwrap().0;
            while at > 0 && rest.as_bytes()[at - 1].is_ascii_alphanumeric() && end - at < 512 {
                at -= 1;
            }
            rest = &rest[at..];
        }
    }
    ensure!(first != 0, "未提取到正文");
    Ok((first, last))
}
fn cleanup(c: &mut Connection) -> Result<()> {
    let stale=db::rows(c,&format!("SELECT json_array(i.fid,i.first,i.last) FROM indexed i WHERE NOT EXISTS(SELECT 1 FROM lib.files f WHERE {CURRENT} AND {ELIGIBLE}) LIMIT 100"),[])?;
    for v in stale {
        let tx = c.transaction()?;
        tx.execute("DELETE FROM passages WHERE rowid BETWEEN ? AND ?", params![v[1], v[2]])?;
        // rusqlite serializes a JSON string with quotation marks. Bind the
        // underlying text or the stale ID will block indexing its replacement.
        let fid = v[0].as_str().context("索引文件 ID 无效")?;
        ensure!(tx.execute("DELETE FROM indexed WHERE fid=?", [fid])? == 1);
        tx.commit()?;
    }
    Ok(())
}
fn index_next(c: &mut Connection, root: &Path) -> Result<bool> {
    // A rescan can invalidate more than one cleanup batch. Leave stale IDs
    // to cleanup instead of attempting to insert their primary keys twice.
    let row = c
        .query_row(
            &format!(
                "SELECT f.id,f.path,f.stamp,f.size FROM lib.files f WHERE {ELIGIBLE}
          AND NOT EXISTS(SELECT 1 FROM indexed i WHERE i.fid=f.id) ORDER BY f.rowid DESC LIMIT 1"
            ),
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((fid, path, stamp, size)) = row else {
        return Ok(false);
    };
    let mut tx = c.transaction()?;
    let mut sp = tx.savepoint()?;
    let (first, last, state) = match storage::local(root, &path).and_then(|p| insert(&sp, &p, &fid)) {
        Ok((a, b)) => {
            sp.commit()?;
            (a, b, "ok")
        }
        Err(e) => {
            sp.rollback()?;
            drop(sp);
            tracing::warn!("EPUB index {fid}: {e}");
            (0, 0, "failed")
        }
    };
    tx.execute(
        "INSERT INTO indexed VALUES(?,?,?,?,?,?)",
        params![fid, stamp, size, first, last, state],
    )?;
    tx.commit()?;
    Ok(true)
}
pub(super) async fn run(s: Service) {
    loop {
        let worker = s.clone();
        let res = tokio::task::spawn_blocking(move || -> Result<()> {
            let mut c = open(&worker.app.config.data_dir)?;
            init(&c)?;
            cleanup(&mut c)?;
            for _ in 0..100 {
                if !index_next(&mut c, &worker.app.config.books_dir)? {
                    break;
                }
                std::thread::sleep(Duration::from_millis(35));
            }
            Ok(())
        })
        .await;
        let delay = match res {
            Ok(Ok(())) => 10,
            e => {
                tracing::warn!("text index: {e:?}");
                60
            }
        };
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}
pub(super) fn search(dir: &Path, v: &Value) -> Result<Value> {
    let c = open(dir)?;
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE name='indexed')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        init(&c)?;
    }
    c.execute_batch("PRAGMA query_only=ON")?;
    let q = v["q"].as_str().unwrap_or("").trim();
    ensure!(q.chars().count() <= 96, "搜索词请限制在 96 字以内");
    let after = v["after"].as_i64().unwrap_or(0).max(0);
    let mut args = vec![];
    let filters = db::book_conditions(&c, v, &mut args, "lib")?;
    // Evaluate JSON rules once per book, not for every matching passage.
    // Scope both the indexing counters and the cursor to the same set.
    let mut eligible = ELIGIBLE.to_owned();
    if !filters.is_empty() {
        eligible.push_str(&format!(
            " AND f.book IN (SELECT b.id FROM lib.books b WHERE {})",
            filters.join(" AND ")
        ));
    }
    let mut counts: Value = c.query_row(
        &format!(
            "SELECT json_object('total',count(*),'ready',count(*) FILTER(WHERE i.state='ok'),
            'failed',count(*) FILTER(WHERE i.state='failed'))
            FROM lib.files f LEFT JOIN indexed i ON {CURRENT} WHERE {eligible}"
        ),
        params_from_iter(&args),
        |r| r.get(0),
    )?;
    let mut items = vec![];
    if q.chars().any(char::is_alphanumeric) {
        let expr = format!("\"{}\"", segment(q).replace('"', "\"\""));
        let sql = format!("SELECT passages.rowid,f.id,b.title,b.meta->'authors',section,snippet(passages,0,char(1),char(2),'…',45)
            FROM passages JOIN lib.files f ON f.id=passages.fid JOIN indexed i ON {CURRENT} JOIN lib.books b ON b.id=f.book
            WHERE {eligible} AND i.state='ok' AND passages MATCH ? AND passages.rowid>?
            ORDER BY passages.rowid LIMIT 41");
        args.extend([expr.into(), after.into()]);
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(&args))?;
        let mut cursor = after;
        while let Some(row) = rows.next()? {
            if items.len() == 40 {
                counts["next"] = json!(cursor);
                break;
            }
            cursor = row.get(0)?;
            let snippet: String = row.get(5)?;
            items.push(json!({
                "file":row.get::<_,String>(1)?, "title":row.get::<_,String>(2)?,
                "authors":row.get::<_,Option<Value>>(3)?, "section":row.get::<_,i64>(4)?,
                "snippet":snippet.replace('\u{200b}',"").chars().take(1024).collect::<String>()
            }));
        }
    }
    counts["items"] = json!(items);
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filter_books_before_paginating_passages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path())?;
        db.run(|c| {
            c.execute_batch(
                r#"
                INSERT INTO books(id,meta) VALUES
                ('a','{"title":"尼采研究","authors":["他人"]}'),
                ('b','{"title":"文选","authors":["合著者","弗里德里希·尼采"],"language":"zh-CN","shelves":["文学"]}'),
                ('c','{"title":"书信","authors":["尼采"],"language":"de"}');
                INSERT INTO files(id,book,path,source,stamp,size,modified,format) VALUES
                ('1','a','1.epub','local','x',1,0,'EPUB'),
                ('2','b','2.epub','local','x',1,0,'EPUB'),
                ('3','c','3.epub','local','x',1,0,'EPUB');
                INSERT INTO shelves VALUES('中文选集','{"op":"and","rules":[
                    {"field":"language","op":"primary","value":"zh"},
                    {"field":"format","value":"EPUB"}]}');"#,
            )?;
            Ok(())
        })?;
        let mut c = open(dir.path())?;
        init(&c)?;
        let tx = c.transaction()?;
        for (fid, first, last) in [("1", 1, 45), ("2", 46, 86), ("3", 87, 87)] {
            tx.execute(
                "INSERT INTO indexed VALUES(?,'x',1,?,?,'ok')",
                params![fid, first, last],
            )?;
            for section in first..=last {
                tx.execute(
                    "INSERT INTO passages(rowid,body,fid,section) VALUES(?1,?2,?3,?1)",
                    params![section, segment("谈贝多芬"), fid],
                )?;
            }
        }
        tx.commit()?;
        let find = |v: &Value| search(dir.path(), v);
        let mut q = json!({"q":"贝多芬","filter":{"field":"authors","op":"contains","value":"尼采"}});
        assert_eq!(find(&q)?["total"], 2);
        q["shelf"] = json!("中文选集");
        let page = find(&q)?;
        assert_eq!(page["ready"], 1);
        assert_eq!(page["items"].as_array().unwrap().len(), 40);
        assert_eq!(page["items"][0]["section"], 46);
        q["after"] = page["next"].clone();
        let last = find(&q)?;
        assert_eq!(last["items"].as_array().unwrap().len(), 1);
        assert_eq!(last["items"][0]["section"], 86);
        assert!(last["next"].is_null());
        q["shelf"] = json!("文学");
        assert_eq!(find(&q)?, last);
        assert_eq!(find(&json!({"q":"贝多芬"}))?["items"][0]["file"], "1");
        assert!(find(&json!({"q":"","filter":{"field":"unknown","value":"x"}})).is_err());
        db.run(|c| {
            c.execute("UPDATE files SET stamp='new' WHERE id='2'", [])?;
            Ok(())
        })?;
        let stale = find(&q)?;
        assert_eq!(stale["ready"], 0);
        assert_eq!(stale["items"], json!([]));
        Ok(())
    }

    #[test]
    fn search_body_and_expire() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path()).unwrap();
        let html="<html><head><title>密语</title></head><body><p>客观<b>知</b>识 &amp; Logic</p><script>密语</script><style>密语</style></body></html>";
        let text = extract(html);
        assert_eq!(text.trim(), "客观知识 & Logic");
        db.run(|c|{c.execute_batch(r#"INSERT INTO books(id,meta) VALUES('b','{"title":"测试"}'); INSERT INTO files(id,book,path,source,stamp,size,modified,format) VALUES('f','b','t.epub','local','one',1,0,'EPUB');"#)?;Ok(())}).unwrap();
        let mut c = open(dir.path()).unwrap();
        init(&c).unwrap();
        c.execute(
            "INSERT INTO passages(rowid,body,fid,section) VALUES(1,?,'f',7)",
            [segment(&text)],
        )
        .unwrap();
        c.execute("INSERT INTO indexed VALUES('f','one',1,1,1,'ok')", [])
            .unwrap();
        let find = |q: &str| search(dir.path(), &json!({"q":q})).unwrap()["items"].clone();
        assert_eq!(find("观知")[0]["section"], 7);
        assert_eq!(find("logic")[0]["file"], "f");
        assert_eq!(find("密语"), json!([]));
        assert_eq!(find("\" OR *"), json!([]));
        db.run(|c| {
            c.execute_batch("UPDATE files SET stamp='two'")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(find("知识"), json!([]));
        cleanup(&mut c).unwrap();
        assert_eq!(
            c.query_row("SELECT count(*) FROM indexed", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM passages", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
