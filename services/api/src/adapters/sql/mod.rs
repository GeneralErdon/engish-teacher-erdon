//! The settings database: SQLite in a private file, the API keys sealed per column, the schema
//! migrated at startup.

pub mod database;
pub mod learner_profile;
pub mod llm_config;
pub mod migrations;
pub mod notebook_settings;
pub mod speech_settings;
