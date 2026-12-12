# ADR 0006: M4 agent and gateway boundaries

The gateway validates context, provider output, and short-lived run-token budgets before provider calls. The Python runtime emits a stable event vocabulary, uses explicit tool allow-lists, copies only approved task fields into prompts, and recursively redacts credential-like checkpoint keys. The deterministic loop is an offline mock seam; ACP and external CLI integration remain unimplemented.
