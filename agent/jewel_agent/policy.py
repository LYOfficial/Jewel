# SPDX-License-Identifier: GPL-3.0-or-later
from collections.abc import Iterable
from dataclasses import dataclass


@dataclass(frozen=True)
class ToolPolicy:
    allowed: frozenset[str] = frozenset()
    max_calls: int = 16

    @classmethod
    def from_names(cls, names: Iterable[str], max_calls: int = 16) -> "ToolPolicy":
        return cls(frozenset(names), max_calls)

    def check(self, name: str, call_count: int = 0) -> None:
        if name not in self.allowed:
            raise PermissionError(f"tool is not allowed: {name}")
        if call_count >= self.max_calls:
            raise PermissionError("tool call budget exhausted")
