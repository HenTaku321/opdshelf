use tauri::{Url, WebviewUrl, WebviewWindowBuilder};

fn allow_navigation(url: &Url, port: u16) -> bool {
    // WebKitGTK also checks subframes. epub.js renders each chapter in a
    // sandboxed srcdoc iframe and waits for its load event before displaying it.
    url.as_str() == "about:srcdoc"
        || (url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.port() == Some(port))
}

fn main() {
    tauri::Builder::default()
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
            WebviewWindowBuilder::new(
                app,
                "shelf",
                WebviewUrl::External(format!("http://127.0.0.1:{port}/admin").parse()?),
            )
            .on_navigation(move |url| allow_navigation(url, port))
            .title("OPDShelf")
            .inner_size(1180., 800.)
            .min_inner_size(620., 480.)
            .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("launch desktop");
}

#[cfg(test)]
mod tests {
    use super::*;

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
