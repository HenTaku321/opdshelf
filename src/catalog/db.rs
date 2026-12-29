use super::*;
use rusqlite::params_from_iter;
use std::fs;

#[derive(Clone)]
pub struct Db(Arc<std::sync::Mutex<Connection>>);
impl Db {
    pub fn open(dir: &std::path::Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let mut c = Connection::open(dir.join("library.sqlite3"))?;
        c.execute_batch(include_str!("schema.sql"))?;
        if get(&c, "imported")?.is_none() {
            let tx = c.transaction()?;
            let backup = dir.join("legacy-backup");
            for name in [
                "metadata",
                "progress",
                "marks",
                "marks-cleared",
                "annotations",
                "bookmarks",
                "stats",
                "document-ids",
            ] {
                let file = dir.join(format!("{name}.json"));
                if !file.try_exists()? {
                    continue;
                }
                fs::create_dir_all(&backup)?;
                let dest = backup.join(file.file_name().unwrap());
                if !dest.try_exists()? {
                    fs::copy(&file, &dest)?;
                }
                let raw = fs::read_to_string(file)?;
                tx.execute(
                    "INSERT INTO legacy SELECT ?1,key,json_quote(value) FROM json_each(?2)",
                    params![name, raw],
                )?;
            }
            set(&tx, "imported", "1")?;
            tx.commit()?;
        }
        Ok(Self(Arc::new(std::sync::Mutex::new(c))))
    }
    pub fn run<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut c = self.0.lock().map_err(|_| anyhow!("catalog unavailable"))?;
        f(&mut c)
    }
    pub async fn task<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.run(f)).await?
    }
}
pub fn get(c: &Connection, k: &str) -> Result<Option<String>> {
    Ok(c.query_row("SELECT value FROM settings WHERE key=?", [k], |r| r.get(0))
        .optional()?)
}
pub fn set(c: &Connection, k: &str, v: &str) -> Result<()> {
    c.execute("INSERT OR REPLACE INTO settings VALUES(?,?)", [k, v])?;
    Ok(())
}
pub fn touch(c: &Connection, book: &str) -> Result<()> {
    c.execute("UPDATE books SET meta=meta WHERE id=?", [book])?;
    Ok(())
}
pub fn rows(c: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Value>> {
    let mut stmt = c.prepare_cached(sql)?;
    let res = stmt.query_map(args, |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(res)
}
pub fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 4096)
        .ok_or_else(|| anyhow!("缺少或无效字段 {k}"))
}
const FIELDS: &[&str] = &[
    "title",
    "authors",
    "language",
    "publisher",
    "series",
    "identifier",
    "description",
    "tags",
    "shelves",
    "status",
    "favorite",
    "rating",
    "date",
    "series_index",
    "cover_url",
];
fn validate(k: &str, v: &Value) -> Result<()> {
    ensure!(FIELDS.contains(&k), "未知字段 {k}");
    if v.is_null() && !matches!(k, "title" | "status" | "tags" | "shelves" | "authors" | "favorite") {
        return Ok(());
    }
    let valid = match k {
        "tags" | "shelves" | "authors" => v.as_array().is_some_and(|a| {
            a.len() <= 100
                && a.iter()
                    .all(|s| s.as_str().is_some_and(|t| !t.trim().is_empty() && t.len() <= 256))
        }),
        "status" => matches!(
            v.as_str(),
            Some("unread" | "want" | "reading" | "paused" | "finished" | "abandoned")
        ),
        "favorite" => v.is_boolean(),
        "rating" => v.as_u64().is_some_and(|n| n <= 5),
        "title" => v.as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= 1024),
        "cover_url" => v
            .as_str()
            .is_some_and(|s| s.is_empty() || s.starts_with("https://") || assets::is_artwork_url(s)),
        _ => v.as_str().is_some_and(|s| s.len() <= 16384),
    };
    ensure!(valid, "无效字段 {k}");
    Ok(())
}
pub fn edit(c: &mut Connection, v: &Value, mirror: bool) -> Result<Value> {
    let tx = c.transaction()?;
    let batch = id();
    let mut conflicts = vec![];
    let mut changes = vec![];
    if v["undo"].is_string() {
        let mut st = tx.prepare("SELECT book,before,after FROM edits WHERE batch=?")?;
        let mut rs = st.query([string(v, "undo")?])?;
        while let Some(r) = rs.next()? {
            let book: String = r.get(0)?;
            let before: Value = r.get(1)?;
            let after: Value = r.get(2)?;
            let mut current: Value = tx.query_row("SELECT meta FROM books WHERE id=?", [&book], |r| r.get(0))?;
            let old = current.clone();
            for k in FIELDS {
                if before[*k] != after[*k] {
                    ensure!(after[*k] == current[*k], "字段已更改，无法撤销");
                    current[*k] = before[*k].clone();
                }
            }
            changes.push((book, old, current));
        }
        ensure!(!changes.is_empty(), "找不到该操作");
    } else {
        let ids = v["ids"].as_array().ok_or_else(|| anyhow!("请选择书籍"))?;
        ensure!((1..=200).contains(&ids.len()), "每批 1–200 本");
        for i in ids {
            let book = i.as_str().ok_or_else(|| anyhow!("无效书籍"))?.to_owned();
            let old: Value = tx.query_row("SELECT meta FROM books WHERE id=?", [&book], |r| r.get(0))?;
            let mut new = old.clone();
            for (k, val) in v["patch"].as_object().ok_or_else(|| anyhow!("缺少修改内容"))? {
                validate(k, val)?;
                if v["fill"] == true && !matches!(&old[k], Value::Null) && old[k] != "" && old[k] != json!([]) {
                    continue;
                }
                if v["base"].is_object() && old[k] != v["base"][k] && old[k] != *val {
                    conflicts.push(k);
                    continue;
                }
                if v["append"] == true && matches!(k.as_str(), "tags" | "shelves") {
                    let mut a = old[k].as_array().cloned().unwrap_or_default();
                    for x in val.as_array().unwrap() {
                        if !a.contains(x) {
                            a.push(x.clone());
                        }
                    }
                    new[k] = Value::Array(a);
                    validate(k, &new[k])?;
                } else {
                    new[k] = val.clone();
                }
            }
            changes.push((book, old, new));
        }
    }
    for (book, old, mut new) in changes {
        if old == new {
            continue;
        }
        if new["status"] != old["status"] {
            // A fresh mirror can receive the saved position after the status.
            // Keep the position for resume, but don't treat it as a new read.
            if new["status"] == "unread" {
                let time = now();
                // A desktop can mark unread, resume reading, then reconnect.
                // Compare progress against the edit time, not the upload time.
                let marked = v["unread_at"].as_i64().filter(|t| (1..=time).contains(t));
                new["unread_at"] = json!(marked.unwrap_or(time));
            } else if let Some(meta) = new.as_object_mut() {
                meta.remove("unread_at");
            }
        }
        if mirror {
            let mut patch = json!({});
            for k in FIELDS {
                if old[*k] != new[*k] {
                    patch[*k] = new[*k].clone();
                }
            }
            if patch["status"] == "unread" {
                patch["unread_at"] = new["unread_at"].clone();
            }
            tx.execute(
                "INSERT INTO outbox(book,base,patch) VALUES(?,?,?)",
                params![book, old, patch],
            )?;
        }
        tx.execute("INSERT INTO edits VALUES(?,?,?,?)", params![batch, book, old, new])?;
        tx.execute("UPDATE books SET meta=? WHERE id=?", params![new, book])?;
    }
    let current = if conflicts.is_empty() {
        Value::Null
    } else {
        tx.query_row("SELECT meta FROM books WHERE id=?", [v["ids"][0].as_str()], |r| {
            r.get::<_, Value>(0)
        })?
    };
    tx.commit()?;
    Ok(json!({"undo":batch,"conflicts":conflicts,"current":current}))
}

// Only fixed expressions may become SQL. User input always goes into bound parameters.
fn rule(v: &Value, args: &mut Vec<rusqlite::types::Value>, depth: usize, schema: &'static str) -> Result<String> {
    ensure!(depth < 8 && args.len() < 100, "筛选条件过多");
    if let Some(a) = v["rules"].as_array() {
        ensure!(!a.is_empty() && a.len() <= 32, "无效规则组");
        let parts = a
            .iter()
            .map(|x| rule(x, args, depth + 1, schema))
            .collect::<Result<Vec<_>>>()?;
        return Ok(match string(v, "op")? {
            "and" => format!("({})", parts.join(" AND ")),
            "or" => format!("({})", parts.join(" OR ")),
            "not" if parts.len() == 1 => format!("NOT ({})", parts[0]),
            _ => bail!("未知规则组"),
        });
    }
    let k = string(v, "field")?;
    let val = &v["value"];
    if k == "language" && v["op"] == "primary" {
        let code = string(v, "value")?;
        ensure!(code.bytes().all(|b| b.is_ascii_alphabetic()), "无效语言代码");
        args.push(code.to_owned().into());
        return Ok("instr(lower(replace(b.meta->>'language','_','-'))||'-',lower(?)||'-')=1".into());
    }
    let cmp = match v["op"].as_str().unwrap_or("eq") {
        "eq" => "=",
        "gt" => ">",
        "lt" => "<",
        "ge" => ">=",
        "le" => "<=",
        "contains" => "contains",
        _ => bail!("未知操作符"),
    };
    let arg = match val {
        Value::String(s) if s.len() < 1024 => s.clone().into(),
        Value::Bool(b) => (*b as i64).into(),
        Value::Number(n) => n.as_f64().unwrap().into(),
        _ => bail!("无效筛选值"),
    };
    args.push(arg);
    let clause = |expr: &str| {
        if cmp == "contains" {
            format!("instr(lower(coalesce({expr},'')),lower(?))>0")
        } else {
            format!("coalesce({expr} {cmp} ? COLLATE NOCASE,0)")
        }
    };
    Ok(match k {
        "tags" | "shelves" | "authors" => format!(
            "EXISTS(SELECT 1 FROM json_each(b.meta,'$.{k}') WHERE {})",
            clause("value")
        ),
        "format" | "size" | "health" | "modified" | "path" | "source" | "present" | "pinned" => format!(
            "EXISTS(SELECT 1 FROM {schema}.files f WHERE f.book=b.id {} AND {})",
            if k == "present" { "" } else { "AND f.present=1" },
            clause(&format!("f.{k}"))
        ),
        "folder" if cmp=="=" => format!("EXISTS(SELECT 1 FROM {schema}.files f WHERE f.book=b.id AND f.present AND coalesce(nullif(rtrim(f.path,replace(f.path,'/','')),''),'./')=?)"),
        "added" | "status" | "title" | "id" => clause(&format!("b.{k}")),
        "rating" | "progress" | "favorite" => clause(&format!("coalesce(b.meta->>'{k}',0)")),
        _ if FIELDS.contains(&k) => clause(&format!("b.meta->>'{k}'")),
        _ => bail!("未知筛选字段"),
    })
}
// The text index attaches the catalog as lib. Both searches must give the
// same meaning to a rule (including multi-format books and smart shelves).
pub(super) fn book_conditions(
    c: &Connection,
    q: &Value,
    args: &mut Vec<rusqlite::types::Value>,
    schema: &'static str,
) -> Result<Vec<String>> {
    let mut conditions = vec![];
    if !q["filter"].is_null() {
        conditions.push(rule(&q["filter"], args, 0, schema)?);
    }
    if let Some(s) = q["shelf"].as_str() {
        let filter: Option<String> = c
            .query_row(&format!("SELECT rule FROM {schema}.shelves WHERE name=?"), [s], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        let f = match filter {
            Some(t) => serde_json::from_str(&t)?,
            None => json!({"field":"shelves","value":s}),
        };
        conditions.push(rule(&f, args, 0, schema)?);
    }
    Ok(conditions)
}
pub fn page(c: &Connection, q: &Value) -> Result<Value> {
    let mut args = vec![];
    let mut conditions = vec!["1".to_string()];
    if let Some(n) = q["since"].as_i64() {
        conditions.push("b.rev>?".into());
        args.push(n.into());
    } else if q["missing"] == true {
        // Do not show empty source books left behind by a merge.
        conditions.push("EXISTS(SELECT 1 FROM files WHERE book=b.id)".into());
    } else {
        // Withdrawn files remain available for relinking and incremental sync only.
        conditions.push("EXISTS(SELECT 1 FROM files WHERE book=b.id AND present=1)".into());
    }
    if let Some(term) = q["q"].as_str() {
        for t in term.split_whitespace().take(8) {
            conditions.push("(instr(lower(b.meta),lower(?))>0 OR EXISTS(SELECT 1 FROM files WHERE book=b.id AND instr(lower(path),lower(?))>0))".into());
            args.extend([rusqlite::types::Value::Text(t.into()), t.to_string().into()]);
        }
    }
    conditions.extend(book_conditions(c, q, &mut args, "main")?);
    if q["missing"] == true {
        conditions.push("NOT EXISTS(SELECT 1 FROM files WHERE book=b.id AND present=1)".into());
    }
    let where_sql = conditions.join(" AND ");
    let sort = if q["since"].is_number() {
        "rev"
    } else {
        match q["sort"].as_str() {
            Some("title" | "name-asc") => "title COLLATE NOCASE,id",
            Some("name-desc") => "title COLLATE NOCASE DESC,id DESC",
            Some("date-asc") => "added,id",
            Some("random") => "random()",
            _ => "added DESC,id DESC",
        }
    };
    let page = q["page"].as_u64().unwrap_or(1).clamp(1, 10000000);
    let limit = q["limit"].as_u64().unwrap_or(50).clamp(1, 100);
    let total: i64 = if q["since"].is_number() {
        -1
    } else {
        c.query_row(
            &format!("SELECT count(*) FROM books b WHERE {where_sql}"),
            params_from_iter(&args),
            |r| r.get(0),
        )?
    };
    let mut stmt = c.prepare_cached(&format!(
        "SELECT id,meta,rev,added FROM books b WHERE {where_sql} ORDER BY {sort} LIMIT {limit} OFFSET {}",
        (page - 1) * limit
    ))?;
    let mut rs = stmt.query(params_from_iter(&args))?;
    let mut items = vec![];
    while let Some(r) = rs.next()? {
        let id: String = r.get(0)?;
        let meta: Value = r.get(1)?;
        let files=rows(c,"SELECT json_object('id',id,'path',path,'source',source,'format',format,'size',size,'modified',modified,'doc',doc,'sha',sha,'health',health,'cover',cover,'present',present,'pinned',pinned,'stamp',stamp,'linked',EXISTS(SELECT 1 FROM dav_links WHERE file=files.id),'last_read',coalesce((SELECT json_extract(reading.data,'$.current.timestamp') FROM reading WHERE reading.doc=files.doc),0)) FROM files WHERE book=? ORDER BY present DESC,format,id LIMIT 100",[&id])?;
        let has_notes:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM files f JOIN reading r ON f.doc=r.doc WHERE f.book=? AND (json_array_length(r.data,'$.annotations')>0 OR json_array_length(r.data,'$.bookmarks')>0))",[&id],|r|r.get(0))?;
        items.push(json!({"has_notes":has_notes,"id":id,"meta":meta,"files":files,"rev":r.get::<_,i64>(2)?,"added":r.get::<_,i64>(3)?}));
    }
    Ok(json!({"total":total,"page":page,"limit":limit,"items":items}))
}

/// Progress and target must belong to the same document. Rank across the
/// whole catalog without fetching a remote file or joining unrelated editions.
pub(super) fn continue_reading(c: &Connection) -> Result<Value> {
    let items = rows(
        c,
        "WITH recent AS (
            SELECT f.book, f.id, f.cover, f.format,
                   r.data->>'$.current.timestamp' AS last_read,
                   r.data->>'$.current.percentage' AS progress,
                   row_number() OVER (
                       PARTITION BY f.book ORDER BY r.data->>'$.current.timestamp' DESC, f.id
                   ) AS rank
            FROM books b JOIN files f ON f.book=b.id JOIN reading r ON r.doc=f.doc
            WHERE b.status='reading' AND f.present=1
              AND f.format IN ('EPUB','KEPUB','PDF','TXT','CBZ')
              AND f.health NOT IN ('encrypted','truncated','invalid_epub','invalid_pdf','unavailable')
              AND json_type(r.data,'$.current.timestamp')='integer' AND r.data->>'$.current.timestamp'>0
              AND json_type(r.data,'$.current.percentage') IN ('integer','real')
              AND r.data->>'$.current.percentage'>0 AND r.data->>'$.current.percentage'<0.99
        )
        SELECT json_object('id',b.id,'title',b.title,'authors',b.meta->'authors',
               'cover_url',b.meta->>'cover_url','cover',coalesce(CASE WHEN r.cover THEN r.id END,
                   (SELECT id FROM files WHERE book=b.id AND present=1 AND cover=1 ORDER BY id LIMIT 1)),
               'file',r.id,'format',r.format,'progress',r.progress,'last_read',r.last_read)
        FROM recent r JOIN books b ON r.book=b.id
        WHERE r.rank=1 ORDER BY r.last_read DESC,r.id LIMIT 8",
        [],
    )?;
    Ok(json!({"items":items}))
}

pub fn shelf(c: &Connection, v: &Value) -> Result<Value> {
    let name = string(v, "name")?.trim();
    ensure!(name.len() <= 256, "名称过长");
    let filter = if v["rule"].is_null() {
        None
    } else {
        rule(&v["rule"], &mut vec![], 0, "main")?;
        Some(v["rule"].to_string())
    };
    if v["delete"] == true {
        c.execute("DELETE FROM shelves WHERE name=?", [name])?;
    } else {
        c.execute("INSERT INTO shelves VALUES(?,?) ON CONFLICT(name) DO UPDATE SET rule=excluded.rule WHERE rule IS NOT excluded.rule", params![name, filter])?;
    }
    Ok(json!({"ok":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continue_reading_uses_the_latest_readable_document_per_book() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        for i in 0..15 {
            let status = if i == 12 { "finished" } else { "reading" };
            let book = i.to_string();
            let meta = json!({"status":status,"title":book,"authors":["甲"],"progress":0.7});
            db.execute("INSERT INTO books(id,meta) VALUES(?,?)", params![book, meta])?;
            let target = if i == 14 { "9" } else { &book };
            db.execute(
                "INSERT INTO files(id,book,path,source,stamp,size,modified,format,doc,present,cover)
                 VALUES(?1,?2,?1,'local','s',1,0,'EPUB',?1,?3,?4)",
                params![book, target, i != 11, i == 9],
            )?;
            let percentage = match i {
                10 => 0.,
                13 => 0.99,
                _ => 0.25,
            };
            db.execute(
                "INSERT INTO reading VALUES(?,?)",
                params![book, json!({"current":{"percentage":percentage,"timestamp":i}})],
            )?;
        }
        let recent = continue_reading(&db)?;
        let items = recent["items"].as_array().unwrap();
        assert_eq!(items.len(), 8);
        assert_eq!(items[0]["file"], "14");
        assert_eq!(items[0]["id"], "9");
        assert_eq!(items[0]["cover"], "9");
        assert_eq!(items[0]["progress"], 0.25);
        assert_eq!(items[0]["authors"], json!(["甲"]));
        assert_eq!(items[1]["id"], "8");
        assert_eq!(items[7]["id"], "2");
        db.execute("UPDATE files SET health='encrypted'", [])?;
        assert_eq!(continue_reading(&db)?["items"], json!([]));
        Ok(())
    }

    #[test]
    fn active_catalog_filters_by_author_and_body_language_and_preserves_sync() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path())?;
        db.run(|c| {
            c.execute_batch(
                r#"
                INSERT INTO books(id,meta) VALUES
                ('a','{"title":"合著","language":"zh-Hant","authors":["甲","乙"]}'),
                ('b','{"title":"中文目录","language":"en","authors":["乙丙"]}'),
                ('c','{"title":"待找回","language":"zh","authors":["乙"]}');
                INSERT INTO files(id,book,path,source,stamp,size,modified,format,present) VALUES
                ('1','a','a.epub','local','s',1,0,'EPUB',1),
                ('2','b','b.epub','local','t',1,0,'EPUB',1),
                ('3','c','c.epub','local','u',1,0,'EPUB',0);"#,
            )?;
            assert_eq!(page(c, &json!({}))?["total"], 2);
            for rule in [
                json!({"field":"authors","value":"乙"}),
                json!({"field":"language","op":"primary","value":"zh"}),
            ] {
                let response = page(c, &json!({"filter":rule}))?;
                assert_eq!(response["total"], 1);
                assert_eq!(response["items"][0]["id"], "a");
            }
            assert_eq!(page(c, &json!({"missing":true}))?["items"][0]["id"], "c");
            assert_eq!(page(c, &json!({"since":0}))?["items"][2]["files"][0]["present"], 0);
            Ok(())
        })
    }
}
