# Contributing to Jewel

Use Rust 1.94 or newer with `rustfmt` and Clippy, Git 2.38+, Node 26 and
Python 3.11+. Start with [architecture](docs/ARCHITECTURE.md),
[conventions](docs/CONVENTIONS.md) and the [roadmap](docs/ROADMAP.md).
Use a disposable data directory for development. Keep deployment credentials,
private repositories and local design references out of commits and fixtures.

## Local checks

Run from the repository root, in a Python virtual environment:

```sh
python -m pip install pytest ruff==0.17.7
python scripts/check-headers.py
python -m ruff check agent scripts
python -m pytest agent
npm --prefix web ci --no-audit
npm --prefix web run check:locales
npm --prefix web run build
npm --prefix web run typecheck
cargo fmt --all -- --check
cargo build --workspace --locked
cargo run --locked -p jewel-core --example run-state-machine -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
python scripts/test-agent-gateway.py
python scripts/test-backup.py
```

After changing Run transitions, omit `-- --check` to regenerate
`docs/run-state-machine.md` and review the resulting table and diagram.

The header check reads tracked Rust, Python and Web sources. Use the
`SPDX-License-Identifier: GPL-3.0-or-later` comment on the first line or
after a shebang. Next.js generates `web/next-env.d.ts` and `web/dist/`.
Include the exported assets when changing the rendered interface; Rust
embeds them at build time. Update all three message catalogs together.

## Review and acceptance

Keep changes focused and include the reason, expected behavior and test
evidence. Use real temporary SQLite and Git data for persistence changes.
For SSH, release and proxy work, run the [isolated Compose demo](docs/OPERATIONS.md#compose-quick-start)
on a disposable Linux host. Report which external services were fixtures.
Document API or operational changes and record remaining gaps in
[status](docs/STATUS.md). Check the GitHub CI and Compose workflows on the
exact commit. Dependency updates must also pass `cargo deny check`,
`cargo audit` and `npm --prefix web audit --registry=https://registry.npmjs.org --audit-level=high`.
