# SPDX-License-Identifier: GPL-3.0-or-later
from pathlib import Path
from typing import Any, Iterable
import json
SENSITIVE = ("key", "token", "secret", "password", "authorization")
def redact(value: Any) -> Any:
    if isinstance(value, dict): return {k: "[REDACTED]" if any(s in k.lower() for s in SENSITIVE) and not (k in {"input_tokens", "output_tokens"} and isinstance(v, int)) else redact(v) for k, v in value.items()}
    if isinstance(value, list): return [redact(v) for v in value]
    return value
def checkpoint(state: dict[str, Any]) -> dict[str, Any]: return redact(state)


def write_checkpoint(root: str | Path, state: dict[str, Any]) -> Path:
    target = Path(root)
    target.mkdir(parents=True, exist_ok=True)
    safe = checkpoint(state)
    (target / "transcript.ndjson").write_text("".join(json.dumps(item, sort_keys=True) + "\n" for item in _items(safe.get("transcript"))), encoding="utf-8")
    (target / "tools.ndjson").write_text("".join(json.dumps(item, sort_keys=True) + "\n" for item in _items(safe.get("tools"))), encoding="utf-8")
    (target / "plan.md").write_text(str(safe.get("plan", ""))[:200_000], encoding="utf-8")
    (target / "usage.json").write_text(json.dumps(safe.get("usage", {}), sort_keys=True, indent=2), encoding="utf-8")
    (target / "manifest.json").write_text(json.dumps(safe.get("manifest", {}), sort_keys=True, indent=2), encoding="utf-8")
    return target


def _items(value: Any) -> Iterable[Any]:
    if isinstance(value, list):
        return value
    return [value] if value else []
