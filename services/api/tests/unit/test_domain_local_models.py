"""The local chat models: three tiers of one family, each a single GGUF file."""

import dataclasses
from typing import get_args

import pytest

from vt_api.domain.local_models import (
    LOCAL_CHAT,
    MARGIN_MB,
    LocalChatEntry,
    chat_single_file_repos,
    local_chat_entry,
)
from vt_api.domain.speech import KOKORO_ALIAS, split_model_id
from vt_contracts.local import LocalTier


def test_local_chat_tiers() -> None:
    assert [(e.key, e.tier, e.model_id, e.alias, e.approx_mb) for e in LOCAL_CHAT] == [
        (
            "chat-small",
            "small",
            "ggml-org/gemma-3-1b-it-GGUF/gemma-3-1b-it-Q4_K_M.gguf",
            "gemma-3-1b-it",
            769,
        ),
        (
            "chat-medium",
            "medium",
            "ggml-org/gemma-3-4b-it-GGUF/gemma-3-4b-it-Q4_K_M.gguf",
            "gemma-3-4b-it",
            2374,
        ),
        (
            "chat-large",
            "large",
            "ggml-org/gemma-3-12b-it-GGUF/gemma-3-12b-it-Q4_K_M.gguf",
            "gemma-3-12b-it",
            6962,
        ),
    ]
    assert all(e.label.strip() for e in LOCAL_CHAT)
    assert MARGIN_MB == 1536


def test_every_tier_is_one_file_with_its_own_alias() -> None:
    files = [split_model_id(e.model_id)[1] for e in LOCAL_CHAT]

    assert all(file is not None and file.endswith(".gguf") for file in files)
    aliases = [e.alias for e in LOCAL_CHAT]
    assert len(set(aliases)) == len(aliases)
    assert KOKORO_ALIAS not in aliases  # one router serves the voice and the chat models
    assert len({e.key for e in LOCAL_CHAT}) == len(LOCAL_CHAT)
    assert len({e.label for e in LOCAL_CHAT}) == len(LOCAL_CHAT)


def test_the_tiers_are_the_contract_tiers() -> None:
    assert tuple(e.tier for e in LOCAL_CHAT) == get_args(LocalTier.__value__)


def test_local_chat_entry() -> None:
    assert local_chat_entry("chat-medium") is LOCAL_CHAT[1]
    assert local_chat_entry("chat-small") is LOCAL_CHAT[0]
    assert local_chat_entry("medium") is None  # a tier is not a key
    assert local_chat_entry("") is None


def test_chat_single_file_repos() -> None:
    assert chat_single_file_repos() == frozenset(
        {
            "ggml-org/gemma-3-1b-it-GGUF",
            "ggml-org/gemma-3-4b-it-GGUF",
            "ggml-org/gemma-3-12b-it-GGUF",
        }
    )


def test_an_entry_is_frozen() -> None:
    entry = LOCAL_CHAT[0]

    with pytest.raises(dataclasses.FrozenInstanceError):
        entry.alias = "other"  # type: ignore[misc]
    assert isinstance(entry, LocalChatEntry)
    assert not hasattr(entry, "__dict__")  # slots
