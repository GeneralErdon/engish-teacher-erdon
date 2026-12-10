//! The learner's profile: `GET`/`PUT /v1/learner`.

use serde::{Deserialize, Serialize};

literal_enum! {
    pub enum CefrLevel { A1 = "A1", A2 = "A2", B1 = "B1", B2 = "B2", C1 = "C1", C2 = "C2" }
}

literal_enum! {
    /// Language of correction explanations: English, or the learner's native language.
    pub enum ExplanationLanguage { English = "english", Native = "native" }
}

literal_enum! {
    /// Where settings come from: the `VT_*` variables, or saved from the UI.
    pub enum Source { Environment = "environment", Saved = "saved" }
}

/// What the learner can change from the UI. Body of `PUT /v1/learner`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearnerProfile {
    pub level: CefrLevel,
    pub explanations: ExplanationLanguage,
}

/// Body of `GET`/`PUT /v1/learner`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearnerProfileView {
    pub level: CefrLevel,
    pub explanations: ExplanationLanguage,
    /// ISO 639 code (`VT_LEARNER_L1`), e.g. `es`.
    pub native_language: String,
    pub source: Source,
}

impl crate::validate::FromJson for LearnerProfile {
    fn from_json(value: &serde_json::Value) -> Result<Self, Vec<crate::validate::Issue>> {
        use crate::validate::{Fields, literal};
        let mut fields = Fields::of(value, &["level", "explanations"])?;
        let level = fields.required("level", literal);
        let explanations = fields.required("explanations", literal);
        fields.finish()?;
        Ok(Self {
            level: level.expect("checked"),
            explanations: explanations.expect("checked"),
        })
    }
}
