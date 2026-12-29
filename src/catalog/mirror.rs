//! Server revisions and offline patches are distinct. Never replace a pending local edit with an incoming page.
use super::*;
pub(super) async fn post(s: &Service, path: &str, body: &Value) -> Result<Value> {
    let r = s.remote("POST", path)?.json(body).send().await?.error_for_status()?;
    Ok(r.json().await?)
}
fn reading(s: &Service, d: &str) -> Value {
    json!({"current":s.app.progress.current(d),"annotations":s.app.annotations.list(d),"bookmarks":s.app.bookmarks.list(d)})
}
fn record(s: &Service, d: &str) -> Result<()> {
    s.db.run(|c| record_reading(c, d, &reading(s, d), s.mirror()))
}

fn record_reading(c: &mut Connection, d: &str, data: &Value, mirror: bool) -> Result<()> {
    let tx = c.transaction()?;
    let previous: Option<Value> = tx
        .query_row("SELECT data FROM reading WHERE doc=?", [d], |r| r.get(0))
        .optional()?;
    if previous.as_ref() == Some(data) {
        return Ok(());
    }
    tx.execute("INSERT OR REPLACE INTO reading VALUES(?,?)", params![d, data])?;
    if mirror {
        db::set(&tx, &format!("dirty:{d}"), &id())?;
    }
    // Syncing annotations or bookmarks must not undo a manual unread mark.
    let current = &data["current"];
    let moved = previous.as_ref().is_none_or(|old| old["current"] != *current);
    if let Some(p) = current["percentage"].as_f64().filter(|_| moved) {
        tx.execute(
            "UPDATE books SET meta=CASE
               WHEN status='unread' AND meta->>'unread_at' >= ?3 THEN meta
               ELSE json_set(json_remove(meta,'$.unread_at'),'$.progress',?1,'$.status',
                 CASE WHEN status IN ('unread','want','reading') THEN
                     CASE WHEN ?1>=0.99 THEN 'finished' ELSE 'reading' END ELSE status END)
             END WHERE id IN (SELECT book FROM files WHERE doc=?2)",
            params![p, d, current["timestamp"].as_i64().unwrap_or(0)],
        )?;
    } else {
        tx.execute(
            "UPDATE books SET meta=meta WHERE id IN (SELECT book FROM files WHERE doc=?)",
            [d],
        )?;
    }
    tx.commit()?;
    Ok(())
}
fn merge(s: &Service, d: &str, data: &Value) -> Result<()> {
    if data["current"].is_object()
        && data["current"]["timestamp"].as_i64().unwrap_or(0) > s.app.progress.current(d).map_or(0, |p| p.timestamp)
    {
        s.app
            .progress
            .apply(d, serde_json::from_value(data["current"].clone())?, now())?;
    }
    for (key, store) in [("annotations", &s.app.annotations), ("bookmarks", &s.app.bookmarks)] {
        let Some(a) = data[key].as_array() else { continue };
        if a.is_empty() {
            continue;
        }
        let mut batch = crate::annotations::Batch::default();
        let current = store.list(d);
        for item in a {
            let mut note: crate::annotations::Annotation = serde_json::from_value(item.clone())?;
            if let Some(other) = current.iter().find(|n| {
                n.id == note.id && n.note != note.note && n.device_id != note.device_id && !n.deleted && !note.deleted
            }) {
                let mut copy = if other.updated > note.updated {
                    note.clone()
                } else {
                    other.clone()
                };
                copy.id = format!("conflict_{}_{}", copy.updated, copy.id);
                batch.annotations.push(copy);
                if note.updated <= other.updated {
                    continue;
                }
                note.created = note.created.min(other.created);
            }
            batch.annotations.push(note);
        }
        store.merge(d, batch, now())?;
    }
    record(s, d)
}
pub(super) fn listen(s: Service) {
    let mut p = s.app.progress.subscribe();
    let mut a = s.app.annotations.subscribe();
    let mut b = s.app.bookmarks.subscribe();
    tokio::spawn(async move {
        loop {
            let d = tokio::select! {Ok(x)=p.recv()=>x.document,Ok(x)=a.recv()=>x.document,Ok(x)=b.recv()=>x.document,else=>break};
            if let Err(e) = record(&s, &d) {
                tracing::error!("reading: {e}");
            }
        }
    });
}
pub(super) async fn action(s: &Service, v: &Value) -> Result<Value> {
    if s.mirror() && v["resolve"].is_string() {
        return s.db.run(|c| {
            let book = string(v, "resolve")?;
            let field = string(v, "field")?;
            let (mine, theirs): (Value, Value) = c.query_row(
                "SELECT mine,theirs FROM conflicts WHERE book=? AND field=?",
                params![book, field],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut patch = json!({});
            patch[field] = if v["mine"] == true { mine } else { theirs };
            db::edit(c, &json!({"ids":[book],"patch":patch}), true)?;
            c.execute("DELETE FROM conflicts WHERE book=? AND field=?", params![book, field])?;
            Ok(json!(true))
        });
    }
    if s.mirror() {
        let fid = string(v, "file")?;
        let f = s.db.run(|c| storage::file(c, fid))?;
        if v["pin"] == false {
            s.db.run(|c| {
                c.execute("UPDATE files SET pinned=0 WHERE id=?", [fid])?;
                Ok(())
            })?;
        } else {
            storage::materialize(s, &f, true).await?;
        }
        return Ok(json!(true));
    }
    let d = string(v, "doc")?;
    ensure!(crate::progress::valid_document(d), "无效文档");
    if v["data"].is_object() {
        merge(s, d, &v["data"])?;
    }
    Ok(reading(s, d))
}
fn apply_page(s: &Service, data: &Value, advance: bool) -> Result<usize> {
    let items = data["items"].as_array().context("没有书目")?;
    s.db.run(|c|{let tx=c.transaction()?;for b in items{let bid=string(b,"id")?;let mut meta=b["meta"].clone();
 for patch in db::rows(&tx,"SELECT patch FROM outbox WHERE book=? ORDER BY id",[bid])?{for (k,v) in patch.as_object().context("patch")?{meta[k]=v.clone();}}
 tx.execute("INSERT INTO books(id,meta,added) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET meta=excluded.meta",params![bid,meta,b["added"].as_i64()])?;
 tx.execute("UPDATE files SET present=0 WHERE book=?",[bid])?;
 for f in b["files"].as_array().context("没有文件")?{
 let fid=string(f,"id")?;let source=if f["source"]=="dav"{"dav"}else{"server"};
 let path=string(f,"path")?;ensure!(crate::paths::sanitize(path).as_deref()==Some(path),"无效路径");
 let cached=storage::cached(s,f)?;let keep:bool=tx.query_row("SELECT coalesce((SELECT pinned FROM files WHERE id=?),0)",[fid],|r|r.get(0))?;
 if f["present"]==1{tx.execute("UPDATE files SET present=0 WHERE path=? AND source=?",params![path,source])?;}
 tx.execute("INSERT INTO files(id,book,path,source,stamp,size,modified,format,doc,sha,health,cover,present,pinned) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET path=excluded.path,book=excluded.book,source=excluded.source,stamp=excluded.stamp,size=excluded.size,doc=excluded.doc,sha=excluded.sha,health=excluded.health,cover=excluded.cover,present=excluded.present",params![fid,bid,path,source,string(f,"stamp")?,f["size"].as_i64(),f["modified"].as_i64(),string(f,"format")?,f["doc"].as_str(),f["sha"].as_str(),string(f,"health")?,f["cover"].as_i64(),f["present"].as_i64(),keep])?;
 if let Some(d)=f["doc"].as_str(){if cached.is_file() || b["meta"]["progress"].is_number() || b["has_notes"]==true{db::set(&tx,&format!("pull:{d}"),"1")?;}}
 }
 if advance{db::set(&tx,"cursor",&b["rev"].to_string())?;}}
 tx.commit()?;Ok(items.len())})
}
async fn sync_shelves(s: &Service) -> Result<()> {
    let pending =
        s.db.run(|c| db::rows(c, "SELECT data FROM shelf_queue LIMIT 100", []))?;
    for patch in pending {
        post(s, "shelves", &patch).await?;
        s.db.run(|c| {
            c.execute(
                "DELETE FROM shelf_queue WHERE name=? AND data=?",
                params![string(&patch, "name")?, patch],
            )?;
            Ok(())
        })?;
    }
    let shelves: Vec<Value> = s
        .remote("GET", "shelves")?
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    s.db.run(|c| {
        let tx = c.transaction()?;
        for shelf in shelves {
            let name = string(&shelf, "name")?;
            if !tx.query_row("SELECT EXISTS(SELECT 1 FROM shelf_queue WHERE name=?)", [name], |r| {
                r.get::<_, bool>(0)
            })? {
                db::shelf(&tx, &shelf)?;
            }
        }
        tx.commit()?;
        Ok(())
    })
}
async fn cycle(s: &Service) -> Result<()> {
    sync_shelves(s).await?;
    loop {
        let pending=s.db.run(|c|Ok(db::rows(c,"SELECT json_object('id',id,'book',book,'base',json(base),'patch',json(patch)) FROM outbox WHERE book NOT IN (SELECT book FROM files WHERE source='local') ORDER BY id LIMIT 1",[])?.pop()))?;
        let Some(p) = pending else { break };
        let book = string(&p, "book")?;
        // The timestamp travels with the queued status, not as an editable field.
        let mut patch = p["patch"].clone();
        let marked = patch.as_object_mut().context("patch")?.remove("unread_at");
        let edit = json!({"ids":[book],"base":p["base"],"patch":patch,"unread_at":marked});
        let reply = post(s, "edit", &edit).await?;
        s.db.run(|c| {
            let tx = c.transaction()?;
            for field in reply["conflicts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                tx.execute(
                    "INSERT OR REPLACE INTO conflicts VALUES(?,?,?,?)",
                    params![book, field, p["patch"][field], reply["current"][field]],
                )?;
            }
            tx.execute("DELETE FROM outbox WHERE id=?", [p["id"].as_i64()])?;
            tx.commit()?;
            Ok(())
        })?;
    }
    loop {
        let cursor = s.db.run(|c| Ok(db::get(c, "cursor")?.unwrap_or_else(|| "0".into())))?;
        let data: Value = s
            .remote("GET", &format!("catalog?since={cursor}&limit=100"))?
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if apply_page(s, &data, true)? < 100 {
            break;
        }
    }
    let pending=s.db.run(|c|db::rows(c,"SELECT json_array(key,value) FROM settings WHERE key LIKE 'dirty:%' OR key LIKE 'pull:%' ORDER BY key LIMIT 50",[]))?;
    for p in pending {
        let k = p[0].as_str().unwrap();
        let d = k.split_once(':').unwrap().1;
        let r = post(s, "sync", &json!({"doc":d,"data":reading(s,d)})).await?;
        merge(s, d, &r)?;
        s.db.run(|c| {
            c.execute(
                "DELETE FROM settings WHERE key=? AND value=?",
                params![k, p[1].as_str()],
            )?;
            Ok(())
        })?;
    }
    let imports = s.db.run(|c| {
        db::rows(
            c,
            "SELECT json_quote(substr(key,8)) FROM settings WHERE key LIKE 'import:%' LIMIT 10",
            [],
        )
    })?;
    for i in imports {
        let fid = i.as_str().unwrap();
        let f = s.db.run(|c| storage::file(c, fid))?;
        let path = storage::local(&s.app.config.books_dir, string(&f, "path")?)?;
        let res = jobs::send(s, &path, string(&f, "path")?, None).await?;
        let remote = string(&res, "file")?;
        let resp = post(s, "catalog", &json!({"filter":{"field":"path","value":f["path"]}})).await?;
        let target = resp["items"]
            .as_array()
            .context("items")?
            .iter()
            .find(|b| {
                b["files"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|f| f["id"] == remote))
            })
            .context("导入尚未完成")?;
        apply_page(s, &json!({"items":[target]}), false)?;
        let mut tmp = f.clone();
        tmp["id"] = json!(remote);
        let cache = storage::cached(s, &tmp)?;
        if !cache.exists() {
            std::fs::copy(&path, cache)?;
        }
        s.db.run(|c| {
            let tx = c.transaction()?;
            let old = string(&f, "book")?;
            tx.execute(
                "UPDATE outbox SET book=? WHERE book=?",
                params![string(target, "id")?, old],
            )?;
            tx.execute("DELETE FROM files WHERE id=?", [fid])?;
            tx.execute("DELETE FROM books WHERE id=?", [old])?;
            tx.execute("DELETE FROM settings WHERE key=?", [format!("import:{fid}")])?;
            tx.execute("UPDATE files SET pinned=1 WHERE id=?", [remote])?;
            tx.commit()?;
            Ok(())
        })?;
    }
    Ok(())
}
pub(super) async fn run(s: Service) {
    tokio::spawn(jobs::worker(s.clone()));
    loop {
        let msg = match cycle(&s).await {
            Ok(()) => format!("已同步 · {}", chrono::Local::now().format("%H:%M")),
            Err(e) => {
                tracing::warn!("sync: {e}");
                "离线 · 修改保存在本机".into()
            }
        };
        let _ = s.db.run(|c| db::set(c, "scan", &msg));
        tokio::time::sleep(Duration::from_secs(number("SYNC_INTERVAL", 15).max(2))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_survives_note_sync_and_old_positions_but_not_new_reading() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            r#"INSERT INTO books(id,meta) VALUES('b','{"title":"测试","status":"reading"}');
               INSERT INTO files(id,book,path,source,stamp,size,modified,format,doc)
               VALUES('f','b','a.pdf','server','s',1,0,'PDF','d');"#,
        )?;
        let mut data = json!({"current":{"timestamp":1,"percentage":0.42,"progress":"42"},
                              "annotations":[{"id":"note"}],"bookmarks":[{"id":"bookmark"}]});
        record_reading(&mut c, "d", &data, false)?;
        let patch = json!({"ids":["b"],"patch":{"status":"unread"}});
        let reply = db::edit(&mut c, &patch, true)?;
        assert_eq!(db::continue_reading(&c)?["items"], json!([]));
        let queued = db::rows(&c, "SELECT patch FROM outbox", [])?.pop().unwrap();
        assert_eq!(queued["status"], "unread");
        assert!(queued["unread_at"].as_i64().unwrap() > 0);
        assert_eq!(db::rows(&c, "SELECT data FROM reading", [])?[0], data);
        db::edit(&mut c, &json!({"undo":reply["undo"]}), true)?;
        assert_eq!(db::continue_reading(&c)?["items"][0]["progress"], 0.42);

        // An offline edit arrives after the user has already resumed reading.
        let mut offline = patch.clone();
        offline["unread_at"] = json!(20);
        db::edit(&mut c, &offline, false)?;
        data["bookmarks"] = json!([]);
        record_reading(&mut c, "d", &data, false)?;
        assert_eq!(db::page(&c, &json!({}))?["items"][0]["meta"]["status"], "unread");
        // A new mirror gets the catalog before the saved position.
        c.execute("DELETE FROM reading", [])?;
        record_reading(&mut c, "d", &data, true)?;
        assert_eq!(db::continue_reading(&c)?["items"], json!([]));
        data["current"] = json!({"timestamp":21,"percentage":0.43,"progress":"43"});
        record_reading(&mut c, "d", &data, true)?;
        assert_eq!(db::continue_reading(&c)?["items"][0]["progress"], 0.43);
        Ok(())
    }
}
