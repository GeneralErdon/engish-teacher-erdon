//! `/v1/learner` over HTTP, as `tests/integration/test_learner_api.py` has it: the real learner
//! service over the real settings database (in a temporary folder), defaults B1, native
//! explanations, Spanish. The LLM service is a fake that the routes here never reach.
//!
//! Every JSON answer is checked against the committed `OpenAPI` document when the app is dropped
//! (`support::TestApp`).

mod http_support;
mod support;

use std::sync::Arc;

use http_support::{TestApp, container_of, fake_container, learner_environment, spawn_app};
use serde_json::json;
use tempfile::TempDir;
use vt_api::adapters::secret_key::{KeySource, MasterKey};
use vt_api::adapters::sql::database::{Database, open_database};
use vt_api::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use vt_api::config::Settings;
use vt_api::services::learner::LearnerService;
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfileView, Source};

/// The app over a fresh database, which the test may write to directly. The folder lives as
/// long as the app.
struct Fixture {
    app: TestApp,
    database: Arc<Database>,
    _folder: TempDir,
}

fn client() -> Fixture {
    let folder = TempDir::new().expect("a temporary folder");
    let url = format!(
        "sqlite:///{}",
        folder.path().join("voice-tutor.db").display()
    );
    let master = MasterKey {
        value: [7; 32],
        source: KeySource::Environment,
        location: "VT_SECRET_KEY".to_owned(),
    };
    let database = open_database(&url, &master).expect("a fresh database");
    let learner = LearnerService::new(
        Arc::new(SqlLearnerProfileRepository::new(Arc::clone(&database))),
        learner_environment(),
        "es".to_owned(),
    );
    let fake = fake_container();
    let container = Arc::new(container_of(
        Arc::clone(&fake.container.llm),
        Arc::new(learner),
        Arc::clone(&fake.container.speech),
    ));
    Fixture {
        app: spawn_app(&Settings::defaults(), container),
        database,
        _folder: folder,
    }
}

async fn view(app: &TestApp) -> LearnerProfileView {
    let response = app.get("/v1/learner").await;
    assert_eq!(response.status, 200, "{}", response.text());
    response.parse()
}

#[tokio::test]
async fn defaults_come_from_the_environment() {
    let fixture = client();

    assert_eq!(
        view(&fixture.app).await,
        LearnerProfileView {
            level: CefrLevel::B1,
            explanations: ExplanationLanguage::Native,
            native_language: "es".to_owned(),
            source: Source::Environment,
        }
    );
}

#[tokio::test]
async fn saving_the_profile() {
    let fixture = client();

    let saved = fixture
        .app
        .put(
            "/v1/learner",
            &json!({"level": "C1", "explanations": "english"}),
        )
        .await;

    assert_eq!(saved.status, 200, "{}", saved.text());
    // The answer is the saved view itself (`LearnerProfileView`), as Python's route returns it.
    assert_eq!(
        saved.parse::<LearnerProfileView>(),
        LearnerProfileView {
            level: CefrLevel::C1,
            explanations: ExplanationLanguage::English,
            native_language: "es".to_owned(),
            source: Source::Saved,
        }
    );
    let view = view(&fixture.app).await;
    assert_eq!(
        (view.level, view.explanations, view.source),
        (CefrLevel::C1, ExplanationLanguage::English, Source::Saved)
    );
}

#[tokio::test]
async fn rejects_unknown_levels() {
    let fixture = client();

    let response = fixture
        .app
        .put(
            "/v1/learner",
            &json!({"level": "D1", "explanations": "native"}),
        )
        .await;

    assert_eq!(response.status, 422, "{}", response.text());
    // pydantic's words, at the field, without the value (Python's `validation_problem`).
    assert_eq!(
        response.json(),
        json!({"detail": [{
            "loc": ["body", "level"],
            "msg": "Input should be 'A1', 'A2', 'B1', 'B2', 'C1' or 'C2'",
            "type": "literal_error",
        }]})
    );
    assert_eq!(view(&fixture.app).await.source, Source::Environment);
}

#[tokio::test]
async fn an_unreadable_profile_falls_back_to_the_environment() {
    let fixture = client();
    fixture
        .database
        .run(|connection| {
            connection.execute(
                "INSERT INTO learner_profile (id, level, explanations) VALUES (1, 'Z9', 'klingon')",
                [],
            )
        })
        .await
        .expect("a row written past the repository");

    let view = view(&fixture.app).await;

    assert_eq!(view.source, Source::Environment);
}
