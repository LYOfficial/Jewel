# SPDX-License-Identifier: GPL-3.0-or-later
"""Constrained workspace tools used by the native Agent runtime."""
from __future__ import annotations

import hashlib
import os
from pathlib import Path, PurePosixPath
import subprocess
from typing import Any


# Both the model schema and the executor use these fixed, read-only views.
GIT_VIEWS = {
    'status': ('status', '--short'),
    'diff': ('diff', '--no-ext-diff', '--stat'),
    'log': ('log', '-20', '--oneline'),
    'show': ('show', '--no-patch', '--oneline'),
    'branch': ('branch', '--list'),
}


class WorkspaceTools:
    def __init__(self, root: str | Path) -> None:
        self.root = Path(root).resolve()

    @staticmethod
    def _restricted(name: str) -> bool:
        name = name.casefold().rstrip(' .')
        return (name in {'.git', '.ssh', '.aws', '.gnupg', '.netrc', '.npmrc', '.pypirc', '.docker',
                         'id_rsa', 'id_ed25519', 'credentials', 'credentials.json'}
                or name.startswith('.env') or name.endswith(('.key', '.pem', '.p12', '.pfx')))

    def _path(self, value: str, *, writable: bool = False) -> Path:
        if not value or any(c in value for c in ('\\', ':', '\0')):
            raise PermissionError('invalid workspace path')
        path = self.root
        for name in value.split('/'):
            if name in {'', '.', '..'} or self._restricted(name) or name != name.rstrip(' .'):
                raise PermissionError('restricted workspace path')
            if writable and name.casefold() in {'.jewel', '.github', '.gitlab-ci.yml', '.gitmodules', '.gitattributes'}:
                raise PermissionError('protected configuration')
            path /= name
            if path.is_symlink() or path.resolve() != path:
                raise PermissionError('workspace link denied')
        if path.exists() and (not path.is_file() or path.stat().st_nlink != 1):
            raise PermissionError('expected a regular workspace file')
        return path

    def read(self, path: str) -> str:
        target = self._path(path)
        if target.stat().st_size > 128 * 1024:
            raise ValueError('file too large')
        return target.read_text(encoding="utf-8")

    def write(self, path: str, content: str) -> str:
        target = self._path(path, writable=True)
        if len(content.encode()) > 128 * 1024 or '\0' in content:
            raise ValueError('expected bounded text')
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
        return path

    def edit(self, path: str, old: str, new: str, count: int = 1) -> dict[str, Any]:
        self._path(path, writable=True)
        content = self.read(path)
        if not old or count < 1 or content.count(old) < count:
            raise ValueError("edit target not found enough times")
        if len(content) + (len(new) - len(old)) * count > 128 * 1024:
            raise ValueError('edit too large')
        self.write(path, content.replace(old, new, count))
        # Bind the receipt to the text actually read back from this role's worktree.
        digest = hashlib.sha256(self.read(path).encode()).hexdigest()
        return {"path": path, "replacements": count, "sha256": digest}

    def _files(self):
        for root, dirs, files in os.walk(self.root, followlinks=False):
            dirs[:] = sorted(d for d in dirs if not self._restricted(d) and not (Path(root) / d).is_symlink())
            for name in sorted(files):
                relative = (Path(root) / name).relative_to(self.root).as_posix()
                try:
                    self._path(relative)
                except (OSError, RuntimeError):
                    continue
                yield relative

    def glob(self, pattern: str) -> list[str]:
        if not pattern or pattern.startswith('/') or '..' in pattern.split('/'):
            raise PermissionError('invalid glob pattern')
        results = []
        for path in self._files():
            if PurePosixPath(path).match(pattern) or (pattern.startswith('**/') and PurePosixPath(path).match(pattern[3:])):
                results.append(path)
                if len(results) >= 1000:
                    break
        return results

    def search(self, pattern: str) -> list[dict[str, Any]]:
        results: list[dict[str, Any]] = []
        for path in self._files():
            try:
                for line, text in enumerate(self.read(path).splitlines(), 1):
                    if pattern in text:
                        results.append({"path": path, "line": line, "text": text[:400]})
                        if len(results) >= 256:
                            return results
            except (OSError, ValueError):
                continue
        return results

    def git(self, args: list[str]) -> str:
        if not isinstance(args, list) or not args or not isinstance(args[0], str):
            raise PermissionError("git subcommand is not allowed")
        view = GIT_VIEWS.get(args[0])
        # Accept the exact expanded spelling too, but never forward model flags.
        if not view or (len(args) != 1 and tuple(args) != view):
            raise PermissionError("git subcommand is not allowed")
        result = subprocess.run(["git", "--no-pager", *view], cwd=self.root, check=True,
                                capture_output=True, text=True, timeout=10)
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
