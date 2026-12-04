"""The recommendation rule and the hardware report (spec: "The hardware report"; plan Task 8; the
Task 8 ruling: `recommend` takes the GPUs with `integrated` already decided).

The rule: per GPU, the largest tier whose file plus 1.5 GB (`MARGIN_MB`) fits in its free memory,
capped at the medium tier when the GPU is integrated; the best over every GPU; and with none that
fits, "an API", the local option offering the small tier. The tiers carry no thresholds of their
own (spec, "Settled after the builder check").
"""

from collections.abc import Sequence
from pathlib import Path
from typing import cast

import pytest

from vt_api.domain.local_models import LOCAL_CHAT, MARGIN_MB, LocalChatEntry
from vt_api.domain.recommend import recommend
from vt_api.services.engines import EngineSupervisor
from vt_api.services.system import SystemService
from vt_contracts.local import ChatRecommendation, EngineStatus, GpuInfo, LocalTier

SMALL, MEDIUM, LARGE = LOCAL_CHAT


def discrete(free_mb: int, total_mb: int = 16384) -> GpuInfo:
    return GpuInfo(name="Discrete GPU", total_mb=total_mb, free_mb=free_mb, integrated=False)


def integrated(free_mb: int, total_mb: int = 23699) -> GpuInfo:
    return GpuInfo(
        name="Intel(R) Graphics (LNL)", total_mb=total_mb, free_mb=free_mb, integrated=True
    )


def local(tier: LocalTier) -> ChatRecommendation:
    return ChatRecommendation(choice="local", tier=tier)


AN_API = ChatRecommendation(choice="api", tier="small")
"""No GPU fits even the small tier: an API, with the small tier on offer."""


def fits(tier: LocalChatEntry) -> int:
    """The least free memory the tier fits in."""
    return tier.approx_mb + MARGIN_MB


def test_the_tiers_the_rule_is_checked_against() -> None:
    """The table below is written against these sizes (Global Constraints)."""
    assert [(t.tier, t.approx_mb) for t in LOCAL_CHAT] == [
        ("small", 769),
        ("medium", 2374),
        ("large", 6962),
    ]
    assert MARGIN_MB == 1536


@pytest.mark.parametrize(
    ("gpus", "expected"),
    [
        # The plan's table, with the GPUs' `integrated` already decided.
        pytest.param([discrete(8192)], local("medium"), id="discrete 8192 free"),
        pytest.param([discrete(12000)], local("large"), id="discrete 12000 free: 6962+1536 fits"),
        pytest.param([integrated(13000)], local("medium"), id="integrated 13000 free: capped"),
        pytest.param([discrete(2000)], AN_API, id="discrete 2000 free: 769+1536 does not fit"),
        pytest.param([], AN_API, id="no GPU"),
        pytest.param(
            [discrete(3000), discrete(8192)], local("medium"), id="the best of two discrete GPUs"
        ),
        # The plan's last row says ("local", "medium") for 3000 and 9000 MiB, but 6962 + 1536 =
        # 8498 fits in 9000: by the rule, the large tier.
        pytest.param([discrete(3000), discrete(9000)], local("large"), id="discrete 3000 and 9000"),
        pytest.param([discrete(8192), discrete(3000)], local("medium"), id="order does not matter"),
        # Edges: the fit test is `approx_mb + MARGIN_MB <= free_mb`.
        pytest.param([discrete(fits(SMALL))], local("small"), id="small fits exactly"),
        pytest.param([discrete(fits(SMALL) - 1)], AN_API, id="one MiB short of small"),
        pytest.param([discrete(fits(MEDIUM))], local("medium"), id="medium fits exactly"),
        pytest.param([discrete(fits(MEDIUM) - 1)], local("small"), id="one MiB short of medium"),
        pytest.param([discrete(fits(LARGE))], local("large"), id="large fits exactly"),
        pytest.param([discrete(fits(LARGE) - 1)], local("medium"), id="one MiB short of large"),
        # Integrated GPUs: the same fit test, then the cap; never raised to medium.
        pytest.param([integrated(3000)], local("small"), id="integrated with room for small only"),
        pytest.param([integrated(2000)], AN_API, id="integrated with room for nothing"),
        pytest.param(
            [integrated(64000, total_mb=65536)],
            local("medium"),
            id="integrated with lots of memory",
        ),
        # Several GPUs: the one that gives the largest tier, wherever it is.
        pytest.param([integrated(13000), discrete(12000)], local("large"), id="discrete wins"),
        pytest.param([integrated(13000), discrete(2000)], local("medium"), id="integrated wins"),
        pytest.param([discrete(1000), discrete(2000)], AN_API, id="two GPUs, neither fits"),
        # Free memory decides, not total memory.
        pytest.param([discrete(2000, total_mb=24576)], AN_API, id="a big card that is full"),
    ],
)
def test_recommend(gpus: list[GpuInfo], expected: ChatRecommendation) -> None:
    assert recommend(gpus) == expected


@pytest.mark.parametrize(
    ("tiers", "gpus", "expected"),
    [
        pytest.param((SMALL, MEDIUM), [discrete(12000)], local("medium"), id="no large on offer"),
        pytest.param((LARGE,), [discrete(8192)], AN_API, id="only large, which does not fit"),
        pytest.param(
            (LARGE,), [integrated(64000, total_mb=65536)], AN_API, id="only large, capped away"
        ),
    ],
)
def test_recommend_takes_the_tiers_it_is_given(
    tiers: Sequence[LocalChatEntry], gpus: list[GpuInfo], expected: ChatRecommendation
) -> None:
    assert recommend(gpus, tiers) == expected


def test_recommend_ignores_the_order_of_the_tiers() -> None:
    assert recommend([discrete(12000)], tuple(reversed(LOCAL_CHAT))) == local("large")


# ---------------------------------------------------------------- the report


class _Probe:
    def __init__(self, gpus: list[GpuInfo]) -> None:
        self._gpus = gpus
        self.disk_paths: list[Path] = []

    async def gpus(self) -> list[GpuInfo]:
        return list(self._gpus)

    def ram_mb(self) -> tuple[int, int]:
        return 32768, 21000

    def disk_free_mb(self, path: Path) -> int:
        self.disk_paths.append(path)
        return 120_000


class _Supervisor:
    def status(self) -> list[EngineStatus]:
        return [
            EngineStatus(engine="router", state="running"),
            EngineStatus(engine="recognition", state="failed", message="whisper could not start"),
        ]


async def test_system_report(tmp_path: Path) -> None:
    """`GET /v1/system`: the probe's GPUs, RAM and the models folder's free disk, the
    recommendation for those GPUs, and the engines' states."""
    lunar_lake = integrated(13000)
    probe = _Probe([lunar_lake])
    models_dir = tmp_path / "models"
    models_dir.mkdir()
    system = SystemService(
        probe=probe, supervisor=cast(EngineSupervisor, _Supervisor()), models_dir=models_dir
    )

    report = await system.report()

    assert report.gpus == [lunar_lake]
    assert (report.ram_total_mb, report.ram_available_mb) == (32768, 21000)
    assert report.disk_free_mb == 120_000
    assert probe.disk_paths == [models_dir]
    assert report.recommendation == local("medium")
    assert report.engines == _Supervisor().status()


async def test_system_report_without_a_gpu_recommends_an_api(tmp_path: Path) -> None:
    system = SystemService(
        probe=_Probe([]), supervisor=cast(EngineSupervisor, _Supervisor()), models_dir=tmp_path
    )

    report = await system.report()

    assert report.gpus == []
    assert report.recommendation == AN_API
