use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

// Normal size in logical pixels, independent of the compositor's mode.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Geometry {
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
    pub fullscreen: bool,
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            width: 1180,
            height: 800,
            maximized: false,
            fullscreen: false,
        }
    }
}

impl Geometry {
    pub fn read(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
            .filter(|g| (620..=16384).contains(&g.width) && (480..=16384).contains(&g.height))
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&tmp, serde_json::to_vec(self)?)?;
        fs::rename(tmp, path)
    }

    #[cfg(target_os = "linux")]
    fn update(&mut self, state: gtk::gdk::WindowState, size: Option<(i32, i32)>) {
        use gtk::gdk::WindowState as W;
        if state.intersects(W::ICONIFIED | W::WITHDRAWN) {
            return;
        }
        self.fullscreen = state.contains(W::FULLSCREEN);
        // Some compositors drop MAXIMIZED temporarily during fullscreen.
        if !self.fullscreen {
            self.maximized = state.contains(W::MAXIMIZED);
        }
        if !self.fullscreen && !self.maximized && !state.contains(W::TILED) {
            if let Some((w @ 620..=16384, h @ 480..=16384)) = size {
                (self.width, self.height) = (w, h);
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub fn track(self, window: &tauri::WebviewWindow, path: std::path::PathBuf) -> tauri::Result<()> {
        use gtk::{gdk, glib::Propagation, prelude::*};
        use std::sync::{Arc, Mutex};
        let native = window.gtk_window()?;
        let current = Arc::new(Mutex::new(self));
        let modes = current.clone();
        native.connect_window_state_event(move |_, event| {
            modes.lock().unwrap().update(event.new_window_state(), None);
            Propagation::Proceed
        });
        let sizes = current.clone();
        native.connect_size_allocate(move |win, rect| {
            if let Some(surface) = win.window().filter(|_| win.is_mapped()) {
                sizes
                    .lock()
                    .unwrap()
                    .update(surface.state(), Some((rect.width(), rect.height())));
            }
        });
        let before_fullscreen = current.clone();
        native.connect_key_press_event(move |win, key| {
            if key.keyval() != gdk::keys::constants::F11 {
                return Propagation::Proceed;
            }
            if win
                .window()
                .is_some_and(|w| w.state().contains(gdk::WindowState::FULLSCREEN))
            {
                let restore_maximized = before_fullscreen.lock().unwrap().maximized;
                win.unfullscreen();
                if restore_maximized {
                    win.maximize();
                }
            } else {
                win.fullscreen();
            }
            Propagation::Stop
        });
        // Persist only on close, not on every resize or webview navigation.
        window.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                if let Err(err) = current.lock().unwrap().save(&path) {
                    eprintln!("cannot save window state: {err}");
                }
            }
        });
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gtk::gdk::WindowState as W;

    #[test]
    fn normal_size_survives_window_modes_and_restart() {
        let mut g = Geometry::default();
        g.update(W::empty(), Some((925, 637)));
        g.update(W::MAXIMIZED, Some((1920, 1040)));
        g.update(W::FULLSCREEN, Some((1920, 1080)));
        g.update(W::ICONIFIED, Some((1, 1)));
        let file = std::env::temp_dir().join(format!("shelf-window-test-{}.json", std::process::id()));
        g.save(&file).unwrap();
        let mut restored = Geometry::read(&file);
        assert!(restored.fullscreen && restored.maximized);
        restored.update(W::empty(), None);
        assert_eq!((restored.width, restored.height), (925, 637));
        assert!(!restored.maximized && !restored.fullscreen);
        fs::write(&file, b"{").unwrap();
        assert_eq!(Geometry::read(&file), Geometry::default());
        fs::remove_file(file).unwrap();
    }
}
