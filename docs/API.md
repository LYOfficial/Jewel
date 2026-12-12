# HTTP API (current)

All current endpoints are unauthenticated development endpoints and must not be
exposed to an untrusted network.

| Method | Path | Purpose |
|---|---|---|
| GET | `/healthz` | Process health JSON |
| GET | `/readyz` | Storage-ready JSON |
| GET | `/metrics` | Prometheus text metrics |
| GET | `/api/v1/status` | Build and development status |
| POST | `/api/v1/audit` | Append a JSON audit event |
| GET | `/` | Embedded dashboard shell |

Authentication, Forge CRUD, Smart HTTP, SSE, Run APIs, and Git SSH are reserved
for the next integration milestones.
