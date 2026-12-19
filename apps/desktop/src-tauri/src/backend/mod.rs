//! What the desktop's local backend and the phone's embedded backend share: the saved choice
//! (`choice`) and what the UI learns about the backend (`state`), so one Settings → Backend works
//! for both.

pub mod choice;
pub mod state;
