//! The outside world: the OS keyring, files, the database and the HTTP services the api calls.

pub mod anthropic_chat;
pub mod chat_factory;
pub mod folder_browser;
pub mod hf_download;
pub mod home;
pub mod http_client;
pub mod llama_router;
pub mod local_folder;
pub mod local_processes;
pub mod model_files;
pub mod openai_chat;
pub mod openai_models;
pub mod openai_stt;
pub mod openai_tts;
pub mod os_keyring;
pub mod provider_errors;
pub(crate) mod python_json;
pub mod secret_box;
pub mod secret_key;
pub mod speaches;
pub mod sql;
pub mod sse;
pub mod system_probe;
pub mod whispercpp;
