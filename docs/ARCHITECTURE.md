# Jewel architecture

Jewel is a Rust workspace assembled into one `jewel-server` binary. SQLite in
WAL mode is the default store; the HTTP process embeds the static dashboard.

The current implementation has three explicit layers:

* `jewel-core` owns IDs, permissions, domain types, and the Run transition table.
* Boundary crates (`jewel-git`, `jewel-ssh`, `jewel-node`, `jewel-actions`,
  `jewel-gateway`) validate data before future transports are attached.
* `jewel-server` owns CLI commands, HTTP health/status/metrics/audit routes, and
  static asset serving.

`jewel-orchestrator` is transport-independent and tested offline. It currently
does not persist Runs or expose them through REST/SSE. Those are the next
integration boundary before claiming the end-to-end product workflow.
