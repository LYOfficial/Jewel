# SPDX-License-Identifier: GPL-3.0-or-later
from collections.abc import Mapping
from typing import Any

ALLOWED_FIELDS = frozenset({"task", "repo", "branch", "files", "constraints"})


def prompt_data(source: Mapping[str, Any], max_text: int = 16_000) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key in ALLOWED_FIELDS:
        value = source.get(key)
        if isinstance(value, str):
            result[key] = value[:max_text]
        elif key == "files" and isinstance(value, list):
            result[key] = [str(x)[:max_text] for x in value[:256]]
        elif isinstance(value, (int, float, bool)):
            result[key] = value
    return result
