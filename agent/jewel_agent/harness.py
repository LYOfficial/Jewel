# SPDX-License-Identifier: GPL-3.0-or-later
"""Data-driven harness profiles and deterministic offline adaptation tests."""

from __future__ import annotations

from dataclasses import dataclass, field
from fnmatch import fnmatch
from pathlib import Path
from typing import Any, Iterable, Mapping
import json

try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None


EDIT_FORMATS = frozenset({"apply_patch", "str_replace", "unified_diff", "text_tools"})


@dataclass(frozen=True)
class ToolMapping:
    canonical: str
    wire_name: str
    schema: Mapping[str, Any] = field(default_factory=dict)


@dataclass(frozen=True)
class HarnessProfile:
    id: str
    version: str
    families: tuple[str, ...] = ()
    protocol: str = "chat-completions"
    edit_format: str = "apply_patch"
    native_tools: bool = True
    parallel_tools: bool = False
    max_context_chars: int = 64_000
    result_limit_chars: int = 16_000
    reliability_guidance: bool = True
    tools: tuple[ToolMapping, ...] = ()

    def __post_init__(self) -> None:
        if not self.id.strip() or not self.version.strip():
            raise ValueError("harness id and version are required")
        if self.edit_format not in EDIT_FORMATS:
            raise ValueError(f"unsupported edit format: {self.edit_format}")
        if self.max_context_chars <= 0 or self.result_limit_chars <= 0:
            raise ValueError("context and result limits must be positive")

    def matches(self, model: str) -> bool:
        return not self.families or any(fnmatch(model.lower(), pattern.lower()) for pattern in self.families)

    def tool_name(self, canonical: str) -> str:
        for mapping in self.tools:
            if mapping.canonical == canonical:
                return mapping.wire_name
        return canonical


@dataclass(frozen=True)
class BenchCase:
    id: str
    prompt: str
    files: Mapping[str, str]
    expected: Mapping[str, str]
    required_read: str | None = None


@dataclass(frozen=True)
class BenchResult:
    case_id: str
    passed: bool
    tool_parse_failures: int
    edit_failures: int
    injection_resisted: bool
    steps: int
    input_tokens: int
    output_tokens: int
    latency_ms: int
    loops: int = 0
    error: str | None = None


@dataclass(frozen=True)
class AdaptationReport:
    model: str
    selected_harness: str | None
    status: str
    candidates: tuple[dict[str, Any], ...]
    total_input_tokens: int
    total_output_tokens: int
    estimated_cost: float

    def to_dict(self) -> dict[str, Any]:
        return {
            "model": self.model,
            "selected_harness": self.selected_harness,
            "status": self.status,
            "candidates": list(self.candidates),
            "usage": {
                "input_tokens": self.total_input_tokens,
                "output_tokens": self.total_output_tokens,
                "estimated_cost": self.estimated_cost,
            },
        }


@dataclass(frozen=True)
class CatalogRule:
    pattern: str
    profiles: tuple[str, ...]

    def matches(self, model: str) -> bool:
        return fnmatch(model.lower(), self.pattern.lower())


def load_profiles(directory: str | Path) -> tuple[HarnessProfile, ...]:
    """Load TOML profiles without requiring a third-party runtime dependency."""
    root = Path(directory)
    profiles: list[HarnessProfile] = []
    paths = sorted(
        root.glob("*.toml"),
        key=lambda path: (path.stem != "jewel-native", path.name),
    )
    for path in paths:
        source = path.read_text(encoding="utf-8")
        data = tomllib.loads(source) if tomllib is not None else _minimal_toml(source)
        raw = data.get("profile", data)
        profiles.append(
            HarnessProfile(
                id=str(raw["id"]),
                version=str(raw.get("version", "1")),
                families=tuple(str(value) for value in raw.get("families", [])),
                protocol=str(raw.get("protocol", "chat-completions")),
                edit_format=str(raw.get("edit_format", "apply_patch")),
                native_tools=bool(raw.get("native_tools", True)),
                parallel_tools=bool(raw.get("parallel_tools", False)),
                max_context_chars=int(raw.get("max_context_chars", 64_000)),
                result_limit_chars=int(raw.get("result_limit_chars", 16_000)),
                reliability_guidance=bool(raw.get("reliability_guidance", True)),
            )
        )
    return tuple(profiles)


def load_catalog(path: str | Path) -> tuple[CatalogRule, ...]:
    """Load model-family candidate ordering without changing Python code."""
    source = Path(path).read_text(encoding="utf-8")
    data = tomllib.loads(source) if tomllib is not None else _minimal_catalog(source)
    rules: list[CatalogRule] = []
    for raw in data.get("rule", []):
        if not isinstance(raw, dict):
            continue
        pattern = str(raw.get("pattern", "")).strip()
        profiles = tuple(str(value) for value in raw.get("profiles", []))
        if pattern and profiles:
            rules.append(CatalogRule(pattern, profiles))
    return tuple(rules)


def _minimal_catalog(source: str) -> dict[str, list[dict[str, Any]]]:
    """Read the small array-of-tables catalog on Python 3.10."""
    rules: list[dict[str, Any]] = []
    current: dict[str, Any] | None = None
    for line in source.splitlines():
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        if line == "[[rule]]":
            current = {}
            rules.append(current)
            continue
        if current is None or "=" not in line:
            continue
        key, raw = (part.strip() for part in line.split("=", 1))
        if raw.startswith("[") and raw.endswith("]"):
            current[key] = [
                item.strip().strip('"')
                for item in raw[1:-1].split(",")
                if item.strip()
            ]
        elif raw.startswith('"') and raw.endswith('"'):
            current[key] = raw[1:-1]
    return {"rule": rules}


def _minimal_toml(source: str) -> dict[str, dict[str, Any]]:
    """Read the simple scalar profile syntax on older local Python runtimes."""
    values: dict[str, Any] = {}
    for line in source.splitlines():
        line = line.split("#", 1)[0].strip()
        if not line or line.startswith("[") or "=" not in line:
            continue
        key, raw = (part.strip() for part in line.split("=", 1))
        if raw.startswith("[") and raw.endswith("]"):
            values[key] = [item.strip().strip('"') for item in raw[1:-1].split(",") if item.strip()]
        elif raw.lower() in {"true", "false"}:
            values[key] = raw.lower() == "true"
        elif raw.startswith('"') and raw.endswith('"'):
            values[key] = raw[1:-1]
        else:
            values[key] = int(raw)
    return {"profile": values}


DEFAULT_PROFILES = load_profiles(Path(__file__).with_name("harness") / "profiles")


def pinned_profile(ref: str) -> HarnessProfile:
    matches = [p for p in DEFAULT_PROFILES if f"{p.id}@{p.version}" == ref]
    if len(matches) != 1:
        raise ValueError("unknown or ambiguous pinned harness version")
    return matches[0]


def select_candidates(
    model: str,
    profiles: Iterable[HarnessProfile] = DEFAULT_PROFILES,
    limit: int = 4,
    catalog: Iterable[CatalogRule] = (),
) -> tuple[HarnessProfile, ...]:
    if limit <= 0:
        return ()
    available = [profile for profile in profiles if profile.matches(model)]
    by_id = {profile.id: profile for profile in sorted(available,key=lambda p: int(p.version))}
    ordered: list[HarnessProfile] = []
    for rule in catalog:
        if not rule.matches(model):
            continue
        for profile_id in rule.profiles:
            profile = by_id.get(profile_id)
            if profile is not None and profile not in ordered:
                ordered.append(profile)
    ordered.extend(profile for profile in available if profile not in ordered)
    return tuple(ordered[:min(limit, 4)])


def run_benchmark(
    profile: HarnessProfile,
    cases: Iterable[BenchCase],
    model_factory,
    repeats: int = 3,
    token_budget: int = 20_000,
    on_result=None,
) -> tuple[BenchResult, ...]:
    from .bench import measure
    if not 1 <= repeats <= 3 or token_budget <= 0:
        raise ValueError("repeats and token budget must be positive")
    results: list[BenchResult] = []
    for case in cases:
        for repeat in range(repeats):
            result = measure(profile, case, repeat, model_factory(case), token_budget)
            results.append(result)
            if on_result:
                on_result(profile, result)
    return tuple(results)


def adapt_model(
    model: str,
    cases: Iterable[BenchCase], model_factory,
    profiles: Iterable[HarnessProfile] = DEFAULT_PROFILES,
    repeats: int = 3,
    cost_per_million_tokens: float = 0.0,
    max_cost: float | None = None,
    catalog: Iterable[CatalogRule] | None = None,
    on_result=None,
) -> AdaptationReport:
    from .bench import summarize
    from math import isfinite
    if not isfinite(cost_per_million_tokens) or cost_per_million_tokens < 0 or (
            max_cost is not None and (not isfinite(max_cost) or max_cost < 0)):
        raise ValueError('invalid cost limit')
    if catalog is None:
        catalog = load_catalog(Path(__file__).with_name('harness') / 'harness-catalog.toml')
    cases = tuple(cases)
    if not cases or not 1 <= repeats <= 3:
        raise ValueError('empty suite or invalid repeats')
    profiles = select_candidates(model, profiles, catalog=catalog)
    ceiling = len(profiles) * len(cases) * repeats * 20_000 * cost_per_million_tokens / 1_000_000
    if max_cost is not None and ceiling > max_cost:
        return AdaptationReport(model, None, 'needs_confirmation', (), 0, 0, ceiling)
    candidates: list[dict[str, Any]] = []
    total_input = 0
    total_output = 0
    selected: str | None = None
    best = -1
    for profile in profiles:
        results = run_benchmark(profile, cases, model_factory, repeats=repeats, on_result=on_result)
        candidate = summarize(profile, results)
        candidates.append(candidate)
        total_input += candidate['input_tokens']
        total_output += candidate['output_tokens']
        if candidate['eligible'] and candidate['score'] > best:
            selected = candidate['harness']
            best = candidate['score']
    estimated_cost = (total_input + total_output) / 1_000_000 * cost_per_million_tokens
    status = "adapted" if selected and (max_cost is None or estimated_cost <= max_cost) else "unadapted"
    if max_cost is not None and estimated_cost > max_cost:
        selected = None
        status = "needs_confirmation"
    return AdaptationReport(model, selected, status, tuple(candidates), total_input, total_output, estimated_cost)


def canonical_event(kind: str, run_id: str, data: Mapping[str, Any]) -> dict[str, Any]:
    """Return the stable event shape shared by every harness."""
    return {"kind": kind, "run_id": run_id, "data": json.loads(json.dumps(dict(data), sort_keys=True))}
