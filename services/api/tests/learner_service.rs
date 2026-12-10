//! `vt_api::services::learner` is the Python api's `LearnerService`
//! (`services/api/src/vt_api/services/learner.py`).
//!
//! The first test translates `tests/unit/test_learner_service.py` and keeps its name; like the
//! Python fixture, it runs the real service over the real SQLite repository, in a temporary
//! folder. The rest cover what the Python service does without a test of its own: where the view
//! says the profile comes from, what `save` returns, and a store that fails.

mod support;

use std::sync::Arc;

use support::{BROKEN_STORE, BrokenStore, MemoryLearnerRepository};
use tempfile::TempDir;
use vt_api::adapters::secret_key::{KeySource, MasterKey};
use vt_api::adapters::sql::database::open_database;
use vt_api::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use vt_api::ports::StorageError;
use vt_api::ports::learner::LearnerProfileRepository;
use vt_api::services::learner::LearnerService;
use vt_contracts::learner::{
    CefrLevel, ExplanationLanguage, LearnerProfile, LearnerProfileView, Source,
};

/// `VT_LEARNER_LEVEL` and `VT_LEARNER_EXPLANATIONS` in the Python fixture: B1, native.
fn environment() -> LearnerProfile {
    profile(CefrLevel::B1, ExplanationLanguage::Native)
}

/// `VT_LEARNER_L1` in the Python fixture.
const NATIVE_LANGUAGE: &str = "es";

fn profile(level: CefrLevel, explanations: ExplanationLanguage) -> LearnerProfile {
    LearnerProfile {
        level,
        explanations,
    }
}

fn view(profile: &LearnerProfile, source: Source) -> LearnerProfileView {
    LearnerProfileView {
        level: profile.level,
        explanations: profile.explanations,
        native_language: NATIVE_LANGUAGE.to_owned(),
        source,
    }
}

fn service(repository: Arc<dyn LearnerProfileRepository>) -> LearnerService {
    LearnerService::new(repository, environment(), NATIVE_LANGUAGE.to_owned())
}

/// The real service over the real database in a temporary folder; defaults B1, Spanish. The
/// folder lives as long as the service is used.
fn sql_service() -> (LearnerService, TempDir) {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join("voice-tutor.db");
    let master = MasterKey {
        value: [0x11; 32],
        source: KeySource::Environment,
        location: "VT_SECRET_KEY".to_owned(),
    };
    let database = open_database(&format!("sqlite:///{}", path.display()), &master)
        .unwrap_or_else(|error| panic!("{} does not open: {error}", path.display()));
    let repository = Arc::new(SqlLearnerProfileRepository::new(database));
    (service(repository), folder)
}

fn assert_broken(error: &StorageError) {
    assert!(matches!(error, StorageError::Closed), "{error:?}");
    assert_eq!(error.to_string(), BROKEN_STORE);
}

// ---------------------------------------------------------------- test_learner_service.py

#[tokio::test]
async fn profile_is_the_saved_one_or_the_default() {
    let (learner_service, _folder) = sql_service();

    assert_eq!(
        learner_service.profile().await.expect("the profile"),
        profile(CefrLevel::B1, ExplanationLanguage::Native)
    );

    learner_service
        .save(profile(CefrLevel::A2, ExplanationLanguage::English))
        .await
        .expect("saved");

    assert_eq!(
        learner_service.profile().await.expect("the profile"),
        profile(CefrLevel::A2, ExplanationLanguage::English)
    );
    assert_eq!(learner_service.native_language(), "es");
}

// ---------------------------------------------------------------- the view

#[tokio::test]
async fn the_view_says_where_the_profile_comes_from() {
    let repository = MemoryLearnerRepository::new();
    let learner_service = service(repository.clone());
    let chosen = profile(CefrLevel::C1, ExplanationLanguage::English);

    assert_eq!(
        learner_service.view().await.expect("the view"),
        view(&environment(), Source::Environment)
    );

    learner_service.save(chosen.clone()).await.expect("saved");

    assert_eq!(
        learner_service.view().await.expect("the view"),
        view(&chosen, Source::Saved)
    );
}

#[tokio::test]
async fn save_stores_the_profile_and_returns_its_view() {
    let repository = MemoryLearnerRepository::new();
    let learner_service = service(repository.clone());
    let chosen = profile(CefrLevel::A1, ExplanationLanguage::Native);

    let saved = learner_service.save(chosen.clone()).await.expect("saved");

    assert_eq!(saved, view(&chosen, Source::Saved));
    assert_eq!(repository.saved(), Some(chosen));
}

#[tokio::test]
async fn a_saved_profile_equal_to_the_default_is_still_saved() {
    let repository = MemoryLearnerRepository::new();
    let learner_service = service(repository.clone());

    let saved = learner_service.save(environment()).await.expect("saved");

    assert_eq!(saved.source, Source::Saved);
    assert_eq!(
        learner_service.view().await.expect("the view").source,
        Source::Saved
    );
    assert_eq!(repository.saved(), Some(environment()));
}

#[test]
fn native_language_is_vt_learner_l1() {
    let learner_service = LearnerService::new(
        MemoryLearnerRepository::new(),
        environment(),
        "pt-BR".to_owned(),
    );

    assert_eq!(learner_service.native_language(), "pt-BR");
}

// ---------------------------------------------------------------- a store that fails

#[tokio::test]
async fn a_store_that_fails_is_an_error() {
    let learner_service = service(Arc::new(BrokenStore));

    assert_broken(&learner_service.profile().await.expect_err("profile"));
    assert_broken(&learner_service.view().await.expect_err("view"));
    assert_broken(
        &learner_service
            .save(profile(CefrLevel::B2, ExplanationLanguage::English))
            .await
            .expect_err("save"),
    );
}

// ---------------------------------------------------------------- audit (Task 7)

/// Nothing is cached: a profile saved past the service (another window) shows on the next read.
#[tokio::test]
async fn a_profile_saved_elsewhere_shows_at_once() {
    let repository = MemoryLearnerRepository::new();
    let learner_service = service(repository.clone());
    assert_eq!(
        learner_service.view().await.expect("the view").source,
        Source::Environment
    );
    let elsewhere = profile(CefrLevel::C2, ExplanationLanguage::English);

    repository.save(&elsewhere).await.expect("saved elsewhere");

    assert_eq!(
        learner_service.profile().await.expect("the profile"),
        elsewhere
    );
    assert_eq!(
        learner_service.view().await.expect("the view"),
        view(&elsewhere, Source::Saved)
    );
}

/// The SQLite repository through the service: a saved profile survives a new service on the
/// same database, as a restart of the api would see it.
#[tokio::test]
async fn a_saved_profile_survives_a_new_service() {
    let folder = TempDir::new().expect("a temporary folder");
    let url = format!(
        "sqlite:///{}",
        folder.path().join("voice-tutor.db").display()
    );
    let master = MasterKey {
        value: [0x11; 32],
        source: KeySource::Environment,
        location: "VT_SECRET_KEY".to_owned(),
    };
    let chosen = profile(CefrLevel::B2, ExplanationLanguage::English);
    {
        let database = open_database(&url, &master).expect("the database opens");
        let first = service(Arc::new(SqlLearnerProfileRepository::new(database.clone())));
        first.save(chosen.clone()).await.expect("saved");
        database.close();
    }

    let database = open_database(&url, &master).expect("the database opens again");
    let restarted = service(Arc::new(SqlLearnerProfileRepository::new(database)));

    assert_eq!(
        restarted.view().await.expect("the view"),
        view(&chosen, Source::Saved)
    );
}
