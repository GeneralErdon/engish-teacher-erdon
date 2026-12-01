"""Keeps the note-taker off a provider while a conversation is using it: a local server (one
GPU) answering the tutor must not also be writing notes. Conversations on other providers, or
none at all, leave the way free."""

import asyncio
from collections import Counter


class ProviderGate:
    def __init__(self) -> None:
        self._open: Counter[str] = Counter()
        self._released: dict[str, asyncio.Event] = {}

    def opened(self, provider_id: str) -> None:
        self._open[provider_id] += 1

    def closed(self, provider_id: str) -> None:
        if self._open[provider_id] > 1:
            self._open[provider_id] -= 1
            return
        self._open.pop(provider_id, None)
        if (released := self._released.pop(provider_id, None)) is not None:
            released.set()

    def busy(self, provider_id: str) -> bool:
        return self._open[provider_id] > 0

    async def wait_free(self, provider_id: str) -> None:
        """Returns once no open conversation uses `provider_id` (at once if none does)."""
        while self.busy(provider_id):
            await self._released.setdefault(provider_id, asyncio.Event()).wait()
