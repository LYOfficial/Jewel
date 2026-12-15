# Jewel

Jewel is an early-stage GPL-3.0-or-later Rust project for a self-hosted forge that will combine Agent editing, review, merge, and deployment workflows.

See the [Chinese README](README.md), [roadmap](docs/ROADMAP.md), and [status](docs/STATUS.md).

The web interface is built with Next.js, React, TypeScript, and Tailwind CSS. It is statically exported during the Docker build and embedded in the Rust binary. Sign in with the bootstrap administrator account and change its password before managing infrastructure.

The [Compose demo](scripts/e2e-demo.sh) exercises Git Smart HTTP, SSH workers, Agent review and rework, tested merges, deployment and rollback, Harness evaluation, Docker management and HTTPS forwarding through an enrolled deployment node. It uses a scripted model and Pebble. Git over SSH and the OAuth repository migration scenario are still pending. See [operations](docs/OPERATIONS.md) for prerequisites.
