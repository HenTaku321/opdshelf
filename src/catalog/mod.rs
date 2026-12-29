//! Indexed single-user library. No background snapshots or whole-catalog responses.
mod assets;
mod cards;
mod db;
mod fulltext;
mod github;
mod jobs;
mod maintenance;
mod metadata;
mod mirror;
mod storage;
use crate::{
    opds, reader, sync,
    web::{self, AppState},
    Config,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::{
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post, put},
    Json, Router,
};
use db::string;
pub use db::Db;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
fn id() -> String {
    format!("{:032x}", rand::random::<u128>())
}
fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|x| !x.trim().is_empty())
}
fn number(k: &str, def: u64) -> u64 {
    env(k).and_then(|s| s.parse().ok()).unwrap_or(def)
}
fn check_url(url: &str) -> Result<()> {
    let u = reqwest::Url::parse(url)?;
    ensure!(
        (u.scheme() == "https"
            || (u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))))
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none(),
        "请使用 HTTPS 地址，账号密码请单独配置"
    );
    Ok(())
}
fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .read_timeout(Duration::from_secs(45))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("OPDShelf-CN/1.0")
        .build()?)
}
#[derive(Clone)]
struct Service {
    app: AppState,
    db: Db,
    dav: Option<storage::Dav>,
    scan: Arc<Mutex<()>>,
    cache: Arc<Mutex<()>>,
    cover: Arc<Mutex<()>>,
    cards: Arc<cards::Cards>,
    publish: Arc<Mutex<()>>,
    github: Arc<github::Importer>,
    upstream: Option<String>,
    token: Option<String>,
    client: reqwest::Client,
}
impl Service {
    fn mirror(&self) -> bool {
        self.upstream.is_some()
    }
    fn remote(&self, method: &str, path: &str) -> Result<reqwest::RequestBuilder> {
        let url = self.upstream.as_ref().context("未配置服务器")?;
        Ok(self
            .client
            .request(method.parse()?, format!("{}/api/v1/{path}", url.trim_end_matches('/')))
            .bearer_auth(self.token.as_ref().context("未配置同步令牌")?))
    }
    fn trusted(&self, h: &HeaderMap) -> bool {
        !self.mirror()
            && self.token.as_ref().is_some_and(|key| {
                h.get("authorization")
                    .is_some_and(|v| bool::from(v.as_bytes().ct_eq(format!("Bearer {key}").as_bytes())))
            })
    }
}
struct Error(anyhow::Error);
impl<E: Into<anyhow::Error>> From<E> for Error {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let msg = if self.0.is::<reqwest::Error>() {
            "网络请求失败".into()
        } else if self.0.is::<rusqlite::Error>() {
            tracing::warn!("database: {}", self.0);
            "找不到记录或数据冲突".into()
        } else {
            self.0.to_string()
        };
        (StatusCode::BAD_REQUEST, Json(json!({"error":msg}))).into_response()
    }
}
type Api<T = Json<Value>> = Result<T, Error>;
async fn guard(State(s): State<Service>, req: Request, next: Next) -> Response {
    if req.uri().path().starts_with("/api/v1/") {
        if s.trusted(req.headers()) {
            return next.run(req).await;
        }
        if !matches!(req.method().as_str(), "GET" | "HEAD")
            && !req
                .headers()
                .get("x-csrf-token")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| s.app.auth.check_csrf(v))
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    web::require_auth(State(s.app), req, next).await
}
pub fn router(config: Config) -> Result<Router> {
    if !config.books_dir.exists() && env("WEBDAV_URL").is_none() {
        std::fs::create_dir_all(&config.books_dir)?;
    }
    let db = Db::open(&config.data_dir)?;
    std::fs::create_dir_all(config.data_dir.join("assets"))?;
    let upstream = env("LIBRARY_SERVER");
    let token = env("DESKTOP_TOKEN");
    if let Some(url) = &upstream {
        check_url(url)?;
        ensure!(
            token.is_some() && config.host == "127.0.0.1",
            "桌面同步仅限本机监听且需要 DESKTOP_TOKEN"
        );
    }
    if let Some(key) = &token {
        ensure!(
            key.len() >= 32 && (config.auth_enabled() || upstream.is_some()),
            "桌面令牌至少 32 字节，服务器需要启用登录"
        );
    }
    let identity = upstream.as_deref().unwrap_or("local");
    db.run(|c| {
        if let Some(previous) = db::get(c, "origin")? {
            ensure!(previous == identity, "请给不同的服务器使用独立的桌面目录");
        }
        db::set(c, "origin", identity)
    })?;
    let mut app = web::make_state(config, true);
    app.index = Some(db.clone());
    app.library.bound_cache();
    let s = Service {
        cards: Arc::new(cards::Cards::new(&app.config.data_dir)),
        app: app.clone(),
        db,
        dav: storage::Dav::from_env()?,
        scan: Arc::default(),
        cache: Arc::default(),
        cover: Arc::default(),
        publish: Arc::default(),
        github: Arc::default(),
        upstream,
        token,
        client: http()?,
    };
    let worker = s.clone();
    tokio::spawn(async move {
        if worker.mirror() {
            mirror::run(worker).await;
            return;
        }
        let bg = worker.clone();
        tokio::spawn(async move {
            maintenance::run(bg).await;
        });
        scan(&worker).await;
        tokio::spawn(fulltext::run(worker.clone()));
        tokio::spawn(github::run(worker.clone()));
        tokio::spawn(github::watch(worker.clone()));
        loop {
            tokio::time::sleep(Duration::from_secs(worker.app.config.scan_interval_secs.max(10))).await;
            scan(&worker).await;
        }
    });
    mirror::listen(s.clone());
    let common = Router::new()
        .route("/static/{*path}", get(web::static_file))
        .route("/healthz", get(|| async { "ok" }))
        .route("/user/login", get(web::login_page).post(web::login))
        .route("/user/logout", post(web::logout))
        .route("/api/progress/events", get(sync::events))
        .route(
            "/api/progress/{document}",
            get(sync::get_progress).put(sync::put_progress),
        )
        .route(
            "/api/annotations/{document}",
            get(sync::get_annotations).put(sync::put_annotations),
        )
        .route(
            "/api/bookmarks/{document}",
            get(sync::get_bookmarks).put(sync::put_bookmarks),
        )
        .route("/kosync/users/create", post(sync::kosync_register))
        .route("/kosync/users/auth", get(sync::kosync_auth))
        .route("/kosync/syncs/progress", put(sync::kosync_put))
        .route("/kosync/syncs/progress/{document}", get(sync::kosync_get))
        .route("/kosync/healthcheck", get(sync::kosync_health))
        .route("/opds/opensearch.xml", get(opds::opensearch))
        .route("/pages/{*path}", get(reader::pages))
        .route("/page/{*path}", get(reader::page))
        .with_state(app);
    Ok(Router::new()
        .route("/admin", get(home))
        .route("/info/{*path}", get(|| async { Redirect::to("/admin") }))
        .route("/", get(assets::feed))
        .route("/opds/", get(assets::feed))
        .route("/opds/{*kind}", get(assets::feed))
        .route("/read/{*path}", get(assets::read))
        .route("/download/{*path}", get(assets::download))
        .route("/thumb/{*path}", get(assets::thumb))
        .route("/cover/{*path}", get(assets::thumb))
        .route("/api/v1/thumb/{fid}", get(assets::thumb))
        .route("/api/v1/assets/{fid}", get(assets::asset))
        .route("/api/v1/upload/{name}", put(jobs::publish))
        .route("/api/v1/catalog", get(catalog).post(filters))
        .route("/api/v1/filters", post(filters))
        .route("/api/v1/{action}", post(action).get(list))
        .with_state(s.clone())
        .merge(common)
        .layer(middleware::from_fn_with_state(s, guard)))
}
async fn scan(s: &Service) {
    let msg = match storage::scan(s).await {
        Ok(()) => format!("扫描完成 · {}", chrono::Local::now().format("%H:%M")),
        Err(e) => {
            tracing::warn!("scan: {e}");
            "目录不可用，已保留原有记录".into()
        }
    };
    let _ = s.db.run(|c| db::set(c, "scan", &msg));
}
async fn home(State(s): State<Service>) -> Response {
    let html = include_str!("../../views/catalog.html")
        .replace("@VERSION@", crate::templates::asset_version())
        .replace("@CSRF@", &s.app.auth.csrf_token())
        .replace("@MODE@", if s.mirror() { "desktop" } else { "server" })
        .replace("@LOGIN@", if s.app.auth.enabled() { "1" } else { "0" });
    (
        [
            ("cache-control", "no-store"),
            ("x-frame-options", "DENY"),
            ("referrer-policy", "no-referrer"),
            (
                "content-security-policy",
                "default-src 'self'; connect-src 'self' ipc:; img-src 'self' https: data:; base-uri 'none'; frame-ancestors 'none'",
            ),
        ],
        axum::response::Html(html),
    )
        .into_response()
}
async fn catalog(State(s): State<Service>, Query(q): Query<std::collections::HashMap<String, String>>) -> Api {
    let mut v = json!(q);
    for key in ["page", "limit", "since"] {
        if let Some(n) = q.get(key) {
            v[key] = json!(n.parse::<u64>()?);
        }
    }
    filters(State(s), Json(v)).await
}
async fn filters(State(s): State<Service>, Json(v): Json<Value>) -> Api {
    Ok(Json(s.db.task(move |c| db::page(c, &v)).await?))
}
async fn list(State(s): State<Service>, Path(name): Path<String>) -> Api {
    if name == "continue-reading" {
        return Ok(Json(s.db.task(|c| db::continue_reading(c)).await?));
    }
    if name == "jobs" && s.mirror() {
        return Ok(Json(
            s.remote("GET", "jobs")?
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?,
        ));
    }
    let busy = s.scan.try_lock().is_err();
    Ok(Json(s.db.task(move|c|Ok(match name.as_str(){
    "authors"=>json!(db::rows(c,"SELECT json_object('name',a.value,'count',count(DISTINCT b.id)) FROM books b,json_each(b.meta,'$.authors') a WHERE a.type='text' AND trim(a.value)<>'' AND EXISTS(SELECT 1 FROM files f WHERE f.book=b.id AND f.present) GROUP BY a.value COLLATE NOCASE ORDER BY count(DISTINCT b.id) DESC,a.value COLLATE NOCASE",[])?),
    "tags"=>json!(db::rows(c,"SELECT json_object('name',value,'count',count(*)) FROM books b,json_each(b.meta,'$.tags') WHERE EXISTS(SELECT 1 FROM files WHERE book=b.id AND present=1) GROUP BY value ORDER BY count(*) DESC LIMIT 250",[])?),
    "shelves"=>json!(db::rows(c,"SELECT json_object('name',name,'rule',json(rule)) FROM shelves ORDER BY name LIMIT 500",[])?),
    "jobs"=>json!(db::rows(c,"SELECT json_object('id',j.id,'state',state,'kind',kind,'path',path,'attempts',attempts,'result',result) FROM jobs j JOIN files f ON f.id=j.file ORDER BY j.rowid DESC LIMIT 100",[])?),
    "maintenance"=>maintenance::report(c)?,
    "stats"=>json!({"busy":busy,"message":db::get(c,"scan")?,"pending":c.query_row("SELECT count(*) FROM outbox",[],|r|r.get::<_,i64>(0))?,"states":db::rows(c,"SELECT json_array(status,count(*)) FROM books b WHERE EXISTS(SELECT 1 FROM files WHERE book=b.id AND present=1) GROUP BY status",[])?,"conflicts":db::rows(c,"SELECT json_object('book',book,'field',field,'mine',json(mine),'theirs',json(theirs)) FROM conflicts LIMIT 50",[])?}),
    _=>bail!("未知接口")
})).await?))
}
async fn action(State(s): State<Service>, Path(name): Path<String>, h: HeaderMap, Json(v): Json<Value>) -> Api {
    let mirror = s.mirror();
    Ok(Json(match name.as_str() {
        "fulltext" if mirror => s.remote("POST", "fulltext")?.json(&v).send().await?.error_for_status()?.json().await?,
        "fulltext" => {
            // Limit simultaneous SQLite readers in memory-constrained containers.
            static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
            let permit = READERS.acquire().await?;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                fulltext::search(&s.app.config.data_dir, &v)
            }).await??
        },
        "edit" => s.db.task(move |c| db::edit(c, &v, mirror)).await?,
        "shelves" => {
            s.db.task(move |c| {
                let tx = c.transaction()?;
                let result = db::shelf(&tx, &v)?;
                if mirror {
                    tx.execute(
                        "INSERT OR REPLACE INTO shelf_queue VALUES(?,?)",
                        params![string(&v, "name")?, v],
                    )?;
                }
                tx.commit()?;
                Ok(result)
            })
            .await?
        }
        "scan" if !mirror => {
            tokio::spawn(async move {
                scan(&s).await;
            });
            json!({"ok":true})
        }
        "metadata" => metadata::lookup(&s, &v).await?,
        "github" => github::action(&s, &v).await?,
        "jobs" => jobs::action(&s, &v, s.trusted(&h)).await?,
        "relink" if !mirror => {
            let _guard = s.scan.try_lock().map_err(|_| anyhow!("请等扫描结束后再合并"))?;
            s.db.task(move |c| maintenance::relink(c, &v)).await?
        }
        "maintenance" if !mirror => s.db.task(move |c| maintenance::change(c, &v)).await?,
        "sync" if mirror || s.trusted(&h) => mirror::action(&s, &v).await?,
        _ => return Err(anyhow!("未知操作或缺少权限").into()),
    }))
}
