mod geometry;
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Once},
    time::Duration,
};
use tauri::{
    ipc::CapabilityBuilder, webview::PageLoadEvent, window::Color, Manager, Theme, Url, WebviewUrl,
    WebviewWindowBuilder,
};

// Each launch has its own loopback port (and thus its own localStorage).
// Only carry UI settings across origins. Never copy session or book data.
const KEYS: &[&str] = &[
    "opdshelf:appearance",
    "opdshelf:paper",
    "opdshelf:typography",
    "opdshelf:fontsize",
    "opdshelf:textsize",
    "opdshelf:toc-open",
    "opdshelf:toc-tab",
    "opdshelf:pdf-toc",
    "opdshelf:bars",
    "opdshelf:comic-rtl",
    "opdshelf:pdf-fit",
    "opdshelf:pdf-paged-fit",
    "opdshelf:pdf-layout",
    "opdshelf:hl-color",
    "reader.lang",
    "catalog.grid",
    "catalog.collapsed",
    "catalog.start",
    "catalog.order",
    "catalog.sort",
    "catalog.navigation.v2.author",
    "catalog.navigation.v2.expanded",
];
type Settings = BTreeMap<String, String>;
struct Preferences(PathBuf);

fn valid_setting(key: &str, value: &str) -> bool {
    KEYS.contains(&key) && value.len() <= 32768
}

fn restore_settings(bytes: &[u8]) -> Settings {
    // Retired keys (e.g. the previous launch's search) must not discard
    // unrelated preferences such as the reader theme.
    let mut values = serde_json::from_slice::<Settings>(bytes).unwrap_or_default();
    values.retain(|key, value| valid_setting(key, value));
    values
}

#[tauri::command]
fn save_preferences(file: tauri::State<'_, Preferences>, values: Settings) -> Result<(), String> {
    if !values.iter().all(|(key, value)| valid_setting(key, value)) {
        return Err("invalid display settings".into());
    }
    let bytes = serde_json::to_vec(&values).map_err(|e| e.to_string())?;
    let tmp = file.0.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, bytes)
        .and_then(|()| fs::rename(tmp, &file.0))
        .map_err(|e| e.to_string())
}

fn allow_navigation(url: &Url, port: u16) -> bool {
    // WebKitGTK also checks subframes. epub.js renders each chapter in a
    // sandboxed srcdoc iframe and waits for its load event before displaying it.
    url.as_str() == "about:srcdoc"
        || (url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.port() == Some(port))
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![save_preferences])
        .setup(|app| {
            let data = std::env::var_os("DESKTOP_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from(".local/desktop"));
            std::fs::create_dir_all(data.join("books"))?;
            let mut cfg = opdshelf::Config::from_env();
            cfg.host = "127.0.0.1".into();
            cfg.data_dir = data.join("data");
            cfg.books_dir = data.join("books");
            cfg.admin_username = None;
            cfg.admin_password = None;
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                tokio::runtime::Runtime::new().unwrap().block_on(async move {
                    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let port = socket.local_addr().unwrap().port();
                    let router = opdshelf::catalog::router(cfg).expect("desktop catalog");
                    tx.send(port).unwrap();
                    axum::serve(socket, router).await.unwrap();
                })
            });
            let port = rx.recv()?;
            let origin = format!("http://127.0.0.1:{port}");
            app.add_capability(
                CapabilityBuilder::new("shelf-chrome")
                    .window("shelf")
                    .local(false)
                    .remote(format!("{origin}/*"))
                    .permission("core:window:allow-close")
                    .permission("core:window:allow-minimize")
                    .permission("core:window:allow-is-maximized")
                    .permission("core:window:allow-toggle-maximize")
                    .permission("core:window:allow-start-dragging")
                    .permission("core:window:allow-start-resize-dragging")
                    .permission("allow-save-preferences"),
            )?;
            let file = data.join("preferences.json");
            let values = fs::read(&file)
                .map(|bytes| restore_settings(&bytes))
                .unwrap_or_default();
            app.manage(Preferences(file));
            let dark = match values.get("opdshelf:appearance").map(String::as_str) {
                Some("dark") => Some(true),
                Some("light") => Some(false),
                _ => None,
            };
            let prefs = serde_json::json!({"keys":KEYS,"values":values});
            let init = format!(
                "if (window === window.top && location.origin === '{origin}' &&
                  (location.pathname === '/admin' || location.pathname.startsWith('/read/')))
                    window.__SHELF_DESKTOP__ = {prefs};"
            );
            // WebKit paints an empty white surface before the catalog loads. Keep
            // the initial window hidden, but never re-show it on reader navigation.
            let startup = Arc::new(Once::new());
            let loaded = startup.clone();
            let light_bg = Color(0xff, 0xfe, 0xfa, 255);
            let dark_bg = Color(0x1a, 0x19, 0x17, 255);
            let window_file = data.join("window.json");
            let geometry = geometry::Geometry::read(&window_file);
            let window =
                WebviewWindowBuilder::new(app, "shelf", WebviewUrl::External(format!("{origin}/admin").parse()?))
                    .visible(false)
                    .background_color(if dark == Some(true) { dark_bg } else { light_bg })
                    .on_page_load(move |window, event| {
                        if matches!(event.event(), PageLoadEvent::Finished) && event.url().path() == "/admin" {
                            loaded.call_once(|| {
                                let _ = window.show();
                            });
                        }
                    })
                    .data_directory(data.join("share/local.opdshelf.library"))
                    .decorations(false)
                    // Let the WebView handle HTML drag events for sidebar ordering.
                    .disable_drag_drop_handler()
                    .initialization_script(init)
                    .on_navigation(move |url| allow_navigation(url, port))
                    .title("OPDShelf")
                    .inner_size(geometry.width.into(), geometry.height.into())
                    .maximized(geometry.maximized)
                    .fullscreen(geometry.fullscreen)
                    .min_inner_size(620., 480.)
                    .build()?;
            #[cfg(target_os = "linux")]
            geometry.track(&window, window_file)?;
            if dark.is_none() && matches!(window.theme(), Ok(Theme::Dark)) {
                window.set_background_color(Some(dark_bg))?;
            }
            // A failed navigation must not leave an invisible process running.
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                startup.call_once(|| {
                    let _ = window.show();
                });
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("launch desktop");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bounded_display_settings_can_be_saved() {
        let valid = valid_setting;
        assert!(valid("opdshelf:appearance", "dark"));
        assert!(valid("catalog.start", "reading"));
        assert!(valid("catalog.order", "reading,all,want"));
        assert!(!valid("catalog.navigation.v2", "search"));
        assert!(!valid("opdshelf:position:book", "data"));
        assert!(!valid("opdshelf:bars", &"x".repeat(32769)));
    }

    #[test]
    fn retired_navigation_keys_do_not_reset_reader_preferences() {
        let values = restore_settings(
            br#"{"opdshelf:appearance":"dark","catalog.navigation.v2":"old","catalog.navigation.v2.scroll":"17"}"#,
        );
        assert_eq!(values, Settings::from([("opdshelf:appearance".into(), "dark".into())]));
    }

    #[test]
    fn allow_reader_and_epub_frames_only_on_the_expected_origins() {
        let allowed = |url: &str| allow_navigation(&Url::parse(url).unwrap(), 12345);
        assert!(allowed("http://127.0.0.1:12345/read/book"));
        assert!(allowed("about:srcdoc"));
        assert!(!allowed("about:srcdoc-extra"));
        assert!(!allowed("about:blank"));
        assert!(!allowed("data:text/html,chapter"));
        assert!(!allowed("http://127.0.0.1:12346/admin"));
        assert!(!allowed("http://example.org:12345/"));
        assert!(!allowed("https://127.0.0.1:12345/"));
    }
}
