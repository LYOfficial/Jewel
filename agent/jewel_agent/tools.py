# SPDX-License-Identifier: GPL-3.0-or-later
"""Constrained workspace tools used by the native Agent runtime."""
from __future__ import annotations

from pathlib import Path
import subprocess
from typing import Any


class WorkspaceTools:
    def __init__(self, root: str | Path) -> None:
        self.root = Path(root).resolve()

    def _path(self, value: str) -> Path:
        path = (self.root / value).resolve()
        if path != self.root and self.root not in path.parents:
            raise PermissionError("path escapes workspace")
        return path

    def read(self, path: str) -> str:
        return self._path(path).read_text(encoding="utf-8")

    def write(self, path: str, content: str) -> str:
        target = self._path(path)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
        return path

    def edit(self, path: str, old: str, new: str, count: int = 1) -> dict[str, Any]:
        target = self._path(path)
        content = target.read_text(encoding="utf-8")
        if content.count(old) < count:
            raise ValueError("edit target not found enough times")
        target.write_text(content.replace(old, new, count), encoding="utf-8")
        return {"path": path, "replacements": count}

    def glob(self, pattern: str) -> list[str]:
        return [str(path.relative_to(self.root)) for path in self.root.glob(pattern) if path.is_file()]

    def search(self, pattern: str) -> list[dict[str, Any]]:
        results: list[dict[str, Any]] = []
        for path in self.root.rglob("*"):
            if not path.is_file() or ".git" in path.parts:
                continue
            try:
                for line, text in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                    if pattern in text:
                        results.append({"path": str(path.relative_to(self.root)), "line": line, "text": text[:400]})
            except UnicodeDecodeError:
                continue
        return results[:1000]

    def git(self, args: list[str]) -> str:
        if not args or args[0] not in {"status", "diff", "log", "show", "branch"}:
            raise PermissionError("git subcommand is not allowed")
        result = subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True, text=True)
        return result.stdout[-100_000:]

    def as_mapping(self) -> dict[str, Any]:
        return {
            "read": self.read,
            "write": self.write,
            "edit": self.edit,
            "glob": self.glob,
            "search": self.search,
            "git": self.git,
        }
