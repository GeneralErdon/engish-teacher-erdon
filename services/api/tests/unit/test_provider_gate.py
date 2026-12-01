"""The provider gate (spec: "The pipeline", "It gives way to conversations").

While a conversation is open on a provider, the note-taking worker starts no model call on that
provider: `wait_free` blocks until the last conversation on it closes. Calls on other providers
go ahead at once. Sessions tell the gate when they open and close, and a close that comes twice
(`session.end`, then the socket's `finally`) never leaves a provider owing a conversation.
"""

import asyncio

from vt_api.services.provider_gate import ProviderGate

TURNS = 10
"""Event-loop turns given to a waiter, enough for one that is free to finish."""


async def _settle() -> None:
    for _ in range(TURNS):
        await asyncio.sleep(0)


async def test_gate_waits_and_releases() -> None:
    gate = ProviderGate()
    gate.opened("p")
    waiter = asyncio.create_task(gate.wait_free("p"))
    await _settle()

    assert gate.busy("p")
    assert not waiter.done()

    async with asyncio.timeout(1):
        await gate.wait_free("q")  # another provider: at once
    assert not gate.busy("q")
    assert not waiter.done()

    gate.closed("p")
    async with asyncio.timeout(1):
        await waiter
    assert not gate.busy("p")

    # A second close (the session closed twice) never goes below zero: one open is busy again.
    gate.closed("p")
    assert not gate.busy("p")
    gate.opened("p")
    assert gate.busy("p")
    gate.closed("p")
    assert not gate.busy("p")


async def test_a_provider_never_opened_is_free() -> None:
    gate = ProviderGate()

    gate.closed("never-opened")  # nothing to close: still free, never negative

    assert not gate.busy("never-opened")
    async with asyncio.timeout(1):
        await gate.wait_free("never-opened")
    gate.opened("never-opened")
    assert gate.busy("never-opened")


async def test_two_conversations_on_one_provider_keep_it_busy_until_both_close() -> None:
    gate = ProviderGate()
    gate.opened("p")
    gate.opened("p")
    waiter = asyncio.create_task(gate.wait_free("p"))

    gate.closed("p")
    await _settle()
    assert gate.busy("p")
    assert not waiter.done()

    gate.closed("p")
    async with asyncio.timeout(1):
        await waiter
    assert not gate.busy("p")


async def test_closing_one_provider_releases_only_its_waiters() -> None:
    gate = ProviderGate()
    gate.opened("p")
    gate.opened("q")
    on_p = [asyncio.create_task(gate.wait_free("p")) for _ in range(3)]
    on_q = asyncio.create_task(gate.wait_free("q"))

    gate.closed("q")
    async with asyncio.timeout(1):
        await on_q
    await _settle()
    assert not any(waiter.done() for waiter in on_p)

    gate.closed("p")
    async with asyncio.timeout(1):
        await asyncio.gather(*on_p)  # every waiter on the provider, not only the first


# ---------------------------------------------------------------- audit (Task 6)


async def test_a_cancelled_waiter_does_not_hold_up_the_others() -> None:
    """The worker is stopped (`aclose`) while it waits for a conversation to end: the other
    waiters keep waiting, and the close still releases them."""
    gate = ProviderGate()
    gate.opened("p")
    cancelled = asyncio.create_task(gate.wait_free("p"))
    others = [asyncio.create_task(gate.wait_free("p")) for _ in range(2)]
    await _settle()

    cancelled.cancel()
    await _settle()

    assert cancelled.cancelled()
    assert gate.busy("p")
    assert not any(waiter.done() for waiter in others)

    gate.closed("p")
    async with asyncio.timeout(1):
        await asyncio.gather(*others)
    assert not gate.busy("p")


async def test_cancelling_the_only_waiter_leaves_the_gate_usable() -> None:
    gate = ProviderGate()
    gate.opened("p")
    waiter = asyncio.create_task(gate.wait_free("p"))
    await _settle()
    waiter.cancel()
    await _settle()

    gate.closed("p")  # nobody left to release
    assert not gate.busy("p")
    async with asyncio.timeout(1):
        await gate.wait_free("p")

    gate.opened("p")
    again = asyncio.create_task(gate.wait_free("p"))
    await _settle()
    assert not again.done()  # a new conversation blocks again

    gate.closed("p")
    async with asyncio.timeout(1):
        await again


async def test_a_provider_reopened_before_its_waiters_run_keeps_them_waiting() -> None:
    """A conversation closes and the learner opens the next one at once, before the waiting
    worker got to run: the provider is busy again, so the worker keeps waiting."""
    gate = ProviderGate()
    gate.opened("p")
    waiters = [asyncio.create_task(gate.wait_free("p")) for _ in range(3)]
    await _settle()

    gate.closed("p")
    gate.opened("p")  # same loop turn: no waiter has run yet
    await _settle()

    assert gate.busy("p")
    assert not any(waiter.done() for waiter in waiters)

    gate.closed("p")
    async with asyncio.timeout(1):
        await asyncio.gather(*waiters)


async def test_a_waiter_that_starts_after_the_close_returns_at_once() -> None:
    gate = ProviderGate()
    gate.opened("p")
    gate.closed("p")

    async with asyncio.timeout(1):
        await gate.wait_free("p")


async def test_more_closes_than_opens_never_leave_a_debt() -> None:
    """`session.end`, then the socket's `finally`, for each of two conversations: four closes
    for two opens. The provider is free, and the next open makes it busy again (not still owed
    two closes)."""
    gate = ProviderGate()
    gate.opened("p")
    gate.opened("p")
    for _ in range(4):
        gate.closed("p")

    assert not gate.busy("p")
    async with asyncio.timeout(1):
        await gate.wait_free("p")

    gate.opened("p")
    waiter = asyncio.create_task(gate.wait_free("p"))
    await _settle()
    assert gate.busy("p")
    assert not waiter.done()

    gate.closed("p")
    async with asyncio.timeout(1):
        await waiter


async def test_many_waiters_on_many_providers_are_all_released() -> None:
    """Interleaved opens and closes on several providers: each provider's waiters are released
    exactly when its last conversation closes, whatever the others do."""
    gate = ProviderGate()
    providers = [f"p{n}" for n in range(5)]
    for provider in providers:
        gate.opened(provider)
        gate.opened(provider)
    waiters = {
        provider: [asyncio.create_task(gate.wait_free(provider)) for _ in range(20)]
        for provider in providers
    }
    await _settle()

    for provider in providers:
        gate.closed(provider)  # one of two: all still busy
    await _settle()
    assert not any(waiter.done() for group in waiters.values() for waiter in group)

    for released, provider in enumerate(providers, start=1):
        gate.closed(provider)
        async with asyncio.timeout(1):
            await asyncio.gather(*waiters[provider])
        await _settle()
        still = providers[released:]
        assert not any(waiter.done() for other in still for waiter in waiters[other])
        assert [gate.busy(other) for other in providers] == [other in still for other in providers]
