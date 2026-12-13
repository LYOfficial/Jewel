# Security model and current hardening

## Boundaries

* Model keys are intended to be encrypted with the store master key and are
  never part of API responses or logs.
* Git and remote command boundaries use validated paths and argv arrays rather
  than shell strings.
* Agent tool policy, prompt data filtering, checkpoint redaction, host-key
  confirmation, and bubblewrap-before-Docker selection are explicit policies.
* Pull-request jobs must not receive deployment credentials; this remains an
  integration rule to enforce when the runner is implemented.
* The Compose service is non-root, has no `docker.sock`, drops capabilities,
  and uses a read-only root filesystem.
* API and Git requests can require a bearer token, request bodies are bounded,
  and responses receive baseline browser security headers.

## Threats still requiring implementation

Smart HTTP/SSH authorization, CSRF and rate limiting, persistent Run event
authorization, real SSH transport, secret scanning across job workspaces,
container/image management, proxy SSRF controls, and OAuth import isolation
are not yet implemented. They must be completed before production use.
