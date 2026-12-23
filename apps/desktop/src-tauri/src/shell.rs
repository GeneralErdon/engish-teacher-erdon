//! Tauri wiring: builds the app and connects the pure modules to the webview.
//!
//! Everything here needs a real window and webview, so unit tests cannot reach it and it is
//! excluded from the coverage gate (`just test-rust`). The decisions it delegates to live in
//! fully tested modules (`permissions`); this file is checked by clippy on Linux and Windows in
//! CI and by the manual microphone smoke test before each release (`docs/development.md`).

use tauri::webview::PermissionKind;
use tauri::{Manager, Runtime, Webview};

use crate::permissions;

/// Builds and runs the app: called from `main.rs` on desktop, and by Android through the
/// generated entry point.
///
/// # Panics
///
/// If the Tauri runtime cannot start, e.g. the system webview is missing.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    // The all-in-one app: one instance, and the commands of its local backend.
    #[cfg(feature = "local-backend")]
    let builder = crate::local::register(builder);
    // The phone app: the api inside the app, under the same commands.
    #[cfg(all(feature = "embedded-backend", target_os = "android"))]
    let builder = crate::embedded::register(builder);
    #[cfg(target_os = "android")]
    let builder = builder.on_page_load(|_webview, load| page::loaded(load.url()));
    builder
        // Links in notes open in the system browser (`opener:allow-open-url`, http(s)/mailto).
        .plugin(tauri_plugin_opener::init())
        .on_permission_request(|webview, kind| on_permission_request(&webview, kind))
        .setup(|app| {
            setup(app)?;
            #[cfg(feature = "local-backend")]
            crate::local::setup(app)?;
            #[cfg(all(feature = "embedded-backend", target_os = "android"))]
            crate::embedded::setup(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the voice-tutor desktop app")
        .run(|app, event| {
            // On exit the api gets its grace period, then its process tree ends.
            #[cfg(feature = "local-backend")]
            crate::local::on_event(app, &event);
            #[cfg(not(feature = "local-backend"))]
            let _ = (app, event);
        });
}

fn on_permission_request<R: Runtime>(
    webview: &Webview<R>,
    kind: PermissionKind,
) -> tauri::webview::PermissionResponse {
    let dev_url = if cfg!(debug_assertions) {
        webview.config().build.dev_url.as_ref()
    } else {
        None
    };
    // Android asks on its UI thread, which `webview.url()` would wait for: a 10 s freeze, then a
    // refusal. The page noted as it loaded answers instead.
    #[cfg(target_os = "android")]
    let page = page::current();
    #[cfg(not(target_os = "android"))]
    let page = webview.url().ok();
    permissions::respond(kind, page.as_ref(), dev_url)
}

/// The page the phone app's only webview shows, noted as each load starts and ends.
#[cfg(target_os = "android")]
mod page {
    use std::sync::{Mutex, PoisonError};

    use tauri::Url;

    static PAGE: Mutex<Option<Url>> = Mutex::new(None);

    pub fn loaded(url: &Url) {
        *PAGE.lock().unwrap_or_else(PoisonError::into_inner) = Some(url.clone());
    }

    pub fn current() -> Option<Url> {
        PAGE.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Per-webview settings that cannot be expressed through the builder. On Linux, turns on
/// WebKitGTK's `enable-media-stream`, which `getUserMedia` needs and wry leaves off.
#[cfg_attr(
    not(target_os = "linux"),
    expect(
        clippy::unnecessary_wraps,
        reason = "only Linux has per-webview work to do"
    )
)]
fn setup<R: Runtime>(app: &tauri::App<R>) -> tauri::Result<()> {
    #[cfg(target_os = "linux")]
    for window in app.webview_windows().into_values() {
        window.with_webview(|webview| {
            use webkit2gtk::{SettingsExt, WebViewExt};
            if let Some(settings) = WebViewExt::settings(&webview.inner()) {
                settings.set_enable_media_stream(true);
            }
        })?;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;
    Ok(())
}
