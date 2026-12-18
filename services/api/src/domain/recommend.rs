//! Which chat model the first-run screen recommends. A tier fits a GPU when its file plus
//! `MARGIN_MB` fits in that GPU's free memory. An integrated GPU is capped at the medium tier.
//! The recommendation is the largest tier that fits any GPU; with none, it is an API, and the
//! small tier stays on offer.

use vt_contracts::local::{ChatChoice, ChatRecommendation, GpuInfo, LocalTier};

use crate::domain::local_models::{LocalChatEntry, MARGIN_MB};

#[must_use]
pub fn recommend(gpus: &[GpuInfo], tiers: &[LocalChatEntry]) -> ChatRecommendation {
    let best = gpus
        .iter()
        .flat_map(|gpu| {
            tiers
                .iter()
                .filter(move |tier| !(gpu.integrated && rank(tier.tier) > rank(INTEGRATED_CAP)))
                .filter(move |tier| tier.approx_mb.saturating_add(MARGIN_MB) <= gpu.free_mb)
                .map(|tier| tier.tier)
        })
        .max_by_key(|tier| rank(*tier));
    match best {
        Some(tier) => ChatRecommendation {
            choice: ChatChoice::Local,
            tier,
        },
        None => ChatRecommendation {
            choice: ChatChoice::Api,
            tier: LocalTier::Small,
        },
    }
}

/// An integrated GPU shares the system's memory, which is slower: it stops at this tier, so
/// voice to voice stays quick.
const INTEGRATED_CAP: LocalTier = LocalTier::Medium;

const fn rank(tier: LocalTier) -> u8 {
    match tier {
        LocalTier::Small => 0,
        LocalTier::Medium => 1,
        LocalTier::Large => 2,
    }
}
