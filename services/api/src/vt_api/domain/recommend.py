"""Which chat model the first-run screen recommends (spec: "The hardware report").

A tier fits a GPU when its file plus `MARGIN_MB` fits in that GPU's free memory. An integrated
GPU shares the system's memory, which is slower: it is capped at the medium tier, so voice to
voice stays quick. The recommendation is the largest tier that fits any GPU; with none, it is an
API, and the small tier stays on offer.
"""

from collections.abc import Sequence

from vt_api.domain.local_models import LOCAL_CHAT, MARGIN_MB, LocalChatEntry
from vt_contracts.local import ChatRecommendation, GpuInfo, LocalTier

_ORDER: tuple[LocalTier, ...] = ("small", "medium", "large")
_INTEGRATED_CAP: LocalTier = "medium"


def recommend(
    gpus: Sequence[GpuInfo], tiers: Sequence[LocalChatEntry] = LOCAL_CHAT
) -> ChatRecommendation:
    best: LocalTier | None = None
    for gpu in gpus:
        for tier in tiers:
            if gpu.integrated and _ORDER.index(tier.tier) > _ORDER.index(_INTEGRATED_CAP):
                continue
            if tier.approx_mb + MARGIN_MB <= gpu.free_mb and (
                best is None or _ORDER.index(tier.tier) > _ORDER.index(best)
            ):
                best = tier.tier
    if best is None:
        return ChatRecommendation(choice="api", tier="small")
    return ChatRecommendation(choice="local", tier=best)
