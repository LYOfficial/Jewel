# ADR 0006: M4 agent and gateway boundaries

The gateway validates context, provider output, and short-lived run-token budgets before provider calls. The Python runtime emits a stable event vocabulary, uses explicit tool allow-lists, copies only approved task fields into prompts, and recursively redacts credential-like checkpoint keys. The deterministic loop is an offline mock seam.

The optional [ACP v1 agent](../ACP.md) runs on the editor side. It has an explicit Run credential, isolated in-memory conversations and no workspace or tool access. It uses the existing gateway for accounting and never acts as a worker or reviewer. Dispatching third-party agents on nodes remains out of scope for this adapter.
