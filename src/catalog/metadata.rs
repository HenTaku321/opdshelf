use super::*;
fn first(v: &Value) -> Value {
    if v.is_array() {
        v[0].clone()
    } else {
        v.clone()
    }
}
fn norm(s: &str) -> String {
    s.chars()
        .filter(|x| x.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn candidate(source: &str, v: &Value, term: &str, target: &Value) -> Option<Value> {
    let mut m = match source {
        "NeoDB" => {
            json!({"title":v["title"],"authors":v["author"],"language":first(&v["language"]),"publisher":first(&v["publisher"]),"identifier":v["isbn"],"cover_url":v["cover_image_url"],"description":v["description"]})
        }
        "Open Library" => {
            json!({"title":v["title"],"authors":v["author_name"],"publisher":first(&v["publisher"]),"identifier":first(&v["isbn"]),"cover_url":v["cover_i"].as_i64().map(|n|format!("https://covers.openlibrary.org/b/id/{n}-M.jpg"))})
        }
        _ => {
            let g = &v["volumeInfo"];
            json!({"title":g["title"],"authors":g["authors"],"language":g["language"],"publisher":g["publisher"],"identifier":g["industryIdentifiers"][0]["identifier"],"description":g["description"],"cover_url":g["imageLinks"]["thumbnail"].as_str().map(|s|s.replacen("http://","https://",1))})
        }
    };
    m.as_object_mut()?.retain(|k, v| {
        if k == "authors" {
            v.as_array()
                .is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_string))
        } else {
            v.as_str()
                .is_some_and(|s| !s.is_empty() && s.len() < 16384 && (k != "cover_url" || s.starts_with("https://")))
        }
    });
    let title = norm(m["title"].as_str()?);
    let isbn = norm(m["identifier"].as_str().unwrap_or(""));
    let mut score = if norm(term) == title || target["title"].as_str().is_some_and(|t| norm(t) == title) {
        60
    } else {
        15
    };
    let exact = matches!(isbn.len(), 10 | 13)
        && (norm(term) == isbn || target["identifier"].as_str().is_some_and(|t| norm(t).ends_with(&isbn)));
    let author = target["authors"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|a| m["authors"].as_array().is_some_and(|b| b.contains(a)));
    if author {
        score += 30;
    }
    if source == "NeoDB" || m["language"] == "zh" {
        score += 5;
    }
    if exact {
        score = 100;
    }
    Some(json!({"source":source,"score":score,"match":if exact{"ISBN"}else if author{"作者"}else{"关键词"},"meta":m}))
}
async fn search(s: &Service, source: &str, q: &str) -> Result<Value> {
    let r = match source {
        "NeoDB" => s
            .client
            .get("https://neodb.social/api/catalog/search")
            .query(&[("query", q), ("category", "book")]),
        "Open Library" => s
            .client
            .get(format!("{}/search.json", s.app.config.openlibrary_url))
            .query(&[
                (if q.chars().count() < 3 { "title" } else { "q" }, q),
                ("lang", "zh"),
                ("limit", "8"),
                ("fields", "title,author_name,publisher,isbn,cover_i"),
            ]),
        _ => s
            .client
            .get(format!("{}/books/v1/volumes", s.app.config.google_books_url))
            .query(&[("q", q), ("key", &env("GOOGLE_BOOKS_KEY").unwrap_or_default())]),
    };
    let res = r.timeout(Duration::from_secs(9)).send().await?.error_for_status()?;
    Ok(serde_json::from_slice(&storage::bounded(res, 2 * 1024 * 1024).await?)?)
}
pub(super) async fn lookup(s: &Service, v: &Value) -> Result<Value> {
    let q = string(v, "q")?.trim();
    let mut items = vec![];
    let mut failed = vec![];
    let (neo, open, google) = tokio::join!(search(s, "NeoDB", q), search(s, "Open Library", q), async {
        if env("GOOGLE_BOOKS_KEY").is_some() {
            search(s, "Google Books", q).await
        } else {
            Ok(json!({"items":[]}))
        }
    });
    for (name, data, key) in [
        ("NeoDB", neo, "data"),
        ("Open Library", open, "docs"),
        ("Google Books", google, "items"),
    ] {
        if let Some(a) = data.as_ref().ok().and_then(|r| r[key].as_array()) {
            items.extend(
                a.iter()
                    .take(12)
                    .filter_map(|item| candidate(name, item, q, &v["target"])),
            );
        } else {
            failed.push(name);
        }
    }
    items.sort_by_key(|v| std::cmp::Reverse(v["score"].as_i64()));
    Ok(json!({"items":items,"failed":failed}))
}
