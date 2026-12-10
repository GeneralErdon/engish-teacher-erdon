"""Record `domain_llm.json`: the chat providers' rules in the Python api
(`vt_api.domain.llm`), for `services/api/tests/domain_llm.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_domain_llm.py

The sections:
- `presets`: `PROVIDERS`, every field of every preset (`model_dump(mode="json")`), in order.
- `names`: pairs of provider names and what the domain makes of the second once the first is
  registered: `casefold_equal` (`str.casefold`), and the error (`null` for none) when a provider
  named `second` is added (`on_add`) and when another provider is renamed to it (`on_rename`).
  The pairs aim at full case folding: `ß`, a final sigma, titlecase digraphs, ligatures, the
  Turkish dotted and dotless I, Cherokee (which folds to capitals), and canonical equivalents that
  folding does not join; ASCII names against non-ASCII ones, in both orders; letters new in
  Unicode 16, and letters new in Unicode 17, which Python's Unicode 16 leaves as they are.
  The Unicode 17 pairs carry `rust_follows_unicode`: a deliberate, ledgered difference. The rule
  is "names compare without regard to case", and the Rust api folds with Unicode 17's tables, so
  there they collide; Python's verdict is still the one recorded.
- `unicode_version`: the version of Python's Unicode database (`unicodedata.unidata_version`).
- `hints`: API key values and what `to_view` shows for them (`api_key_set`, `api_key_hint`), the
  same for the environment's provider and for an added one. The contract only lets printable
  ASCII keys in, but the environment's key (`VT_LLM_API_KEY`) is never checked: the multi-byte
  values show that the length and the last four are counted in code points.
- `environment_urls`: base URLs given to `environment_config` and the one it keeps.

The key values are structured, not random, and the fields avoid credential-like names, so
gitleaks has nothing to flag.
"""

import json
import unicodedata
from collections.abc import Callable
from pathlib import Path
from typing import Any

from pydantic import SecretStr

from vt_api.domain.llm import (
    PROVIDERS,
    InvalidSettingsError,
    LlmConfig,
    add_provider,
    environment_config,
    to_view,
    update_provider,
)
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, ProviderCreate, ProviderUpdate

OUTPUT = Path(__file__).with_name("domain_llm.json")

ENV_URL = "http://llm:8080/v1"
ENV_MODEL = "gemma-3-4b-it-q4"
HOME_URL = "http://localhost:8080/v1"
LAN_URL = "http://192.168.1.20:8080/v1"

# (first, second). Letters that look like ASCII ones are spelled by name.
NAME_PAIRS: list[tuple[str, str]] = [
    ("Straße", "STRASSE"),
    ("STRAẞE", "strasse"),  # the capital sharp s
    ("Straße", "STRAẞE"),
    ("ß", "s"),
    ("σίσυφος", "σίσυφοσ"),  # a final sigma and a medial one
    ("Σίσυφος", "ΣΊΣΥΦΟΣ"),
    ("ὈΔΥΣΣΕΎΣ", "ὀδυσσεύς"),
    ("İstanbul", "istanbul"),  # the dotted capital I folds to i and a combining dot
    ("İstanbul", "i\N{COMBINING DOT ABOVE}stanbul"),
    ("ISTANBUL", "\N{LATIN SMALL LETTER DOTLESS I}stanbul"),  # it folds to itself
    ("ǅemal", "ǆemal"),  # a titlecase digraph
    ("ǄEMAL", "ǅemal"),
    ("ǅemal", "d\N{LATIN SMALL LETTER Z WITH CARON}emal"),  # two letters are not the digraph
    ("Ǳ", "dz"),
    ("ﬁle", "FILE"),  # a ligature
    ("ﬃ", "FFI"),
    ("\N{KELVIN SIGN}elvin", "Kelvin"),
    ("\N{MICRO SIGN}-law", "\N{GREEK CAPITAL LETTER MU}-LAW"),
    ("\N{LATIN SMALL LETTER LONG S}tar", "STAR"),
    ("ŉ", "\N{MODIFIER LETTER APOSTROPHE}N"),
    ("և", "ԵՒ"),  # an Armenian ligature
    (
        "\N{GREEK CAPITAL LETTER ALPHA WITH PROSGEGRAMMENI}",
        "\N{GREEK CAPITAL LETTER ALPHA}\N{GREEK CAPITAL LETTER IOTA}",
    ),
    (
        "\N{GREEK SMALL LETTER IOTA WITH DIALYTIKA AND TONOS}",
        "\N{GREEK SMALL LETTER IOTA}\N{COMBINING DIAERESIS}\N{COMBINING ACUTE ACCENT}",
    ),
    ("ᏣᎳᎩ", "ꮳꮃꭹ"),  # Cherokee folds to capitals
    ("café", "cafe\N{COMBINING ACUTE ACCENT}"),  # canonically equivalent, not folded together
    ("CAFÉ", "café"),
    ("Home", "home"),
    ("Home", "Hom"),
    # An ASCII name first, then a non-ASCII one.
    ("STRASSE", "Straße"),
    ("ss", "ß"),
    ("SS", "\N{LATIN CAPITAL LETTER SHARP S}"),
    ("k", "\N{KELVIN SIGN}"),
    ("K", "\N{KELVIN SIGN}"),
    ("Kelvin", "\N{KELVIN SIGN}ELVIN"),
    ("s", "\N{LATIN SMALL LETTER LONG S}"),
    ("S", "\N{LATIN SMALL LETTER LONG S}"),
    ("FILE", "ﬁle"),
    ("st", "\N{LATIN SMALL LIGATURE ST}"),
    ("i", "\N{LATIN CAPITAL LETTER I WITH DOT ABOVE}"),
    ("I", "\N{LATIN SMALL LETTER DOTLESS I}"),
    # New in Unicode 16: Python folds them.
    ("\ua7cb", "\N{LATIN SMALL LETTER RAMS HORN}"),  # the capital rams horn
    ("\u1c89", "\u1c8a"),  # Cyrillic tje
    ("\U00010d50", "\U00010d70"),  # Garay
]

RUST_UNICODE = "17.0.0"
# New in Unicode 17: unassigned in Python's Unicode 16, so casefold leaves them alone, while the
# Rust api folds them (ledgered ruling: the newer tables follow "without regard to case" better).
UNICODE_17_PAIRS: list[tuple[str, str]] = [
    ("\ua7ce", "\ua7cf"),  # a pharyngeal voiced fricative, capital and small
    ("\ua7dd", "\N{LATIN SMALL LETTER CLOSED OMEGA}"),
    ("\U00016ea0", "\U00016ebb"),  # Beria Erfe
    ("\U0001df95", "SS"),  # Unicode 17 folds it to "ss"
]

# Built, not random: an ASCII key, then values with multi-byte characters.
HINT_VALUES: list[str] = [
    "",
    "fake" + "123",
    "k" * 7 + "wxyz",
    "k" * 8 + "wxyz",
    "sk-test-" + "0000-1111",
    "sk-test-" + "0000-1111  ",  # never stripped here
    "ключ-ключ-1",  # 11 code points, 20 bytes
    "ключ-ключ-12",
    "ñ" * 7,  # 7 code points, 14 bytes
    "🔑" * 3,  # 3 code points, 12 bytes
    "🔑" * 12,
    "cafe\N{COMBINING ACUTE ACCENT}" * 3,  # code points, not graphemes
    "👩\N{ZERO WIDTH JOINER}💻" * 4,
]

ENVIRONMENT_URLS: list[str] = [
    ENV_URL,
    ENV_URL + "/",
    ENV_URL + "///",
    "http://llm:8080//v1//",
    ENV_URL + "/ ",
    "/",
    "",
]


def _environment(api_key: str = "", base_url: str = ENV_URL) -> LlmConfig:
    return environment_config(
        kind="openai_compatible", base_url=base_url, model=ENV_MODEL, api_key=SecretStr(api_key)
    )


def _add(config: LlmConfig, provider_id: str, name: str) -> LlmConfig:
    create = ProviderCreate(name=name, kind="openai_compatible", base_url=LAN_URL)
    assert create.name == name, f"the contract changed the name {name!r}"
    return add_provider(config, create, provider_id)


def _error(change: Callable[..., object], *args: object) -> str | None:
    try:
        change(*args)
    except InvalidSettingsError as error:
        return str(error)
    return None


def _names() -> list[dict[str, Any]]:
    cases = []
    for first, second in NAME_PAIRS + UNICODE_17_PAIRS:
        config = _add(_environment(), "a", first)
        on_add = _error(_add, config, "b", second)
        other = _add(config, "b", "Placeholder")
        update = ProviderUpdate(name=second, base_url=LAN_URL)
        assert update.name == second, f"the contract changed the name {second!r}"
        on_rename = _error(update_provider, other, "b", update)
        equal = first.casefold() == second.casefold()
        expected = f"A provider named {second} already exists." if equal else None
        assert on_add == on_rename == expected, (first, second, on_add, on_rename)
        case: dict[str, Any] = {
            "first": first,
            "second": second,
            "casefold_equal": equal,
            "on_add": on_add,
            "on_rename": on_rename,
        }
        if (first, second) in UNICODE_17_PAIRS:
            assert not equal, f"Python folds {first!r} and {second!r} now: drop the difference"
            case["rust_follows_unicode"] = RUST_UNICODE
        cases.append(case)
    return cases


def _shown(config: LlmConfig, provider_id: str) -> tuple[bool, str | None]:
    [entry] = [p for p in to_view(config).providers if p.id == provider_id]
    return entry.api_key_set, entry.api_key_hint


def _hints() -> list[dict[str, Any]]:
    cases = []
    for value in HINT_VALUES:
        environment = _shown(_environment(value), ENVIRONMENT_PROVIDER_ID)
        # Unchecked, as only the environment's key can be: the contract refuses these values.
        create = ProviderCreate.model_construct(
            name="Home", kind="openai_compatible", base_url=HOME_URL, api_key=value
        )
        added = _shown(add_provider(_environment(), create, "home"), "home")
        assert environment == added, (value, environment, added)
        api_key_set, api_key_hint = environment
        cases.append({"value": value, "api_key_set": api_key_set, "api_key_hint": api_key_hint})
    return cases


def _environment_urls() -> list[dict[str, str]]:
    return [
        {
            "given": url,
            "kept": _environment(base_url=url).providers[ENVIRONMENT_PROVIDER_ID].base_url,
        }
        for url in ENVIRONMENT_URLS
    ]


def _unique(items: list[Any], section: str) -> None:
    duplicates = [item for item in items if items.count(item) > 1]
    assert not duplicates, f"{section}: duplicates {duplicates}"


def record() -> None:
    _unique(NAME_PAIRS + UNICODE_17_PAIRS, "names")
    _unique(HINT_VALUES, "hints")
    _unique(ENVIRONMENT_URLS, "environment_urls")
    golden = {
        "unicode_version": unicodedata.unidata_version,
        "presets": [info.model_dump(mode="json") for info in PROVIDERS.values()],
        "names": _names(),
        "hints": _hints(),
        "environment_urls": _environment_urls(),
    }
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(
        f"{len(golden['presets'])} presets, {len(golden['names'])} name pairs, "
        f"{len(golden['hints'])} hints, {len(golden['environment_urls'])} environment URLs"
    )


if __name__ == "__main__":
    record()
