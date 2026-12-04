"""The local chat models of the all-in-one app: three tiers of one family (Gemma 3, instruct,
Q4_K_M from ggml-org), each one GGUF file served by the local router under its alias.

Which tier a computer gets is the recommendation rule's call (`domain/recommend.py`): a tier fits
a GPU when its file plus `MARGIN_MB` fits in the GPU's free memory.
"""

from dataclasses import dataclass

from vt_api.domain.speech import split_model_id
from vt_contracts.local import LocalTier

MARGIN_MB = 1536
"""Memory a model needs beyond its file: the context, the voice, and room for the desktop."""


@dataclass(frozen=True, slots=True)
class LocalChatEntry:
    key: str
    tier: LocalTier
    model_id: str
    """`org/name/file.gguf`: one file of a repository."""
    alias: str
    """The router's name for it, and the model id of the "This computer" provider."""
    label: str
    approx_mb: int


LOCAL_CHAT: tuple[LocalChatEntry, ...] = (
    LocalChatEntry(
        "chat-small",
        "small",
        "ggml-org/gemma-3-1b-it-GGUF/gemma-3-1b-it-Q4_K_M.gguf",
        "gemma-3-1b-it",
        "Gemma 3 1B (small)",
        769,
    ),
    LocalChatEntry(
        "chat-medium",
        "medium",
        "ggml-org/gemma-3-4b-it-GGUF/gemma-3-4b-it-Q4_K_M.gguf",
        "gemma-3-4b-it",
        "Gemma 3 4B (medium)",
        2374,
    ),
    LocalChatEntry(
        "chat-large",
        "large",
        "ggml-org/gemma-3-12b-it-GGUF/gemma-3-12b-it-Q4_K_M.gguf",
        "gemma-3-12b-it",
        "Gemma 3 12B (large)",
        6962,
    ),
)


def local_chat_entry(key: str) -> LocalChatEntry | None:
    return next((entry for entry in LOCAL_CHAT if entry.key == key), None)


def chat_single_file_repos() -> frozenset[str]:
    """The repositories of the tiers: `HfModelFiles` fetches and removes their files one by one."""
    return frozenset(split_model_id(entry.model_id)[0] for entry in LOCAL_CHAT)
