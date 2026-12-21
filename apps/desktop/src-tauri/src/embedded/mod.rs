//! The phone app's embedded backend (cargo feature `embedded-backend`): the api runs inside the
//! app, on a loopback port with a per-launch token, its master key wrapped by the Android Keystore
//! (spec: docs/superpowers/specs/2026-12-18-android-app-design.md).
//!
//! The decisions live in the tested modules (`settings`, `key`, `manager`), which build on every
//! platform. The Tauri wiring below exists only on Android: it needs the Keystore and a real app,
//! so it is excluded from coverage, as `shell.rs` is, and checked on the APK.

pub mod key;
pub mod manager;
pub mod settings;

#[cfg(target_os = "android")]
pub use wiring::{register, setup};

#[cfg(target_os = "android")]
mod wiring {
    use tauri::{Emitter as _, Manager as _, Runtime};

    use super::key::KeyVault;
    use super::manager::EmbeddedManager;
    use crate::backend::EVENT;
    use crate::backend::state::LocalBackend;

    /// The Android Keystore, through the app's `KeyVault` class.
    struct AndroidKeyVault;

    impl KeyVault for AndroidKeyVault {
        fn wrap(&self, key: &[u8]) -> Result<Vec<u8>, String> {
            vt_os::android::keystore_wrap(key).map_err(|error| error.to_string())
        }

        fn unwrap(&self, wrapped: &[u8]) -> Result<Vec<u8>, String> {
            vt_os::android::keystore_unwrap(wrapped).map_err(|error| error.to_string())
        }
    }

    /// Registers the backend's commands, under the desktop's names so the UI is shared.
    pub fn register<R: Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
        builder.invoke_handler(tauri::generate_handler![
            local_backend,
            restart_local_backend,
            use_this_computer,
            use_another_server,
            open_logs
        ])
    }

    /// Sets up the phone's trust, then starts the api in the background; the UI waits for it
    /// (it reads "starting" until the `local-backend` event says otherwise).
    ///
    /// # Errors
    ///
    /// When the app's folders cannot be found.
    pub fn setup<R: Runtime>(app: &tauri::App<R>) -> tauri::Result<()> {
        // Before the api's first request: its TLS settings are built once.
        if let Err(error) = vt_os::android::init_trust() {
            eprintln!("voice-tutor: the phone's certificate store is not set up: {error}");
        }
        let resolver = app.path();
        let data_dir = resolver.app_data_dir()?;
        let choice_file = resolver.app_config_dir()?.join("backend.json");
        let handle = app.handle().clone();
        app.manage(EmbeddedManager::new(
            data_dir,
            choice_file,
            std::sync::Arc::new(AndroidKeyVault),
            Box::new(move |backend: &LocalBackend| {
                let _ = handle.emit(EVENT, backend);
            }),
        ));
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            handle.state::<EmbeddedManager>().start().await;
        });
        Ok(())
    }

    #[tauri::command]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "Tauri hands commands their state by value"
    )]
    fn local_backend(manager: tauri::State<'_, EmbeddedManager>) -> LocalBackend {
        manager.current()
    }

    #[tauri::command]
    async fn restart_local_backend(
        manager: tauri::State<'_, EmbeddedManager>,
    ) -> Result<LocalBackend, String> {
        Ok(manager.restart().await)
    }

    /// "This phone" (the UI's command is the desktop's "This computer").
    #[tauri::command]
    async fn use_this_computer(
        manager: tauri::State<'_, EmbeddedManager>,
    ) -> Result<LocalBackend, String> {
        Ok(manager.use_this_phone().await)
    }

    #[tauri::command]
    async fn use_another_server(
        server: String,
        manager: tauri::State<'_, EmbeddedManager>,
    ) -> Result<LocalBackend, String> {
        manager.use_another_server(server).await
    }

    /// The Failed screen's "Open logs folder": a phone may have nothing to open it with, so the
    /// error says where the logs are.
    #[tauri::command]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "Tauri hands commands their state by value"
    )]
    fn open_logs(manager: tauri::State<'_, EmbeddedManager>) -> Result<(), String> {
        let log_dir = manager.log_dir();
        tauri_plugin_opener::open_path(&log_dir, None::<&str>)
            .map_err(|error| format!("The logs are in {}: {error}", log_dir.display()))
    }
}
