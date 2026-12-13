# HTTP API (current)

Set `JEWEL_API_TOKEN` to require `Authorization: Bearer <token>` on `/api/*`
and `/git/*` requests. Without a token, keep the service bound to a trusted
loopback/private network.

| Method | Path | Purpose |
|---|---|---|
| GET | `/healthz` | Process health JSON |
| GET | `/readyz` | Storage-ready JSON |
| GET | `/metrics` | Prometheus text metrics |
| GET | `/api/v1/status` | Build and development status |
| POST | `/api/v1/audit` | Append a JSON audit event |
| GET | `/api/v1/repositories` | List repositories |
| POST | `/api/v1/repositories` | Create a repository record |
| GET | `/api/v1/tasks` | List Tasks |
| POST | `/api/v1/tasks` | Create a Task |
| GET | `/api/v1/pull-requests` | List persisted Pull Requests |
| POST | `/api/v1/pull-requests` | Create a Pull Request |
| GET | `/api/v1/pull-requests/{id}` | Read a Pull Request |
| GET | `/api/v1/pull-requests/{id}/reviews` | List Pull Request reviews |
| POST | `/api/v1/pull-requests/{id}/reviews` | Submit a review |
| POST | `/api/v1/pull-requests/{id}/merge` | Merge after an approving review |
| POST | `/api/v1/tasks/{task_id}/runs` | Create a persisted Run |
| GET | `/api/v1/runs` | List persisted Runs |
| GET | `/api/v1/runs/{id}` | Read a Run |
| GET | `/api/v1/runs/{id}/events` | Read the replayable Run event log |
| GET | `/api/v1/runs/{id}/events/stream` | Stream Run events as Server-Sent Events |
| POST | `/api/v1/runs/{id}/transition` | Apply a validated state transition |
| POST | `/api/v1/runs/{id}/workflow` | Apply a persisted workflow gate (`advance`, `approve`, `fail-health`, or `rollback`) |
| GET | `/git/{owner}/{repo}[.git]/info/refs?service=git-upload-pack` | Git Smart HTTP advertisement |
| POST | `/git/{owner}/{repo}[.git]/git-upload-pack` | Git Smart HTTP fetch transport |
| POST | `/git/{owner}/{repo}[.git]/git-receive-pack` | Git Smart HTTP push transport |
| GET | `/` | Embedded dashboard shell |

Full Forge CRUD and Git SSH remain reserved for the next integration
milestones. User identity, roles, CSRF protection, and audit attribution are
still pending; use `JEWEL_API_TOKEN` and a private network for development.
