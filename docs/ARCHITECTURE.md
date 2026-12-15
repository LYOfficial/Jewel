# Jewel architecture

Jewel is a Rust workspace assembled into one `jewel-server` binary. SQLite in
WAL mode is the default store; the HTTP process embeds the static dashboard.

The current implementation has three explicit layers:

* `jewel-core` owns IDs, permissions, domain types, and the Run transition table.
* Boundary crates (`jewel-git`, `jewel-ssh`, `jewel-node`, `jewel-actions`,
  `jewel-gateway`, `jewel-proxy`) coordinate Git, execution, deployment,
  model access and application ingress.
* `jewel-server` owns CLI commands, HTTP and SSE routes, schedulers and static
  asset serving. `jewel-store` persists Runs, Jobs, events and audit records.

The server dispatches Agents and Jobs over SSH. Agent checkpoints use private
Git refs. A review binds both branch tips. Managed deployments require a real
merge before the scheduler delivers the release to the deployment node.

One-time imports run inside the HTTP process, independently of worker capacity.
The downloader persists bounded history pages per source, then fetches branches
and tags into a staging bare repository and compares their OIDs to the source.
Publication inserts historical records in an immediate SQLite transaction
and renames the staged directory before commit. The import marker identifies
an interrupted rename. Attribution is resolved at read time; historical PRs
do not enter the merge pool or create Runs.
