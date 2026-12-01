"""Turns HTTP failures from any provider into `ProviderError`s a user can act on."""

from vt_api.domain.llm import ProviderError

_MAX_DETAIL_CHARS = 300
_MIN_REDACTED_CHARS = 8
"""Shorter "keys" are placeholders (`none` for local servers), not secrets: replacing them would
mangle the message."""


def redact(text: str, secret: str | None) -> str:
    """`text` without `secret`: some providers repeat the key they rejected in their error body."""
    if secret and len(secret) >= _MIN_REDACTED_CHARS:
        return text.replace(secret, "[API key]")
    return text


def from_status(status: int, detail: str, secret: str | None = None) -> ProviderError:
    """`secret`: the key the request carried, removed from the provider's `detail` before it
    reaches a message (a message is shown to the user and may be logged)."""
    detail = redact(detail, secret).strip()[:_MAX_DETAIL_CHARS]
    match status:
        case 401 | 403:
            return ProviderError("auth", f"The provider rejected the API key (HTTP {status}).")
        case 404:
            return ProviderError(
                "not_found", "Not found (HTTP 404): check the base URL and the model name."
            )
        case 429:
            return ProviderError(
                "rate_limited", "Rate limit or quota reached (HTTP 429). Try again later."
            )
        case _ if status < 500:
            return ProviderError("bad_request", f"The provider refused the request: {detail}")
        case _:
            return ProviderError("unavailable", f"The provider failed (HTTP {status}): {detail}")


def connection_failed(base_url: str) -> ProviderError:
    return ProviderError("connection", f"Could not connect to {base_url}.")


def timed_out(base_url: str) -> ProviderError:
    return ProviderError("connection", f"{base_url} did not answer in time.")
