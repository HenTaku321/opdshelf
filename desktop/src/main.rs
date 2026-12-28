use tauri::{WebviewUrl, WebviewWindowBuilder};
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
            .on_navigation(move |url| url.host_str() == Some("127.0.0.1") && url.port() == Some(port))
            .title("OPDShelf")
            .inner_size(1180., 800.)
            .min_inner_size(620., 480.)
            .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("launch desktop");
}
