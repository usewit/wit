//! Update check for the standalone builds (built with `--features updater`).
//!
//! A few seconds after start, at most once a day, Wit reads `latest.json`
//! from the newest GitHub release. If there is a newer version it asks first;
//! nothing is downloaded until the writer says yes.
//!
//! Which builds install the update themselves:
//! - macOS .dmg (Wit.app), Windows NSIS installer, Linux AppImage, .deb, .rpm.
//! Which only say "there is a new version" with a link to the download page:
//! - the Windows portable zip and Scoop (no installer to run over them).
//! Which never check: the store builds (Mac App Store, Microsoft Store), which
//! their stores update, and builds that don't know how they were packaged.
//!
//! "Stop checking" in the dialog turns it off for good: it writes
//! `"off": true` to `updates.json` in Wit's settings folder; deleting that
//! file turns it back on.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;

const DOWNLOAD_PAGE: &str = "https://www.usewit.app/download";
/// How long after start to check, so it never competes with opening a book.
const DELAY: Duration = Duration::from_secs(8);
/// Answers quicker than this are ignored (see `run`).
const MIN_ANSWER: Duration = Duration::from_millis(1000);
/// At most one check per this long.
const INTERVAL: u64 = 20 * 60 * 60;

const INSTALL: &str = "Install and restart";
const DOWNLOAD: &str = "Open the download page";
const LATER: &str = "Later";
const STOP: &str = "Stop checking";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// The updater can replace this copy of Wit.
    Install,
    /// Only point to the download page (portable zip); `scoop` when Scoop installed it.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Notify { scoop: bool },
}

pub fn spawn(app: &AppHandle) {
    let Some(kind) = kind() else { return };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(DELAY).await;
        if let Err(e) = run(&app, kind).await {
            // Offline, GitHub down, a release without latest.json: try again next time.
            eprintln!("update check: {e:#}");
        }
    });
}

async fn run(app: &AppHandle, kind: Kind) -> anyhow::Result<()> {
    let state_file = app.path().app_config_dir()?.join("updates.json");
    let mut state = State::load(&state_file);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    // WIT_UPDATE_ENDPOINT (for testing) also skips the once-a-day limit.
    let endpoint = std::env::var("WIT_UPDATE_ENDPOINT").ok();
    if state.off || (endpoint.is_none() && now.saturating_sub(state.checked) < INTERVAL) {
        return Ok(());
    }
    let mut builder = app.updater_builder();
    if let Some(url) = endpoint {
        builder = builder.endpoints(vec![url.parse()?])?;
    }
    let update = builder.build()?.check().await?;
    state.checked = now;
    state.save(&state_file);
    let Some(update) = update else { return Ok(()) };

    let (text, buttons) = match kind {
        Kind::Install => (
            format!(
                "Wit {} is ready. You have {}.\n\nInstall it now? Wit closes, updates and opens again. Your books are saved.",
                update.version, update.current_version
            ),
            MessageDialogButtons::YesNoCancelCustom(INSTALL.into(), STOP.into(), LATER.into()),
        ),
        Kind::Notify { scoop } => (
            format!(
                "Wit {} is ready. You have {}.\n\n{}",
                update.version,
                update.current_version,
                if scoop {
                    "To update, run \"scoop update wit\", or download it from the Wit website."
                } else {
                    "Download it from the Wit website."
                }
            ),
            MessageDialogButtons::YesNoCancelCustom(DOWNLOAD.into(), STOP.into(), LATER.into()),
        ),
    };
    // The dialog blocks, so ask from a blocking thread, not the async runtime.
    let ask = app.clone();
    let (answer, took) = tauri::async_runtime::spawn_blocking(move || {
        let mut dialog = ask.dialog().message(text).title("A new version of Wit").kind(MessageDialogKind::Info).buttons(buttons);
        if let Some(window) = ask.get_webview_window("main") {
            dialog = dialog.parent(&window);
        }
        let shown = Instant::now();
        (dialog.blocking_show_with_result(), shown.elapsed())
    })
    .await?;
    // Nobody reads the question and answers in under a second. An answer that
    // fast came from somewhere else (seen once on Linux, never reproduced), so
    // it counts as "Later": installing must only ever follow a real yes.
    if took < MIN_ANSWER {
        eprintln!("update check: ignored an answer after {took:?} ({answer:?})");
        return Ok(());
    }
    // Closing the dialog counts as "Later" (it is the cancel button).
    let MessageDialogResult::Custom(label) = answer else { return Ok(()) };
    match label.as_str() {
        STOP => {
            state.off = true;
            state.save(&state_file);
        }
        DOWNLOAD => {
            app.opener().open_url(DOWNLOAD_PAGE, None::<&str>)?;
        }
        INSTALL => {
            // Wit saves as you type, so there is nothing to save first.
            if let Err(e) = update.download_and_install(|_, _| {}, || {}).await {
                let text = format!(
                    "Wit {} could not be installed:\n{e}\n\nYou can download it from the Wit website instead.",
                    update.version
                );
                let ask = app.clone();
                let open = tauri::async_runtime::spawn_blocking(move || {
                    ask.dialog()
                        .message(text)
                        .title("Update failed")
                        .kind(MessageDialogKind::Warning)
                        .buttons(MessageDialogButtons::OkCancelCustom(DOWNLOAD.into(), "Close".into()))
                        .blocking_show_with_result()
                })
                .await?;
                if open == MessageDialogResult::Custom(DOWNLOAD.into()) {
                    app.opener().open_url(DOWNLOAD_PAGE, None::<&str>)?;
                }
                return Ok(());
            }
            // Windows never gets here: the installer closes Wit and opens it again.
            app.restart();
        }
        _ => {}
    }
    Ok(())
}

/// How this copy of Wit was installed, or None when it must not check.
fn kind() -> Option<Kind> {
    #[cfg(target_os = "macos")]
    {
        // A sandboxed Wit came from the Mac App Store. That build has no
        // updater compiled in at all; this is a second guard.
        if std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_some() {
            return None;
        }
        Some(Kind::Install)
    }
    #[cfg(target_os = "windows")]
    {
        use tauri::utils::platform::bundle_type;
        use tauri::utils::config::BundleType;
        // The Microsoft Store copy is the same exe as the portable zip, run
        // from an MSIX package. The Store updates it.
        if windows_packaged() {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        // Only the NSIS installer leaves uninstall.exe beside Wit.exe; the
        // portable zip carries a copy of the same exe without it.
        if bundle_type() == Some(BundleType::Nsis) && dir.join("uninstall.exe").is_file() {
            return Some(Kind::Install);
        }
        let scoop = dir.to_string_lossy().to_lowercase().contains("\\scoop\\apps\\");
        Some(Kind::Notify { scoop })
    }
    #[cfg(target_os = "linux")]
    {
        use tauri::utils::config::BundleType;
        use tauri::utils::platform::bundle_type;
        match bundle_type() {
            // The AppImage runtime sets APPIMAGE to the file the updater replaces.
            Some(BundleType::AppImage) if std::env::var_os("APPIMAGE").is_some() => Some(Kind::Install),
            Some(BundleType::Deb | BundleType::Rpm) => Some(Kind::Install),
            _ => None,
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    None
}

/// True when Wit runs from an MSIX package (the Microsoft Store), or when
/// Windows gives any answer other than "not packaged".
#[cfg(target_os = "windows")]
fn windows_packaged() -> bool {
    const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentPackageFullName(len: *mut u32, name: *mut u16) -> i32;
    }
    let mut len = 0u32;
    let code = unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) };
    code != APPMODEL_ERROR_NO_PACKAGE
}

#[derive(Default)]
struct State {
    off: bool,
    /// Unix seconds of the last check that reached the server.
    checked: u64,
}

impl State {
    fn load(path: &PathBuf) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else { return Self::default() };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return Self::default() };
        Self {
            off: v["off"].as_bool().unwrap_or(false),
            checked: v["checked"].as_u64().unwrap_or(0),
        }
    }

    fn save(&self, path: &PathBuf) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let v = serde_json::json!({ "off": self.off, "checked": self.checked });
        let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
    }
}
