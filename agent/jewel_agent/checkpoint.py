# SPDX-License-Identifier: GPL-3.0-or-later
from typing import Any
SENSITIVE = ("key", "token", "secret", "password", "authorization")
def redact(value: Any) -> Any:
    if isinstance(value, dict): return {k: "[REDACTED]" if any(s in k.lower() for s in SENSITIVE) else redact(v) for k, v in value.items()}
    if isinstance(value, list): return [redact(v) for v in value]
    return value
def checkpoint(state: dict[str, Any]) -> dict[str, Any]: return redact(state)
