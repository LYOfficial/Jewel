# Jewel

Jewel is an early-stage GPL-3.0-or-later Rust project for a self-hosted forge that will combine Agent editing, review, merge, and deployment workflows.

See the [Chinese README](README.md), [roadmap](docs/ROADMAP.md), and [status](docs/STATUS.md).

The repository currently contains verified M0–M6 foundations, SQLite-backed Repository/Task/Run APIs, replayable Run events with an SSE endpoint, an embedded dashboard wired to those APIs, and a bounded Git Smart HTTP transport for bare repositories. Optional bearer-token protection is available for private deployments; complete Forge persistence, Git SSH, real SSH node control, and the full Docker Compose demo remain in progress; see [status](docs/STATUS.md).
