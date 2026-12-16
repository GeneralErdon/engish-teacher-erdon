//! The voice-tutor api's OS calls that need `unsafe`, kept out of `vt-api` (which forbids it):
//!
//! - `DieWithParent`: an engine's death signal on Linux (`PR_SET_PDEATHSIG`);
//! - `physical_memory_mb`: the computer's memory where `/proc/meminfo` is not there.

mod die_with_parent;
mod memory;

pub use die_with_parent::DieWithParent;
pub use memory::physical_memory_mb;
