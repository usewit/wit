//! Wit as a desktop app: the same server as `wit`, run in-process on a
//! private localhost port, shown in a native window (WebView2 on Windows).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use tauri::webview::NewWindowResponse;
use tauri::{App, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;
use url::Url;

#[cfg(target_os = "macos")]
mod bookmarks;
#[cfg(feature = "updater")]
mod updates;

fn main() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init());
    #[cfg(feature = "updater")]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    builder
        .setup(|app| {
            if let Err(e) = start(app) {
                let handle = app.handle().clone();
                app.dialog()
                    .message(format!("{e:#}"))
                    .title("Wit could not start")
                    .kind(MessageDialogKind::Error)
                    .show(move |_| handle.exit(1));
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Wit");
}

fn start(app: &mut App) -> anyhow::Result<()> {
    let router = wit::router(config(app)?)?;

    let listener = tauri::async_runtime::block_on(listen(app))?;
    let origin = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    tauri::async_runtime::spawn(async move {
        if let Err(e) = axum::serve(listener, router).await {
            eprintln!("server stopped: {e}");
        }
    });

    let nav_origin = origin.clone();
    let nav_handle = app.handle().clone();
    let new_handle = app.handle().clone();
    WebviewWindowBuilder::new(app, "main", WebviewUrl::External(origin))
        .title("Wit")
        .inner_size(1400.0, 900.0)
        .min_inner_size(800.0, 500.0)
        .maximized(true)
        // Links that leave the editor open in the default browser instead.
        .on_navigation(move |url| {
            let ours = url.origin() == nav_origin.origin();
            if !ours {
                let _ = nav_handle.opener().open_url(url.as_str(), None::<&str>);
            }
            ours
        })
        // `target=_blank` links (Proof PDF, Print PDF) open in the default
        // browser, which can show and save PDFs. The server outlives the request.
        .on_new_window(move |url, _| {
            let _ = new_handle.opener().open_url(url.as_str(), None::<&str>);
            NewWindowResponse::Deny
        })
        .build()?;
    #[cfg(feature = "updater")]
    updates::spawn(app.handle());
    Ok(())
}

/// The editor keeps its preferences (theme, font, text size…) in the web
/// view's storage, which belongs to the page's address, port included. So Wit
/// reuses the port it had last time, saved in `port.txt` in its settings
/// folder, and only takes a new one (and saves it) when that port is busy.
/// Port 0 lets the OS pick a free one, which never clashes with `wit` on 7700.
async fn listen(app: &App) -> anyhow::Result<tokio::net::TcpListener> {
    let file = app.path().app_config_dir()?.join("port.txt");
    let saved = std::fs::read_to_string(&file).ok().and_then(|s| s.trim().parse::<u16>().ok()).filter(|p| *p != 0);
    if let Some(port) = saved {
        if let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            return Ok(listener);
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, port.to_string());
    Ok(listener)
}

/// Bundled resources sit next to the app; the workspace file lives in the
/// user's config folder unless `WIT_WORKSPACE` points elsewhere.
fn config(app: &App) -> anyhow::Result<wit::Config> {
    let res = app.path().resource_dir()?;
    let workspace = match std::env::var_os("WIT_WORKSPACE").or_else(|| std::env::var_os("QUIRE_WORKSPACE")) {
        Some(p) => PathBuf::from(p),
        None => {
            let dir = app.path().app_config_dir()?;
            let workspace = dir.join("wit.json");
            // Bring the book list over from the app's old name (app.quire.desktop).
            let old = dir.with_file_name("app.quire.desktop").join("quire.json");
            if !workspace.exists() && old.is_file() {
                std::fs::create_dir_all(&dir)?;
                std::fs::copy(&old, &workspace)?;
            }
            workspace
        }
    };
    // Sandboxed Mac app: reopen the folders picked in earlier sessions.
    #[cfg(target_os = "macos")]
    let marks = {
        let marks = workspace.with_file_name("bookmarks.json");
        bookmarks::restore(&marks);
        marks
    };
    let handle = app.handle().clone();
    let pick_folder: wit::FolderPicker = Arc::new(move |start: Option<PathBuf>| {
        let mut dialog = handle.dialog().file().set_title("Choose a folder");
        if let Some(window) = handle.get_webview_window("main") {
            dialog = dialog.set_parent(&window);
        }
        if let Some(dir) = start.filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        let folder = dialog.blocking_pick_folder()?.into_path().ok()?;
        #[cfg(target_os = "macos")]
        bookmarks::remember(&marks, &folder);
        Some(folder)
    });
    let handle = app.handle().clone();
    let save_file: wit::FileSaver = Arc::new(move |name: String| {
        let mut dialog = handle.dialog().file().set_title("Save").set_file_name(&name);
        if let Some(window) = handle.get_webview_window("main") {
            dialog = dialog.set_parent(&window);
        }
        if let Some(ext) = std::path::Path::new(&name).extension().and_then(|e| e.to_str()) {
            let label = match ext {
                "pdf" => "PDF",
                "docx" => "Word document",
                "odt" => "OpenDocument text",
                _ => ext,
            };
            dialog = dialog.add_filter(label, &[ext]);
        }
        if let Some(dir) = handle.path().document_dir().ok().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        dialog.blocking_save_file()?.into_path().ok()
    });
    let handle = app.handle().clone();
    let open_file: wit::FileOpener = Arc::new(move |path: PathBuf| {
        let _ = handle.opener().open_path(path.to_string_lossy(), None::<&str>);
    });
    Ok(wit::Config {
        workspace,
        samples: Some(res.join("examples")),
        fonts: res.join("fonts"),
        web: res.join("web"),
        pick_folder: Some(pick_folder),
        save_file: Some(save_file),
        open_file: Some(open_file),
    })
}
