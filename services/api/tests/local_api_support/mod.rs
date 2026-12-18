//! Local mode's app over fakes, for the HTTP tests of its routes (`local_api`, `contract`): the
//! real `SystemService`, `SetupService` and `LocalModelsService` of `container.py`'s local
//! wiring, on the real `LlmService` and local mode's `SpeechService` over in-memory settings, with
//! the fakes of `local_services_support` for the models folder, the engines and the hardware.
//!
//! It stands in for the `world` and `client` fixtures of Python's
//! `tests/integration/test_local_api.py` (`_wire`, `_local_settings`).

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tempfile::TempDir;
use vt_api::config::Settings;
use vt_api::container::Container;
use vt_api::ports::engines::Engines;
use vt_api::ports::llm::LlmConfigRepository;
use vt_api::ports::speech::ModelFiles;
use vt_api::ports::system::SystemProbe;
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::LlmService;
use vt_api::services::local_models::LocalModelsService;
use vt_api::services::setup::SetupService;
use vt_api::services::speech::SpeechService;
use vt_api::services::system::SystemService;
use vt_contracts::local::GpuInfo;

use crate::http_support::{
    NATIVE_LANGUAGE, TestApp, container_of, learner_environment, spawn_app_with,
};
use crate::local_services_support::{
    Events, FakeEngines, FakeFiles, FakeProbe, FlakyLlmStore, local_llm, local_speech,
};
use crate::speech_service_support::MemorySpeechRepository;
use crate::support::MemoryLearnerRepository;

/// Intel's Lunar Lake, as `llama-server --list-devices` reports it: an integrated GPU sharing
/// 32 GiB.
pub fn lunar_lake() -> GpuInfo {
    GpuInfo {
        name: "Intel(R) Graphics (LNL)".to_owned(),
        total_mb: 23699,
        free_mb: 13000,
        integrated: true,
    }
}

/// The settings of local mode (`VT_LOCAL_ENGINES_DIR` set): the Host check on, the local routes
/// mounted unless the router is told otherwise.
pub fn local_settings(engines_dir: &Path) -> Settings {
    let settings = Settings {
        local_engines_dir: Some(engines_dir.to_path_buf()),
        ..Settings::defaults()
    };
    assert!(settings.local(), "local mode's settings");
    settings
}

/// Local mode's container as `container.py` wires it (Python's `_wire`), over `files`: the
/// system report on `probe` and `engines` for `models_dir`, the first run and the local chat
/// models over `files`, `llm`, `speech` and `engines`. The learner service is in memory, the
/// learning folder in a temporary folder (`http_support::container_of`). No engine supervisor:
/// no route reads it.
pub fn wire(
    files: &Arc<dyn ModelFiles>,
    llm: &Arc<LlmService>,
    speech: &Arc<SpeechService>,
    engines: &Arc<dyn Engines>,
    probe: Arc<dyn SystemProbe>,
    models_dir: PathBuf,
) -> Container {
    let learner = Arc::new(LearnerService::new(
        MemoryLearnerRepository::new(),
        learner_environment(),
        NATIVE_LANGUAGE.to_owned(),
    ));
    let system = Arc::new(SystemService::new(probe, Arc::clone(engines), models_dir));
    let setup = SetupService::new(
        Arc::clone(files),
        Arc::clone(llm),
        Arc::clone(speech),
        Arc::clone(engines),
        Arc::clone(&system),
    );
    let local_models =
        LocalModelsService::new(Arc::clone(files), Arc::clone(llm), Arc::clone(engines));
    Container {
        system: Some(system),
        setup: Some(setup),
        local_models: Some(local_models),
        ..container_of(Arc::clone(llm), learner, Arc::clone(speech))
    }
}

/// Python's `world` fixture: a fresh models folder, the engines running, Lunar Lake with
/// 32 768 MiB of memory (21 000 available) and 120 000 MiB free on the disk, and the conversation
/// on "This computer" with the medium tier, as local mode starts.
pub struct LocalWorld {
    pub events: Events,
    pub files: Arc<FakeFiles>,
    pub engines: Arc<FakeEngines>,
    pub probe: Arc<FakeProbe>,
    /// The LLM settings, which can be made to fail.
    pub store: Arc<FlakyLlmStore>,
    pub llm: Arc<LlmService>,
    pub speech_settings: Arc<MemorySpeechRepository>,
    pub speech: Arc<SpeechService>,
    /// The models folder the system report reads the disk of.
    pub models_dir: PathBuf,
    pub container: Arc<Container>,
    /// Holds the engines' and the models' folders.
    pub folder: TempDir,
}

impl LocalWorld {
    pub fn new() -> Self {
        Self::with_files(FakeFiles::shared)
    }

    /// The world over the models folder `wrap` makes of the fake one: the first run and the
    /// local chat models use it, the speech service the fake itself.
    pub fn with_files(wrap: impl FnOnce(&Arc<FakeFiles>) -> Arc<dyn ModelFiles>) -> Self {
        let folder = TempDir::new().expect("a temporary folder");
        let models_dir = folder.path().join("models");
        std::fs::create_dir_all(&models_dir).expect("the models folder");
        let events = Events::default();
        let files = FakeFiles::new(&events);
        let engines = FakeEngines::new(&events);
        let probe = FakeProbe::with(vec![lunar_lake()], (32768, 21000), 120_000);
        let store = FlakyLlmStore::new();
        let llm = local_llm(Arc::clone(&store) as Arc<dyn LlmConfigRepository>);
        let speech_settings = MemorySpeechRepository::new();
        let speech = local_speech(&files, Arc::clone(&speech_settings));
        let container = wire(
            &wrap(&files),
            &llm,
            &speech,
            &engines.shared(),
            probe.shared(),
            models_dir.clone(),
        );
        Self {
            events,
            files,
            engines,
            probe,
            store,
            llm,
            speech_settings,
            speech,
            models_dir,
            container: Arc::new(container),
            folder,
        }
    }

    /// The engines' folder of [`LocalWorld::settings`].
    pub fn engines_dir(&self) -> PathBuf {
        self.folder.path().join("engines")
    }

    /// Local mode's settings (Python's `_local_settings(tmp_path)`).
    pub fn settings(&self) -> Settings {
        local_settings(&self.engines_dir())
    }

    /// Python's `client` fixture: `create_app(_local_settings(tmp_path), world.container)`.
    pub fn spawn(&self) -> TestApp {
        self.spawn_with(&self.settings(), None)
    }

    /// The app over this world's container, with `settings` and `local_routes`.
    pub fn spawn_with(&self, settings: &Settings, local_routes: Option<bool>) -> TestApp {
        spawn_app_with(settings, Arc::clone(&self.container), local_routes)
    }
}

impl Default for LocalWorld {
    fn default() -> Self {
        Self::new()
    }
}
