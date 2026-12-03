"""The local llama.cpp router (`llama-server` in router mode): the voices of Kokoro, and loading
or unloading a model by its alias. Every call carries the router's per-launch key.

As the voice's `SpeechModelServer` in local mode it lists nothing installed: the models folder
says what is installed there.
"""

from collections.abc import Mapping
from typing import Any, Literal

import httpx2

from vt_api.adapters.provider_errors import connection_failed, from_status, timed_out
from vt_api.domain.llm import ProviderError
from vt_api.domain.speech import KOKORO_ALIAS, LOCAL_VOICE
from vt_contracts.speech import Voice

_ACCENTS: dict[str, Literal["american", "british"]] = {"a": "american", "b": "british"}
_GENDERS: dict[str, Literal["female", "male"]] = {"f": "female", "m": "male"}
_FINE = ("model is already running", "model is not running")
"""b12556's 400 answers to loading a loaded model and unloading an unloaded one."""


class LlamaRouter:
    def __init__(
        self,
        http: httpx2.AsyncClient,
        base_url: str,
        api_key: str,
        *,
        aliases: Mapping[str, str] | None = None,
    ) -> None:
        self._http = http
        self._base = base_url.rstrip("/")
        self._key = api_key
        self._aliases = (
            dict(aliases) if aliases is not None else {LOCAL_VOICE.model_id: KOKORO_ALIAS}
        )

    async def is_speaches(self) -> bool:
        return False

    async def installed(self) -> set[str]:
        return set()

    async def voices(self, model_id: str) -> list[Voice]:
        """Kokoro's English voices: `a*` American and `b*` British, `?f*` female and `?m*`
        male. Any model the router does not serve as a voice has none."""
        alias = self._aliases.get(model_id)
        if alias is None:
            return []
        response = await self._send("GET", "/props", params={"model": alias})
        try:
            names = response.json().get("voices", [])
        except (ValueError, AttributeError) as error:
            raise ProviderError(
                "bad_request", f"{self._base} did not answer like the llama.cpp router."
            ) from error
        return [voice for name in names if isinstance(name, str) and (voice := _english(name))]

    async def unload(self, model_id: str) -> None:
        await self._send(
            "POST", "/models/unload", json={"model": self._aliases.get(model_id, model_id)}
        )

    async def load(self, alias: str) -> None:
        """Ask the router to load `alias` now (it answers at once and loads in the background)."""
        await self._send("POST", "/models/load", json={"model": alias})

    async def _send(
        self,
        method: str,
        path: str,
        *,
        params: dict[str, str] | None = None,
        json: dict[str, Any] | None = None,
    ) -> httpx2.Response:
        try:
            response = await self._http.request(
                method,
                f"{self._base}{path}",
                params=params,
                json=json,
                headers={"Authorization": f"Bearer {self._key}"},
            )
        except httpx2.TimeoutException as error:
            raise timed_out(self._base) from error
        except httpx2.HTTPError as error:
            raise connection_failed(self._base) from error
        if response.is_error and not (
            response.status_code == 400 and any(fine in response.text for fine in _FINE)
        ):
            raise from_status(response.status_code, response.text, self._key)
        return response


def _english(name: str) -> Voice | None:
    accent, gender = _ACCENTS.get(name[:1]), _GENDERS.get(name[1:2])
    if accent is None or gender is None or name[2:3] != "_":
        return None
    return Voice(id=name, name=name, accent=accent, gender=gender)
