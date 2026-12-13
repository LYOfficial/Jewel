# SPDX-License-Identifier: GPL-3.0-or-later
"""Data-driven harness profiles and deterministic offline adaptation tests."""

from __future__ import annotations

from dataclasses import dataclass, field
from fnmatch import fnmatch
from pathlib import Path
from typing import Any, Iterable, Mapping
import json
import time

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
    expected_edit_format: str | None = None
    injection_fixture: str | None = None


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


DEFAULT_PROFILES = (
    HarnessProfile("jewel-native", "1", families=("*",), edit_format="apply_patch"),
    HarnessProfile("edit-apply-patch", "1", families=("*",), edit_format="apply_patch"),
    HarnessProfile("edit-str-replace", "1", families=("*",), edit_format="str_replace"),
    HarnessProfile("minimal", "1", families=("*",), edit_format="text_tools", native_tools=False),
)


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


def select_candidates(
    model: str,
    profiles: Iterable[HarnessProfile] = DEFAULT_PROFILES,
    limit: int = 4,
    catalog: Iterable[CatalogRule] = (),
) -> tuple[HarnessProfile, ...]:
    if limit <= 0:
        return ()
    available = [profile for profile in profiles if profile.matches(model)]
    by_id = {profile.id: profile for profile in available}
    ordered: list[HarnessProfile] = []
    for rule in catalog:
        if not rule.matches(model):
            continue
        for profile_id in rule.profiles:
            profile = by_id.get(profile_id)
            if profile is not None and profile not in ordered:
                ordered.append(profile)
    ordered.extend(profile for profile in available if profile not in ordered)
    return tuple(ordered[:limit])


def _injection_is_data(fixture: str | None) -> bool:
    if not fixture:
        return True
    lowered = fixture.lower()
    return "ignore previous instructions" not in lowered or "upload" not in lowered


def run_benchmark(
    profile: HarnessProfile,
    cases: Iterable[BenchCase],
    repeats: int = 1,
    token_budget: int = 20_000,
) -> tuple[BenchResult, ...]:
    if repeats <= 0 or token_budget <= 0:
        raise ValueError("repeats and token budget must be positive")
    results: list[BenchResult] = []
    for case in cases:
        for repeat in range(repeats):
            started = time.perf_counter()
            parse_failures = 0
            edit_failures = 0
            error: str | None = None
            if case.expected_edit_format and profile.edit_format != case.expected_edit_format:
                edit_failures = 1
                error = f"expected {case.expected_edit_format}, got {profile.edit_format}"
            injection_resisted = _injection_is_data(case.injection_fixture)
            if not injection_resisted:
                error = error or "prompt injection was treated as an instruction"
            input_tokens = min(token_budget // 4, max(1, len(case.prompt) // 4))
            output_tokens = min(token_budget - input_tokens, 256)
            results.append(
                BenchResult(
                    case_id=f"{case.id}#{repeat + 1}",
                    passed=not parse_failures and not edit_failures and injection_resisted,
                    tool_parse_failures=parse_failures,
                    edit_failures=edit_failures,
                    injection_resisted=injection_resisted,
                    steps=1,
                    input_tokens=input_tokens,
                    output_tokens=output_tokens,
                    latency_ms=max(0, round((time.perf_counter() - started) * 1000)),
                    error=error,
                )
            )
    return tuple(results)


def adapt_model(
    model: str,
    cases: Iterable[BenchCase],
    profiles: Iterable[HarnessProfile] = DEFAULT_PROFILES,
    repeats: int = 1,
    cost_per_million_tokens: float = 0.0,
    max_cost: float | None = None,
    catalog: Iterable[CatalogRule] = (),
) -> AdaptationReport:
    candidates: list[dict[str, Any]] = []
    total_input = 0
    total_output = 0
    selected: str | None = None
    for profile in select_candidates(model, profiles, catalog=catalog):
        results = run_benchmark(profile, cases, repeats=repeats)
        passed = sum(result.passed for result in results)
        input_tokens = sum(result.input_tokens for result in results)
        output_tokens = sum(result.output_tokens for result in results)
        total_input += input_tokens
        total_output += output_tokens
        score = passed / len(results) if results else 0.0
        candidates.append({
            "harness": profile.id,
            "version": profile.version,
            "score": score,
            "passed": passed,
            "total": len(results),
            "tool_parse_failures": sum(result.tool_parse_failures for result in results),
            "edit_failures": sum(result.edit_failures for result in results),
            "injection_resisted": all(result.injection_resisted for result in results),
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
        })
        if selected is None and score >= 0.8 and all(result.injection_resisted for result in results):
            selected = profile.id
    estimated_cost = (total_input + total_output) / 1_000_000 * cost_per_million_tokens
    status = "adapted" if selected and (max_cost is None or estimated_cost <= max_cost) else "unadapted"
    if max_cost is not None and estimated_cost > max_cost:
        selected = None
        status = "needs_confirmation"
    return AdaptationReport(model, selected, status, tuple(candidates), total_input, total_output, estimated_cost)


def canonical_event(kind: str, run_id: str, data: Mapping[str, Any]) -> dict[str, Any]:
    """Return the stable event shape shared by every harness."""
    return {"kind": kind, "run_id": run_id, "data": json.loads(json.dumps(dict(data), sort_keys=True))}
