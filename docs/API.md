# HTTP API (current)

`/api/*` and `/git/*` require authentication even when `JEWEL_API_TOKEN` is
unset. Use `Authorization: Bearer <session>` after `POST /api/v1/auth/login`
and the initial password change. `GET /api/v1/auth/status`, password login,
OAuth provider listing and the OAuth login handshake are public.
`JEWEL_API_TOKEN` enables a separate automation credential. PR decisions require
a human session. Job credentials are limited to their repository's Git fetches;
gateway credentials apply only to the model chat endpoint for the bound Run.

### OpenAPI

Export the OpenAPI 3.1 JSON for the installed binary without starting a server,
loading the server configuration or opening its data directory:

```sh
jewel-server openapi > jewel-forge.json
```

`GET /api/v1/openapi.json` serves the same document from a running instance.
Use a Bearer session after the initial password change or the configured
automation token. The document is identical across roles. Access to the
document does not grant access to the operations it describes.

The Forge subset covers instance status, dashboard bootstrap, inbox and read receipts, group Run children,
child patches and edit snapshots,
deployment lists, detail, manual plans and execution, managed release previews,
bindings, decisions, inspections and proxy administration,
password sessions, GitHub and Gitee OAuth login, linking and client configuration, repository imports, identities, organization and
repository membership, visibility, Git keys and tokens, the personal SSH vault,
server listing, SSH identity discovery, registration, settings, permissions,
probes and history, node installation and updates, managed key rotation,
offboarding, control-plane storage, the Docker action envelope, code browsing and
editing, branches, tags, issues, pull requests, reviews, path approvals,
merge, webhooks, repository model selection, capability probes, tasks, Run details and versioned state controls,
agent dispatch, manual and `jewel.run` workflow previews, manual launches, workflow values,
post-merge grant preview and revocation, UTC timers and push checks, direct workflow
submission, full and paginated Run jobs, job details, manual execution,
cancellation, single and group retries, Run events and Job logs (JSON and SSE), artifact lists and transfers,
client audit submission and audit search, gateway spending limits, credential issuance and revocation, model chat (JSON and SSE), and instance and model usage reports.
The handlers and document share route registrations. Git transport, health and
metrics are described separately below.

### HTTP errors

Jewel returns `application/json` and `Cache-Control: private, no-store` for
4xx and 5xx responses under `/api/v1/`. For example, a missing session on a
protected route returns HTTP 401 with `WWW-Authenticate: Bearer` and:

```json
{
  "code": "authentication_required",
  "message": "authentication required",
  "details": { "http_status": 401 },
  "error": "authentication required"
}
```

An unregistered GET or HEAD path under `/api/v1/` returns 404 (`not_found`)
even without credentials. A matching protected route still requires authentication
before Jewel looks up a resource by ID.

Use the HTTP status and `code` for control flow. `message` is a diagnostic,
and `error` retains the compatibility string used by older clients. Reject
receipts whose `details.http_status` disagrees with the response. An unknown
code can be handled by status. The OpenAPI `default` response uses the same
`ApiError` schema as explicit error statuses. Request decoding failures use
categories such as `invalid_fields` rather than echoing submitted values.
Endpoint-specific fields stay at the top level: for example an authorized
editing conflict may include `current_head` and `items`, and a merge conflict
may include `paths`. Treat these snapshots as private repository data.

Check the content type before decoding: an intermediary can generate its own
error page. A timeout or missing write receipt does not prove the write failed;
read back the resource before retrying. This format does not apply to errors
inside an already opened SSE stream or the final inner receipt of an HTTP 202
node transfer. HEAD responses have no body.

After `cargo build --workspace --locked`, run `uv run --no-project --with
openapi-spec-validator==0.8.5 --with paramiko==5.1.0 python scripts/test-openapi.py` to validate the
document, exercise the 201 local operations and check denial paths for 23 remote
operations. The workers KVM job exercises `prepare-worker` against a fresh
Debian guest. For the other 22 remote operations, install
`jsonschema==4.26.0` for Python 3 and run `JEWEL_E2E_OPENAPI=1 bash scripts/e2e-demo.sh`
on a Linux Compose host. CI runs both suites. The Compose checks use the live
document from the same instance as the SSH and Docker operations. They validate
both direct and streamed receipts, including a rejected second installation.

`key-rotation`, `revoke`, `install-node`, `node-update`, `prepare-worker` and `docker` accept up to
4096 bytes of JSON each. `probe` requires no body. For installation and update
apply, `X-Jewel-Node-Receipt: 1` requests HTTP 202 after admission. Read through
the leading whitespace to the final `{status,body}`. Only an inner status of 200
with a probe receipt indicates success. Check the installed digest if disconnected.

### Prepare a worker

`POST /api/v1/servers/{id}/prepare-worker` takes exactly `{"confirm":true}`
from a human superadmin session. The server must be a ready, pinned, managed
worker or trusted worker with a stored probe, no eligible dispatch path, no
active job or reserved slot and no concurrent maintenance. The installed node
must match the bundled Linux executable for that architecture. On 409
`worker_prepare_update`, check the node digests and apply the update first.

Use `X-Jewel-Node-Receipt: 1` for the same 202 stream described above.
A final 200 carries a fresh `ProbeReceipt`. Check integer `node.job_sandbox`
and `node.job_deadline` for 1; trusted jobs also require `node.job_env_pipe`
equal to 1. Check `node.agent_sandbox` separately for ordinary coding workers.
The controller probes after a package failure too. Read back the probe and
`server.prepare_worker` audit after an interrupted response before deciding
whether to retry. See [host prerequisites](OPERATIONS.md#prepare-a-worker).

### OAuth sessions and revisions

For GitHub and Gitee, start (4 KiB) and finish (16 KiB) use the same intent:
omit Authorization throughout login or registration, or use the same human session throughout
linking or import authorization. Store `browser` only in the initiating tab. A flow expires after ten
minutes; the matching callback consumes it before the code exchange. Changing
application credentials invalidates pending flows. Unlinking or replacing a link
also invalidates its pending link flows. Login uses the stable provider ID and
requires an existing linked human account with the initial password changed.
Login, invited registration and linking request no repository scope. Successful OAuth responses are `private, no-store`.

`register` is a separate anonymous intent. The optional `registration` list names
enabled providers with unexpired local invitation settings. A provider may still
appear after a user has completed registration. No names, IDs or invitation counts
are returned. Start returns 404 without a configured, unexpired invitation for the
provider. Finish checks the provider's authenticated numeric ID and the expiry
again. An absent or expired match returns 403 (`oauth_invitation_required`);
an unavailable local name, existing binding or completed invitation returns 409
(`oauth_registration_conflict`). Only the server selects the local username.
Use the returned token for `auth/me`, `auth/change-password` or `auth/logout`.
Keep the assigned username when setting the password. On interruption, check
the current session first. An unfinished registration can resume through a fresh
authorization for the same invited identity while the invitation remains valid.
After setting the password, use `login`. Unlinking never resets consumption.

Read the provider's `revision` from the appropriate settings or identity list
and send it as `expected_revision` for configuration or unlinking. This is
required even for the first enable. A stale revision returns 409, including
after disable/re-enable or unlink/relink. If the response is lost, read the
current settings or links before deciding whether to submit another change.
Never replay an authorization code.

### Repository import jobs

For one-time OAuth access, link the provider first. Start a separate flow with
`{provider,intent:"import",history:false}` for code only or `history:true` for
discussions too. GitHub requires `repo read:org` in either case: **`repo` permits
private repository writes** even though Jewel only reads the source. Gitee
requires `user_info projects groups` plus `pull_requests issues notes` for
discussions. Missing or mismatched import scopes fail closed. Prefer a
fine-grained read-only PAT when available.

`finish` returns `{token:null,authorization:{id,provider,external_id,history,expires}}`.
`expires` is Unix time in seconds. A grant is valid for 15 minutes in the original
session. A new grant for the same session and provider replaces the unused one.
Use `{provider,grant:id}` instead of `{provider,pat}` at each step; never send both.
The confirmation binds the grant ID. Concurrent operations on one grant return
409. A code-only grant cannot request discussions. Submission atomically moves
the encrypted credential to a single job; the session can no longer use it.
Gitee credentials with refresh tokens rotate near expiry or on the first API
401, subject to the same provider account, scopes, client and live ownership.
Unlinking, disabling or replacing the client invalidates access. Job completion
or cancellation deletes the job credential. Local removal does not revoke the
provider's app authorization.

Use a human session. Discovery accepts up to 16 KiB of JSON, preview and
submission up to 64 KiB each. If using a PAT instead of OAuth, send it
only in the body (8–4096 visible ASCII characters). Select 1–20 distinct sources. Preview is not a
reservation. Verify the ordered mappings, skips, default branches, history
selection and private visibility before submitting the same request with the
returned `confirmation`. Verify that the 202 receipt echoes this digest. On
409, preview again. On an uncertain result, inspect the job list and reports
before starting another import; the digest is not an idempotency key.

For a failed item with `retry.job_id:null`, set `retry_item` to `item.id`
on **both** preview and submission. Send one selection with the original
`source_url` as `source`, `target_owner` as `owner`, `target_name` as `name`,
`history` from `retry`, and `collision:"fail"`. Use fresh access for the
same provider account. Review the new branch and size, and explicitly consent
to copying a read-only source. The digest binds the failed item and new plan.
Unknown or foreign items return 404; a changed identity, changed mapping or
consumed item returns 409. An occupied destination or missing read-only
consent returns 400. Loss of destination access returns 403. Only one new
job can link to an item. Re-read the
original report before acting on a 409 or interrupted response; follow the
linked job for any subsequent attempts. Jobs missing a source account record
have no retry option.

The server rechecks the initiating session and destination permissions after
provider access and inside the queue transaction. Accepted jobs run independently
of the browser session. Only the submitting account can read or cancel them;
another account receives 404, including a superadmin. Successful responses use
`private, no-store`. Each SSE event contains the current job record plus
`sequence`, matching the event ID. Numbering starts at one or just above a
nonempty `Last-Event-ID` (0 through 9007199254740990). Reconnection returns
the latest snapshot, not missed intermediate states. A revoked session loses
the stream. Read the final report after cancellation or a terminal snapshot.
When parallel imports are enabled, multiple items can be `running`. The
job's `cursor` tracks the latest update from any item. Read `items` in the
report for per-repository states in request order, regardless of finish order.

### Repository webhooks

Use a human superadmin session. The base path is
`/api/v1/repositories/{id}/webhooks` with the repository ID, not its name.
Requests are limited to 4096 bytes. An automation or Git token cannot manage
subscriptions.

- `POST` with `{"url":"https://receiver.example.org/jewel","events":["push","pr","review","run","deploy"]}`
  returns 201 `{id,secret}`. Choose a nonempty subset without duplicates.
  The canonical HTTPS URL must use a DNS hostname, no explicit port, credentials,
  query or fragment, and at most 1024 ASCII bytes. Save the secret immediately.
  Creation does not contact the destination. Missing master key: 503.
- `GET` returns `{items:[{id,host,events,paused,dropped,created_at,pending,recent}]}`.
  The newest 20 deliveries per hook have `id,event,created_at,state,attempts,status,error`.
  State is `pending`, `delivered` or `failed`. Neither path nor secret is returned.
- `GET /{hook}/deliveries` returns `{hook_id,failed,items,next_before?}` with
  up to 20 retained deliveries in descending enqueue order. Items have the
  same seven fields as `recent`. Use `?state=failed` for terminal failures
  only (`failed:true`); omit `state` for all deliveries (`failed:false`).
  If present, pass `next_before` as `before` with the same filter, for example
  `?state=failed&before=79ef7fff3b0a4ec8a85cffa8ff8165ac`. The cursor is the
  last row's delivery ID (32 lowercase hex digits), excluded from the next page.
  Invalid, unknown or repeated parameters return 400. An unavailable hook,
  wrong repository, trimmed cursor or cursor outside the selection returns 404.
  Each page rechecks the human administrator session and reads a single SQLite
  snapshot. New deliveries do not shift the boundary. State and retention can
  change between pages; restart from the newest page to see new failures.
  Both GET responses use `Cache-Control: private, no-store`. Reading history
  never sends a callback or returns a payload, destination path or signing key.
- `POST /{hook}` with `{"action":"test"}` queues a signed `ping`; `resume`
  enables future deliveries after restore; `remove` cancels queued work and
  deletes history. Success: 204. A pending ping, full queue, subscription
  limit or incompatible state returns 409 `webhook_conflict`. To change a URL,
  event set or key, replace the subscription.

Jewel sends an HTTPS JSON POST with `id`, `repository_id`, `created_at` (UTC),
`event` and `data`. Verify `X-Jewel-Signature-256` against the **raw body**
using the literal 64-character secret, without hex decoding it. For example:

```python
import hmac
import json

def verify(secret, headers, raw_body):
    digest = hmac.digest(secret.encode('ascii'), raw_body, 'sha256').hex()
    if not hmac.compare_digest('sha256=' + digest, headers['X-Jewel-Signature-256']):
        raise ValueError('signature mismatch')
    event = json.loads(raw_body)
    if (event['id'], event['event']) != (headers['X-Jewel-Delivery'], headers['X-Jewel-Event']):
        raise ValueError('header mismatch')
    return event
```

| Event | `data` | Trigger |
|---|---|---|
| `push` | `receipt,ref,before,after` | Successful Smart HTTP or SSH branch or tag update; a zero OID denotes creation or deletion. One receipt groups refs from one push. |
| `pr` | `id,action,state` | Local PR `created` or `updated` (state, title or body changed). |
| `review` | `id,pr_id,decision` | Review added to a local PR. |
| `run` | `id,state` | Run created or changed state. |
| `deploy` | `id,run_id,state` | Deployment created or changed state. |
| `ping` | `{}` | Explicit test only. |

Check the signed repository ID and event before processing. Persist the signed
delivery ID with the receiver's work and return 2xx for duplicates. Retries
use the same ID; concurrent deliveries can arrive out of order. See
[operational limits and recovery](OPERATIONS.md#webhook-delivery).

### Git credentials and repository writes

Personal and external agent Git tokens work only on `/git/` via Basic (matching
username and token) or Bearer. They do not authorize API calls. Use a human
session after the initial password change for token management. Issuance
returns 201 `{item,token}` once; store the token before closing the dialog.

Repository creation, branch creation, editor commits, checkpoint append,
agent dispatch, workspace commit and PR merge can return HTTP 507 with
`{"error":"git_storage_full"}` when storage headroom cannot be verified.
An open PR diff remains readable; `path_approvals` reports
`{"invalid":true,"error":"git_storage_full"}` when the merge preview would
need to write Git objects. Refresh the diff after restoring space.

New repositories use `default_branch` (default `main`). Use a valid branch
name of 1–128 characters with no whitespace, at most 250 UTF-8 bytes per
component, and no leading dash. `HEAD`, `agent` and `agent/*` are reserved.
Omitting `ref_name` on `tree`, `blob` and `commits` selects the repository
default branch. The same default applies to omitted `from_branch` on branch
creation and `target_branch` on PR creation. Explicit `main` still means that
branch. Empty strings and explicit JSON nulls are invalid.

To change the default, use a human superadmin session or the personal
repository owner's session. A Git token, the static API token or delegated
membership management does not grant this permission. Both names must meet
the creation rules and identify different, existing direct branches.

1. `GET /api/v1/repositories/{id}/default-branch?target=<encoded-name>`
   returns `{repository_id,previous,previous_oid,target,target_oid,revision}`.
2. Review **both** commit IDs. `PUT` this exact object to the same path
   without the query (4096 bytes maximum). Success is `200 {change,revision}`:
   `change` echoes the preview and the outer revision is new, even when
   switching back to a previous default. Both responses are `private, no-store`.

`409 default_branch_changed` requires a fresh preview. `409 default_branch_busy`
and `409 default_branch_workflows` identify conflicting work and workflow
authorizations respectively. See [operational constraints](OPERATIONS.md#switch-the-default-branch).
After a timeout, missing receipt or `500 default_branch_unconfirmed`, read the
repository and branch list again before taking any further action. Never retry
the PUT automatically. Success records `repository.default_branch` in the audit
log; neither branch tip nor existing PR targets are rewritten.

`POST /api/v1/repositories/{owner}/{repo}/rename` requires the original
human superadmin session. Send exactly `{"repository_id":"<id>","new_name":"site-v2"}`
(4096 bytes maximum). The owner cannot change. Use 1–100 ASCII letters,
digits, `_`, `-` or `.`, starting with a letter, digit or `_`. Device names,
consecutive dots, a trailing dot, a `.git` suffix and case-only changes are
invalid (400). Unknown fields or a positional array return 422. A stale ID
or path, an occupied or retired name, a destination model scope, or concurrent
work returns `409 repository_rename_conflict`. Low disk space returns 507.

Success returns the updated `RepositoryRecord` directly (200, `private, no-store`)
and records `repository.renamed`. The old address is retired permanently.
After a timeout, a malformed receipt or `500 repository_rename_unconfirmed`,
read `GET /api/v1/repositories` and match the immutable ID, owner and name.
Never replay an uncertain POST. See [rename recovery](OPERATIONS.md#rename-a-repository).

Repository trash requires the original human superadmin session. Under
`/api/v1/admin/repository-trash`, `GET` returns `{items:[...]}` for recycled
repositories. `GET /{id}` returns one active or recycled repository:
`{repository_id,owner,name,revision,deleted_at}`. The timestamp is UTC or
`null` when active. The opaque revision is session-specific. Read it again
after login, even with the same account.

`POST /{id}/trash` and `POST /{id}/restore` under that prefix accept exactly
`{"owner":"admin","name":"site","revision":"<from GET>"}` (4096 bytes max).
Success returns the updated entry (200, `private, no-store`) and records
`repository.trashed` or `repository.restored`. An invalid confirmation shape
returns 422, insufficient authority 403, unknown ID 404, low disk 507, and
stale state, linked resources or an occupied path `409 repository_trash_conflict`.
After a timeout, invalid receipt or `500 repository_trash_unconfirmed`, read
the entry by ID to verify the address, changed revision and desired state.
Do not replay the POST. See [eligibility and rollback](OPERATIONS.md#repository-trash).

`POST /api/v1/repositories` reserves the owner and name together, ignoring
ASCII case for collisions with existing repositories and pending creations
or imports, renames and retired names (400). The server rechecks the original session, password-change
requirement and namespace permission before publication (403). The static
API token is also supported. The repository row and `repository.created`
audit event commit together. If the response is lost or you receive 500
`repository_publication_failed`, refresh the repository list before retrying:
the commit may already have succeeded. See [recovery](OPERATIONS.md#repository-creation-recovery).

For `tree`, `blob` and `commits`, use a branch name, `refs/heads/<name>`,
`refs/tags/<name>` pointing to a commit, or a full commit ID reachable from
a direct branch or tag. Short names select branches, even if a tag has the
same name. Use the full branch ref for names starting with `refs/` or looking
like object IDs. Arbitrary revision expressions, symbolic aliases and private
Run refs are rejected. Code reads and search recheck the human session and
repository read permission before returning results. Up to 16 concurrent
blocking browse requests are admitted, including up to four tag lists;
excess requests return 429.

For editor commits, Jewel sets both Git author and committer from the session:
`username <username@users.noreply.jewel>`, or `Jewel [API] <api@automation.jewel>`
for the static automation token. Legacy `author` and `author_email` fields are
ignored. This attribution does not authenticate authors in pushed Git objects.

Editor commits and branch creation recheck the original human session, username
and current push permission after reading the body and again with Git refs
locked. Revocation before the final check returns 403 and no ref moves.
`from_branch` is a branch name, not a Git revision expression. Creating a branch
verifies its source and creates its destination in the same transaction.
The new-file preflight checks authorization after body extraction. A stale
commit rechecks it before returning the current file contents in a 409.

Repository commits compare `expected_head` against `branch` or, when creating
a topic branch, against `create_from`. Source verification and topic creation
share one Git ref transaction. A moved base returns 409 `branch changed while
editing` with `current_head` and `items:[{path,mode,content,missing?}]` at that exact head
(`private, no-store`, 4 MiB combined content). `mode` is `100644` or `100755`.
Both mode and content are null for missing, non-regular, non-text or oversized
files. Keep the draft and recheck before submitting. A name collision
alone does not return a new source snapshot.

Use `create_only:true` on each new file to require an unused path. It accepts
text (including an empty string), no NUL, no `previous_path` and no overlapping
source or destination in the same batch. New paths are repository-relative,
at most 1024 UTF-8 bytes and 16 components of up to 255 bytes each. A file,
symlink or submodule cannot become an ancestor. Invalid paths return 400;
occupied paths return 409 `file path is occupied`. A moved-base snapshot sets
`missing:true` only for an addition or rename destination still free at `current_head`.
Never infer this from null content. Keep `create_only` when resubmitting.

Every change must explicitly supply `content`. A JSON null deletes a file;
omitting the field returns 422. For a rename, the corresponding conflict item
describes the destination and includes `previous:{path,mode,content}` for the
source. Both snapshots use `current_head` and count against the same 4 MiB
limit. Compare the draft with `previous`, keep `previous_path` on retry and
choose another destination if `missing` is not true. Review any deletion
against the latest file before retrying. Do not retry automatically if the
source is missing or unreadable.

For the first commit, use the non-null `initial_branch` from `GET .../branches`.
Send `initialize:true`, that `branch` and `expected_head:""` to both `new-file`
and `commit`. Omit `create_from` and use `create_only:true` for every file.
The preflight reserves nothing. Publication requires write access, an empty
ref namespace and the exact symbolic default branch outside `agent/`. Success
returns 201 with `previous_head:""` and the ID of a parentless commit. A busy
initialization or existing ref returns 409 without a replacement snapshot.
Keep drafts and check the repository again. Omitting `initialize` retains the
normal protected-branch policy, including for an empty `expected_head`.

| Method | Path | Purpose |
|---|---|---|
| GET | `/healthz` | Process health JSON |
| GET | `/readyz` | Reads the Run table via the SQLite pool. Returns `{"status":"ready"}` or HTTP 503 `{"status":"unavailable"}` on error or a two-second timeout. |
| GET | `/metrics` | Public Prometheus text: [activity, queues, readiness, disk pressure, workspace cleanup errors, deployment outcomes and gateway latency and usage](OPERATIONS.md#diagnostics). Returns 503 if the SQLite snapshot fails. |
| GET | `/api/v1/status` | Build status and `git_ssh`: `null` or `{port,fingerprint}` |
| GET | `/api/v1/bootstrap` | Authenticated initial view: status, identity, resource lists, the four newest visible `deployments` with full `deploymentCounts`, and `inbox` (first five items with counts, or `null` for automation). Identity, grants and stored lists share one SQLite read snapshot. Live upload progress is added only for authorized managers and superadmins. |
| GET | `/api/v1/notifications?page=1&limit=12&unread=false` | Human session. Returns `{total,unread,items}` newest first. One-based page, limit 1–50. Counts cover all currently visible items before pagination and filtering. |
| POST | `/api/v1/notifications/read` | Human session. Up to 16 KiB of JSON: `{ids:[...]}` with 1–50 notification IDs (32 hexadecimal characters each). Rechecks the original session under the write lock. Returns `{changed}`. Already read, retired or inaccessible occurrences are ignored. |
| GET | `/api/v1/git-keys` | Rechecks the original human session in the read snapshot; own `items` with `id,title,fingerprint,created_at`, `private, no-store`. |
| POST | `/api/v1/git-keys` | `{title,public_key}` (16 KiB JSON) with a single OpenSSH Ed25519 public key. Returns 201, or 409 for duplicate fingerprint or 32-key limit. Both writes recheck the original human session under the write lock and commit with their audit record. |
| POST | `/api/v1/git-keys/{id}/remove` | Remove own key (204); unknown or other user's key returns 404. After an uncertain write, reload the list and check the fingerprint before retrying. |
| GET | `/api/v1/git-tokens` | Own active `items` with `id,title,owner,name,writable,expires_at`. Both token lists use `private, no-store`; list, issue and revoke recheck the original human session in the transaction. |
| POST | `/api/v1/git-tokens` | `{title,repository_id,writable,days}`. Single repository, 1–365 days, up to 32 active per user. Requires current read or push access. Both token issuance routes accept at most 16 KiB JSON and return the secret once (201). |
| POST | `/api/v1/git-tokens/{id}/revoke` | Revoke own token (204). |
| GET | `/api/v1/admin/agent-git-tokens` | Human superadmin: active `items` with `id,username,owner,name,prefix,expires_at`. |
| POST | `/api/v1/admin/agent-git-tokens` | Human superadmin: `{username,repository_id,scope,days}`. Read the repository, push only under `agent/external/{username}/{scope}/` subject to branch protection. 1–30 days, 256 active per instance. |
| POST | `/api/v1/admin/agent-git-tokens/{id}/revoke` | Human superadmin: revoke the specified agent token (204). |
| POST | `/api/v1/auth/login` | `{username,password}` returns a 30-day `token`, `user`, `is_superadmin` and `must_change_password`. Invalid credentials: 401. Throttled: 429 with `Retry-After` in seconds. |
| POST | `/api/v1/auth/logout` | Revoke this human session only (204), including before first password change. Does not modify deployment tokens (403). |
| POST | `/api/v1/auth/change-password` | `{username,password}` with current session. Members retain their username. On success, other sessions are revoked. Password work at capacity: 429 and `Retry-After`. |
| GET | `/api/v1/auth/me` | Session identity (`user`, `is_superadmin`, `must_change_password`) under `identity`, or `identity: null` for a deployment token. Available during initial password rotation. |
| POST | `/api/v1/admin/members` | Superadmin session: `{username}` creates a personal login. Returns 201 `{user,initial_password}` once, with `Cache-Control: no-store`. Occupied namespace: 409. |
| GET | `/api/v1/admin/storage` | Human superadmin session only, rechecked after measurement, `no-store`. Three required fields: `{disk_available_bytes,disk_total_bytes,reserve_bytes}`. Unavailable measurements are both `null`; the reserve is a positive whole number of MiB expressed in bytes. When the global import limit is enabled, `import_quota` contains `limit_bytes`, cumulative published Git `used_bytes` and pending estimate `reserved_bytes`. If the history cannot be verified, both counters are `null`. No host path is returned. |
| POST | `/api/v1/audit` | Human superadmin or automation token. Append a `client.submitted` event after rechecking the caller under the write lock. The supplied JSON (up to 16 KiB) is nested under `payload`; the server sets the actor. Returns 202 `{accepted:true}`. |
| POST | `/api/v1/admin/audit/search` | Human superadmin session: `{q?,before?}` → `{items,next}`. Metadata only, newest first, at most 25 records. |
| GET | `/api/v1/admin/usage` | Human superadmin session. [Gateway usage and admission prices](#audit-search-and-gateway-usage) for the last 30 UTC dates, or a calendar month with `?month=YYYY-MM`. |
| GET/POST | `/api/v1/users` | List or create local user records |
| GET | `/api/v1/oauth/providers` | Enabled login providers, `items` of `github` or `gitee`; optional `registration` subset for invited registration |
| GET | `/api/v1/admin/oauth` | Human superadmin: `{items:[{provider,callback,client_id,revision}]}`. Disabled providers have `client_id:null`. |
| POST | `/api/v1/admin/oauth/{provider}` | Human superadmin: `{expected_revision,enabled:true,client_id,client_secret}` or `{expected_revision,enabled:false}` to discard credentials. Returns `{ok:true,provider,enabled,revision}` with a new revision. 32 KiB limit. |
| POST | `/api/v1/oauth/start` | `{provider,intent}` with `login` or `register` (no Authorization), `link` (local session) or `import` (linked session, add required `history` boolean). Navigate to `url`, keep `browser` in the initiating tab only. |
| POST | `/api/v1/oauth/finish` | `{provider,state,code,browser}` with original session for links and imports. Returns a Jewel session token for login or registration; imports return authorization metadata. |
| GET | `/api/v1/external-identities` | Human session: verified links, including disabled providers. `{items:[{provider,external_id,login,linked_at,aliases,revision}]}`. |
| POST | `/api/v1/external-identities/{provider}/unlink` | `{expected_revision}` removes the caller's exact link and aliases while preserving a login method. Returns `{ok:true,provider,removed_revision}`. 4 KiB limit. |
| GET/POST | `/api/v1/organizations` | List or create organization records |
| GET/POST | `/api/v1/admin/organizations/{id}/members` | Human superadmin session: read candidates or change one organization-wide role using the current roster revision. |
| GET/PUT | `/api/v1/admin/organizations/{id}/teams` | Human superadmin session: list teams or replace one team's membership and repository permissions. |
| GET | `/api/v1/import-authorizations` | `{items}`: unclaimed, unexpired authorizations for this session, without provider tokens. |
| POST | `/api/v1/import-authorizations/{id}/revoke` | No body. 204 discards an unused local authorization. Unknown, already claimed or another session: 404. |
| POST | `/api/v1/import-jobs/discover` | Send `access` directly: `{provider,pat}` or `{provider,grant}` → accessible sources, destination owners and organization diagnostics |
| POST | `/api/v1/import-jobs/preview` | `{access,repositories:[{source,owner,name,allow_readonly}],history,collision,retry_item?}` → private plan, estimated KiB and confirmation digest; `collision` is `skip`, `rename` or `fail`. The digest binds read-only consent only for sources currently reported as read-only. For a retry, include the failed item's ID, exactly one repository and `collision:"fail"`. |
| GET/POST | `/api/v1/import-jobs` | List own jobs or enqueue the preview request plus `confirmation`; 202 with `{id,confirmation}`, 409 for changed plans, 507 `import_storage_full` before enqueue if free space cannot cover the estimate and reserve. With a global limit, 507 `import_quota_exceeded` or `import_quota_unknown` refuses admission without claiming the authorization. These three codes can also appear on a failed item, as can `import_size_limit` (per-repository or remaining batch limit). |
| GET | `/api/v1/import-jobs/{id}` | Own job, items, contributor mappings and exclusions. Eligible failed rows include `retry:{history,remote_id,job_id}` alongside `item` and `summary`. `job_id` is null until a retry is accepted; read it after a lost 202. A changed provider account, repository identity, default branch or unconfirmed read-only access blocks publication. `server_access_denied` indicates loss of destination permission. |
| GET | `/api/v1/import-jobs/{id}/events` | Authenticated SSE snapshots until terminal state; reconnect reads the latest snapshot. In the list, report `job` and SSE snapshots, optional `rate_limits:[{item_id,retry_at}]` lists running items waiting to retry a history page in selection order. Match `item_id` to `items[].item.id`. `retry_at` is the earliest next attempt in Unix seconds. Omitted when empty. The cursor only describes the latest step. |
| POST | `/api/v1/import-jobs/{id}/cancel` | No body. 204 stops unpublished work and discards the job credential; already published repositories remain. 409 if already finished. |
| GET | `/api/v1/pull-requests/{id}/history` | `{pr_id,items}` in chronological order. Each archived comment, inline note or provider review includes its own `id` and `pull_request_id`. The same read transaction checks the original session and project access. Local requests return an empty array. Responses are `private, no-store`; these entries never count as Jewel approvals. |
| GET | `/api/v1/repositories` | `{items}` contains the same readable repositories and capability flags as `bootstrap.repositories`. Responses are `private, no-store`. |
| POST | `/api/v1/repositories` | `{owner,name,default_branch?,visibility?}` creates an empty bare repository. Defaults: `main`, `private`. |
| GET, PUT | `/api/v1/repositories/{id}/default-branch` | Preview with `?target=...`, then confirm both branch tips and the default revision. |
| POST | `/api/v1/repositories/{owner}/{repo}/rename` | Human superadmin only. Pin the current repository ID and specify a new name under the same owner. |
| GET | `/api/v1/repositories/{owner}/{repo}/tree?ref_name=main&path=` | List a committed tree directory |
| GET | `/api/v1/repositories/{owner}/{repo}/blob?ref_name=main&path=README.md` | Read a UTF-8 blob without NUL, up to 1 MiB. Use the full commit ID for a stable view. |
| POST | `/api/v1/repositories/{owner}/{repo}/search` | Read permission. JSON `{branch,expected_head,query,directory?}` (8 KiB body). Exact branch head required, otherwise 409 `search_stale`. Case-sensitive literal, 1–128 characters, nonblank, single line. Directory is repository-relative, recursive and literal. Returns `{head,items:[{path,mode,line,before,after}],scanned,skipped,truncated}` with one snippet per matching line (1-based; insert the query between `before` and `after`). Use `head` for subsequent blob reads. |
| POST | `/api/v1/repositories/{owner}/{repo}/new-file` | Write permission. `{branch,expected_head,initialize?,path}` (8 KiB body) → 204 if the path can be created. Read-only preflight; reserves nothing. Movement of an existing branch returns 409 with `current_head`. |
| POST | `/api/v1/repositories/{owner}/{repo}/commit` | `{branch,create_from?,expected_head,initialize?,message,changes:[{path,content,previous_path?,create_only?}]}` → 201 `{branch,previous_head,commit_id}`. Up to 100 changes. Null content deletes an existing file. To rename, supply `previous_path`, a free destination `path` and the resulting text. Each path can occur only once across the batch. Existing regular files retain executable mode. `create_only` and `initialize` default to false. |
| GET | `/api/v1/repositories/{owner}/{repo}/commits?ref_name=main&path=&offset=0&limit=20` | Read `{head,items,more}`. Pass the returned full `head` as `ref_name` on subsequent pages and increase `offset` by the number of items received. A literal file or directory `path` filters history before skipping. Limit clamped to 1–100; offsets above 2147483647 and Git log output over 2 MiB (including one lookahead record) return 400. |
| GET | `/api/v1/repositories/{owner}/{repo}/branches` | Direct branch heads: `{items:[{name,object_id,subject,author,committed_at}],initial_branch}`. The author and timestamp are from the tip commit. `initial_branch` is a candidate default branch for web initialization or null, not a write grant. |
| GET | `/api/v1/repositories/{owner}/{repo}/tags?offset=0&limit=25&q=` | Read permission. Direct tags: `{items:[{name,object_id,annotated,commit_id,created_at}],more}`. `q` is an optional literal name substring (trimmed, lowercased, at most 128 Unicode characters, no controls). Offset counts matching direct tags only. Limit clamped to 1–100, sorted by descending Git creator date then ref name. `object_id` is the actual ref value, `commit_id` the peeled commit or null. The date is the tagger date for annotated tags and the commit date or null for lightweight tags. The list can change between pages. |
| POST | `/api/v1/repositories/{owner}/{repo}/tags` | Human session with code write access. Create (201) with `{action:"create",name,branch,expected_head,message?}` or delete (200) with `{action:"delete",name,expected_object}`. Returns `{name,object_id}`. Full IDs required. Missing `message` creates a lightweight tag; annotations must be nonblank, NUL-free and ≤4096 UTF-8 bytes. New names ≤128 bytes, no leading `-` or `refs/`. Existing direct tag names up to 4096 bytes. JSON limit 32 KiB. Changed tip, occupied name or changed/missing tag: 409 `tag_changed`. Authorization journal unavailable: 503; insufficient space: 507. |
| POST | `/api/v1/repositories/{owner}/{repo}/branches` | `{name,from_branch?}` creates a new branch from an existing branch. |
| GET/PUT | `/api/v1/repositories/{owner}/{repo}/models` | Read or replace Agent role bindings. PUT requires a superadmin session after password rotation. |
| GET | `/api/v1/repositories/{owner}/{repo}/coding-options` | Up to 100 eligible coding profiles in selection order. Signed-in project writer only. |
| GET | `/api/v1/admin/model-recipients` | Human login accounts eligible for personal model allocation. Superadmin session only. |
| POST | `/api/v1/models/{id}/revoke` | Permanently revoke one personal allocation. Human superadmin session and recipient confirmation required. |
| GET/POST | `/api/v1/repositories/{owner}/{repo}/issues` | [List issues or create one](#issue-revisions-and-links) with `{title,body?}` (201). |
| GET/PATCH | `/api/v1/issues/{id}` | Read details or update a local issue with `{expected_revision,title,body,state}`. |
| GET/POST | `/api/v1/issues/{id}/comments` | List `{items}` oldest first or add `{body}` (201). |
| POST | `/api/v1/issues/{id}/links` | Add or remove one same-repository link using `{expected_revision,target,linked}`. |
| GET | `/api/v1/tasks` | List Tasks |
| GET | `/api/v1/tasks/{id}` | Read a Task, including deployment failure context for a follow-up |
| POST | `/api/v1/tasks` | Create a Task |
| POST | `/api/v1/task-runs` | [Create a Task with its first Run](#atomic-task-creation), checking the displayed repository and role bindings. |
| GET | `/api/v1/pull-requests` | List persisted Pull Requests |
| POST | `/api/v1/pull-requests` | `{owner,repository,title,body?,source_branch,target_branch?}`. Human session and project access are rechecked in the transaction that resolves the target, creates the PR, queues subscribed events and writes `pull_request.created`. The static API token can also create PRs. |
| GET | `/api/v1/pull-requests/{id}` | Read a Pull Request; a verified Agent publication adds `publication: {run_id, source_oid, checkpoint}` for the latest published revision |
| PATCH | `/api/v1/pull-requests/{id}` | [Edit, close or reopen an ordinary pull request](#ordinary-pull-request-changes) |
| GET | `/api/v1/pull-requests/{id}/diff` | Read the bounded Git diff. Open PRs compare live branch heads. Merged PRs replay the reviewed `source_oid` and `target_oid` and include `merge_oid` and `merge_method`; 404 `reviewed_revisions_unavailable` if the pair was not recorded |
| GET | `/api/v1/pull-requests/{id}/reviews` | List Pull Request reviews |
| POST | `/api/v1/pull-requests/{id}/reviews` | Submit a revision-bound decision or [inline comment](#review-and-conflict-handling) |
| POST | `/api/v1/pull-requests/{id}/merge` | Merge after approval. Supply `{expected_revision,source_oid,target_oid,method}`. [Merge methods](#merge-methods). An empty request selects `merge` at revision zero. |
| GET, PUT | `/api/v1/repositories/{owner}/{repo}/path-approvals` | Superadministrator session only. Read or replace versioned [path approval rules](#path-approvals) |
| GET, POST | `/api/v1/pull-requests/{id}/team-approval` | Assigned team member session only. Read the diff or sign the [matching team rules](#path-approvals) |
| GET | `/api/v1/pull-requests/{id}/merge-pool` | PR ID, auto-merge Run ID and latest approved candidate (nullable), queue position, hold flag, revisions, tree and check status |
| GET/POST | `/api/v1/runs/{id}/auto-merge` | Read `{run_id,configuration: null \| {command, held}}` or confirm automatic merge and pin the required command before dispatch (human superadmin session) |
| POST | `/api/v1/tasks/{task_id}/runs` | Create a persisted Run. Optional `coder_choice` selects a coding profile for this Run. A group may also set `tester_harness`. A signed-in superadmin may pin `role_harnesses` for this Run. |
| GET | `/api/v1/runs` | `{items,omitted?}`: readable Runs and, only when nonzero, the number of visible Runs excluded for an unreadable state. See [Run state controls](#run-state-controls). |
| GET | `/api/v1/runs/{id}` | Read a Run |
| POST | `/api/v1/runs/{id}/dispatch` | Enqueue a new single or group Run with a pinned coder. Superadmin or personal repository owner with worker use rights. Optional `run_checks: {branch,revision}` adds dispatch-time checks. `auto_checks` subscribes to advisory PR checks. A signed-in human superadmin may independently set `post_merge_checks` for `jewel.merged`. Both booleans default to false. Empty body or `{}` is accepted. Returns 202. |
| GET | `/api/v1/runs/{id}/workflow-grant` | Signed-in human superadmin only. Preview the exact target and [post-merge bindings](#post-merge-access). No plaintext values. |
| POST | `/api/v1/runs/{id}/workflow-grant/revoke` | Signed-in human superadmin only. Revoke `{branch,revision,path}` for this Run. Returns `{revoked:true}` or 409 for a mismatched or already revoked grant. |
| POST | `/api/v1/runs/{id}/guidance` | Queue `{attempt, role, request_id, text}` for an active native role. Personal session only. Returns 202 `{sequence}`. |
| GET | `/api/v1/runs/{id}/models` | Read the role, profile ID, model, protocol and Harness pinned at Run creation |
| GET | `/api/v1/runs/{id}/children` | Read group-mode child Runs. Checks the original session and parent Run in the same snapshot as the child records. |
| GET | `/api/v1/runs/{id}/children/diff/{sequence}` | Read the worker diff saved with a specific `child.finished` event. Both snapshot routes check the original session and parent Run in the same read transaction, use `private, no-store` and return 404 when evidence is absent. |
| GET | `/api/v1/runs/{id}/edits/{sequence}` | Read a verified file snapshot for the exact `edit` **result** event. Includes `attempt,base,role,path,content,sha256` and up to 1024 one-based inclusive `[first,last]` line pairs in `ranges` (empty for an empty file). |
| POST | `/api/v1/runs/{id}/release/preview` | Preview `{"server_id":"…"}` as a signed-in superadmin or personal repository owner with deployment rights. Human superadmins may request `"transport":"git-build"` or `"auto"`. No SSH or reservation. |
| POST | `/api/v1/runs/{id}/release` | Bind `{"server_id":"…","require_approval":true,"expected":{…}}` to one Run with the same rights. The returned `require_approval` is the effective policy (request OR repository). |
| GET | `/api/v1/runs/{id}/release` | Read the target, config digest, phase, deployment ID and optional follow-up Task ID |
| GET | `/api/v1/runs/{id}/events` | Read Run events after an optional exclusive `after` sequence |
| GET | `/api/v1/runs/{id}/events/stream` | Stream Run events as Server-Sent Events |
| POST | `/api/v1/runs/{id}/checkpoints` | Superadmin or instance automation. `business_commit` must be the full current `agent/{id}` SHA; omit `expected_commit` or send null on creation, then supply the previous checkpoint SHA. Supply `files` as five `{path,content}` objects: `transcript.ndjson`, `tools.ndjson`, `usage.json`, `manifest.json`, `plan.md` (2 MiB JSON limit). Returns 201 `{ref_name,commit_id,previous_commit}`. Stale heads or a pending publication return 409, invalid bundles 422. After a lost receipt or server error, read history and events before retrying. |
| GET | `/api/v1/runs/{id}/checkpoints/history` | `{run_id,head,items,next_offset?}` with newest-first private commits. Empty history has `head:null` and `items:[]`. Optional unsigned `limit` defaults to 50 and is clamped to 1–100. When `next_offset` is present, send the same `head` and `offset=next_offset` to continue at this revision. Both are required together: a full lowercase commit ID and an offset from 0 to 2147483647 in decimal digits only (otherwise 400). A commit outside this Run's private chain returns 404. Beyond the end, the pinned head remains and `items` is empty. |
| GET | `/api/v1/runs/{id}/checkpoints/{commit}` | Replay a full SHA on this Run's private chain. Returns `{run_id,commit,files}` with files keyed by name, including reconstructed tools and a manifest with business SHA and redaction count. |
| GET | `/api/v1/jobs/{id}/logs/stream` | Stream persisted Job log segments as Server-Sent Events |
| GET/POST | `/api/v1/runs/{id}/jobs` | List jobs or enqueue a workflow; request `labels` supplement `runs-on` |
| GET | `/api/v1/jobs/{id}/attempts` | Human superadmin only. Read the worker assigned to each recorded attempt, in attempt order. |
| GET | `/api/v1/jobs/{id}/check-preview` | Read an untrusted static snapshot from a successful presubmit PR check. Requires a human session with log access. |
| GET | `/api/v1/jobs/{id}/logs` | Read persisted log segments after an optional exclusive `after` cursor |
| GET, POST | `/api/v1/jobs/{id}/artifacts` | List bound artifacts or upload `{digest,name,total_size,data,offset?,complete?,encoding?,media_type?,retention_days?}` to the assigned worker. `data` is base64, digest is SHA-256. Only the final verified receipt binds to the job. HTTP 507 `artifact_storage_full` means the worker refused the write. HTTP 409 `artifact_node_update_required` requires a worker with `artifact_recovery:1`. After a lost reply, check the list before retrying. Cleanup never grants access to an unconfirmed copy. |
| GET | `/api/v1/jobs/{id}/artifacts/{digest}` | Read a bound artifact by byte `offset` and `length` (up to 4 MiB). Returns base64 `data`, `total_size` and `complete`. |
| POST | `/api/v1/jobs/{id}/cancel` | Cancel a queued or running Job. The legacy `/state` route accepts cancellation only. |
| POST | `/api/v1/jobs/{id}/retry` | Requeue a cancelled or failed Job within its attempt limit |
| GET, POST | `/api/v1/jobs/{id}/retry-group` | Preview and atomically retry failed and cancelled members of the same workflow invocation |
| POST | `/api/v1/runs/{id}/transition` | Apply a [versioned state transition](#run-state-controls) (16 KiB) |
| POST | `/api/v1/runs/{id}/workflow` | Apply one [manual workflow gate](#run-state-controls) (4 KiB) |
| POST | `/api/v1/jobs/{id}/execute` | Claim an inline Job with `{expected_version,argv}` and execute one command in its worker sandbox |
| GET/POST | `/api/v1/admin/workflow-values/{scope}` | Signed-in human superadmin only. `scope` is `instance`, `organization:<id>` or `repository:<id>`. GET returns `{items}` containing only `{scope,kind,name,revision,updated_at}`. POST `{kind:"secret" or "variable",name,value,expected_revision?}` returns the new metadata. Omit the revision to create; supply the current revision to replace. Names match `[A-Z_][A-Z0-9_]{0,63}` except `JEWEL_*`; values are 1–4096 UTF-8 bytes without NUL, CR or LF. Up to 128 entries per scope, unique by kind and name. Duplicate, limit or stale revision: 409. |
| POST | `/api/v1/admin/workflow-values/{scope}/{revision}/remove` | Same session requirement. Delete the exact revision in this scope; returns `{removed:true}` or 409 if stale. No plaintext read endpoint. |
| GET/POST | `/api/v1/ssh-keys` | Personal human session only. List `{items,enabled}` or save `{method:"generate",title}` / `{method:"import",title,private_key,passphrase?}`. POST accepts at most 128 KiB, no extra fields; private key and passphrase are write-only (65536 and 4096 bytes). Returns only ID, title, fingerprint, public key and creation time. Up to 32 distinct keys per user. |
| POST | `/api/v1/ssh-keys/{id}/remove` | Remove your own key from the vault. Other owners' IDs return 404. |
| POST | `/api/v1/servers/identity` | `{host,port,name?}` → `{fingerprint}` from SSH key exchange, without user authentication on the node. An optional enrollment name is validated before connecting; a live or revoking name returns 409 `server_name_taken`. This check does not reserve a name. Compare the fingerprint with a trusted source. |
| GET/PUT/POST | `/api/v1/servers/{id}/permissions` | Human superadmin or host manager. GET returns `{users,items}`. PUT compares and replaces one member's grant with `{expected,grant}`. POST replaces a grant unconditionally for existing clients. Both writes are limited to 4096 bytes. |
| PUT | `/api/v1/servers/{id}/settings` | Human superadmin or host manager. Send `{expected,settings}` with all four fields `{name,region,labels,capacity}` in each object. Decode the server row's `labels` JSON string to a string array. Returns the saved settings. 16 KiB maximum. SSH identity and role cannot be changed. 409 `server_name_taken`, `server_capacity_busy` or `server_settings_changed` (stale fields, removal or key rotation). Capacity 1–1024, exactly 1 on deployment targets. |
| GET/POST | `/api/v1/servers` | List or register a server. For managed enrollment include `name,host,port,user,role` (`worker`, `deploy` or `trusted`), `host_key_confirmed:true`, `host_key_fingerprint` and `login` (`{method:"password",password}`, `{method:"saved_key",key_id}` from the caller's vault, or one-time `{method:"private_key",private_key,passphrase?}`). Returns 201 after dedicated key verification. An existing name, including a removal in progress, returns 409 `server_name_taken`. Host identity change or violation of trusted host isolation also returns 409. Omitting `login` selects legacy file-key registration for `worker` and `deploy` only. `trusted` requires a signed-in human superadmin, permits no delegated grants and cannot be specified as a job runner or deployment target. |
| POST | `/api/v1/servers/{id}/revoke` | Human superadmin only. [Check and confirm removal](OPERATIONS.md#enroll-an-ssh-server). With a non-pending check, `{action:"disable",confirm:true,name,expected}` requires the exact server name and full preview. Returns `{phase:"disabled_local",key}` without contacting SSH; the registration is now `revoking`. Refresh and check again before `apply` to finish remote removal. Only `phase:"revoked"` releases the name. Registering again creates a fresh ID and managed key, without copying permissions, probes or deployment bindings. Historical IDs and trust boundaries survive removal. |
| POST | `/api/v1/servers/{id}/key-rotation` | Human superadmin or manager. `{"action":"check"}` returns `{phase,previous,next}`. Confirm with `{action:"apply",confirm:true,previous,next}` from the current preview. Recheck fingerprints before resuming an interrupted rotation. |
| POST | `/api/v1/servers/{id}/probe` | Superadmin, manager or operator. Verify the pinned SSH host key and request node capabilities before marking ready. Returns `server`, `node` and `link` (`rtt_us`, estimated `bytes_per_second`, or null if measurement failed). Server lists and bootstrap include `last_probe: {node,link}` and UTC `probed_at`, both null until first success. A missing node (exit 127) returns 502 with `status: pending` before the first success, `degraded` thereafter. Resource fields `parallelism`, `memory_total_bytes`, `disk_available_bytes`, `user_namespace` and `systemd_user` may be null. 409 for missing confirmation or changed identity; 429 when a check or installation is in progress or all slots are busy. |
| POST | `/api/v1/servers/{id}/prepare-worker` | Human superadmin only. `{"confirm":true}` [installs missing job dependencies and reprobes](#prepare-a-worker). 409 for ineligible host, old node, insufficient sudo rights or account conflict; 422 for unsupported distribution, 429 when busy, 502 for package or probe failure. |
| GET | `/api/v1/servers/{id}/probe-history` | Same permissions as probing. Returns `{interval_seconds,items,recheck_after_seconds?}` with up to 96 checks newest first; interval 0 means manual only. Optional `recheck_after_seconds:30` measures one earlier check from the latest `checked_at` after `ready` → automatic `offline` with `probe_handshake_interrupted_twice`. It is omitted when the interval is 30 seconds or less. Each item includes `id`, `checked_at` (UTC), `automatic`, `status`, and nullable `error`, `rtt_us`, `bytes_per_second`, `disk_available_bytes`. No raw SSH output. For the latest workspace sweep see `last_probe.node.workspace_cleanup`: `{removed,errors,pressure}` or `{failed:true}`. Only `worker` and `trusted` probes with `workspace_gc:1` request a sweep; the `workspace.gc` node RPC accepts only `{}`. |
| POST | `/api/v1/servers/{id}/install-node` | Superadmin or host manager; `{"confirm":true}` installs the [matching Linux node](OPERATIONS.md#enroll-an-ssh-server) as the SSH account and checks capabilities. The pinned session determines x86_64 or aarch64. No client-supplied architecture, file, URL or command. Returns the probe response, 409 for an existing path, busy directory, changed host identity or ambiguous staging evidence (`node_update_inspection`), 422 for an unsupported platform or incompatible program, 429 when both upload slots are busy, 502 for failed SSH authentication (`probe_credentials`), interrupted transfer (`node_transfer_interrupted`) or a rejected upload length or digest (`node_upload_incomplete`), 503 for a missing or invalid local executable, or 507 `node_storage_full` if the 1 GiB reserve cannot be verified before or after upload. |
| POST | `/api/v1/servers/{id}/node-update` | Same permissions and limits as installation. `{"action":"check"}` returns `{arch,installed_sha256,bundled_sha256}` and an optional `resume` estimate without changing the node, or 409 `node_not_installed` for a missing program. If different, send `{"action":"apply","confirm":true,"installed_sha256":"…","bundled_sha256":"…"}` using both full digests. Backs up the old executable before replacement, then returns the probe response. 409 `node_update_changed` for a stale or identical pair, an unsafe path, lock contention or a conflicting backup. Both install and update may return 502 `node_upload_incomplete` or `node_transfer_interrupted`; check again before retrying. A failed startup at the final path returns 502 `node_update_rolled_back` after verified restoration, or 409 `node_update_inspection` if the installed version cannot be confirmed. |
| POST | `/api/v1/servers/{id}/docker` | Superadmin or member with `operate`. On a ready deployment node, submit a typed operation and receive `{ "docker": ... }`. See [container operations](#container-operations). |
| GET | `/api/v1/servers/{id}/containers/{container}/stats-history` | Human superadmin or operator of this ready, pinned deployment node. No query. Returns `{server_id,container_id,items}` with up to 24 successful measurements in reverse insertion order. No node connection. |
| GET/POST | `/api/v1/models` | List or register a ModelProfile; provider keys are encrypted and only their last four characters returned |
| POST | `/api/v1/models/{id}/probe` | Human superadmin session after password rotation; send one fixed capability challenge or query the active model's advertised limits |
| GET | `/api/v1/models/{id}/adapt` | Human superadmin: `model_id`, current `harness`, `revision`, available versions, recommended order, fixture count, limits and instance cost ceiling in an authorized snapshot. The revision changes on trial creation and every selection, including a return to the previous value |
| POST | `/api/v1/models/{id}/adapt` | Human superadmin, 4 KiB: pass `expected_revision` from the plan. Recheck original session, active model and revision under the worker reservation lock; HTTP 202 with report `id`, or 409 on stale selection, active trial or unavailable worker |
| POST | `/api/v1/models/{id}/adapt/{report}/cancel` | Human superadmin: recheck original session and live trial on this model, return `{"status":"cancelling"}` or 409. Stop further requests, preserve partial results and prevent selection |
| GET | `/api/v1/models/{id}/adaptation-reports` | Human superadmin, or automation token for non-personal profiles. Authorization, newest-first `items` and current `health` share a read snapshot, `private, no-store`. `checks` is a JSON string with options, progress, candidate results and usage. Legacy arrays are configuration checks only. |
| GET | `/api/v1/models/{id}/usage` | Human superadmin, or automation token for non-personal profiles. Provider usage in `items` and `harness` counters by Run, role and pinned version, including attempts. Authorization and both reports share a read snapshot, `private, no-store`. |
| GET, PUT | `/api/v1/models/{id}/budget` | Human superadmin session: read or replace the shared per-Run limit and prices. |
| POST | `/api/v1/models/{id}/tokens` | Human superadmin or automation token, shared profiles only. Issue a short-lived Run credential with optional `max_cents` (201, one-time plaintext, `private, no-store`). Authorization, Run eligibility, limit and `gateway.token.issued` audit commit together. |
| POST | `/api/v1/models/{id}/tokens/{token_id}/revoke` | Human superadmin, or automation token for non-personal profiles. Recheck authorization under the write lock, revoke and audit `gateway.token.revoked` atomically. Repeated revocation returns 204 without duplicating the event; reservations and usage are retained. |
| POST | `/api/v1/models/{id}/chat` | `x-jewel-gateway-token`, `run_id`, `messages`, optional `tools`, `max_tokens` (1–8192) and `stream`. |
| PUT | `/api/v1/models/{id}/harness` | Human superadmin, 4 KiB: `{"harness":"minimal@1","expected_revision":"…"}` rechecks session and revision under the write lock, overrides future Runs and resets adaptation status to `unadapted`. Stale selection or live trial: 409. Legacy start and selection requests without a revision use the snapshot at request time. All four Harness control receipts use `private, no-store` |
| GET/POST | `/api/v1/deployments` | List or create a deployment record. Use `?limit=25` for paged reads. On reads (list, bootstrap, single record), host operators outside the repository receive `run_id: null`. |
| GET | `/api/v1/deployments/{id}` | Single record with the same access as the list, plus `release_phase`, `transfer` and `retry`. Returns 404 for missing or inaccessible records. |
| POST | `/api/v1/deployments/{id}/state` | Report a manual state or [close a verified interruption](#manual-deployment-recovery). |
| POST | `/api/v1/deployments/{id}/execute` | Send a revision-matched deployment plan, health check, and rollback steps to the target `jewel-node`. Generated Compose plans require `compose_preflight=1` (409 on an incompatible node). Inspect `node.state`, `node.failure_phase` and `node.last_error`; a rejected configuration returns a failed journal with phase `preflight`. |
| POST | `/api/v1/deployments/{id}/plan` | Parse repository `.jewel/jewel.yml` deployment configuration into a typed node plan |
| POST | `/api/v1/deployments/{id}/status` | Reconcile deployment state from the target node journal |
| POST | `/api/v1/deployments/{id}/cancel` | Cancel a running node deployment |
| POST | `/api/v1/deployments/{id}/renew` | Renew the node deployment lease |
| POST | `/api/v1/deployments/{id}/decision` | A signed-in human superadmin can approve or reject a held deployment once. JSON limit: 16 KiB. The write transaction rechecks the original administrator session. The updated detail requires a separately authorized read. |
| POST | `/api/v1/deployments/{id}/inspection` | Signed-in human superadmin only. Close a managed inspection hold as failed after checking the target. JSON limit: 16 KiB. Rechecks the original administrator session under the write lock and reads the updated detail with current permissions. |
| GET | `/api/v1/deployments/{id}/follow-up` | Human superadmin only. Read the linked investigation task and its first Run after a managed deployment failure or rollback. |
| GET | `/api/v1/deployments/{id}/rollback-changes` | Human superadmin only. Compare the restored and failed commits of a finished managed rollback. No query parameters. |
| POST | `/api/v1/deployments/{id}/follow-up` | Human superadmin only. Find or create the first investigation Run after confirming the original deployment and task. JSON limit: 4 KiB. |
| GET | `/api/v1/deployments/{id}/expose` | Read permitted `{host, port, tls}` entries from the current healthy managed release |
| GET | `/api/v1/deployments/{id}/sites` | Check approved HTTPS applications loaded for the current managed release |
| GET/POST | `/api/v1/proxy` | List targets and domain status or approve one deployment declaration |
| POST | `/api/v1/proxy/{host}` | Enable, disable or delete an approved hostname by generation |
| GET | `/git/{owner}/{repo}[.git]/info/refs?service=git-upload-pack` | Git Smart HTTP advertisement |
| POST | `/git/{owner}/{repo}[.git]/git-upload-pack` | Git Smart HTTP fetch transport |
| POST | `/git/{owner}/{repo}[.git]/git-receive-pack` | Git Smart HTTP push transport |
| GET | `/` | Embedded dashboard shell |

### SSH enrollment and uncertain responses

`POST /api/v1/servers/identity` accepts up to 4096 bytes. Registration and
`POST /api/v1/ssh-keys` each accept up to 128 KiB of JSON. These requests
reject unknown fields. JSON extraction errors return `invalid_ssh_request`
without quoting input: 400 for malformed JSON, 413 for an oversized body,
415 for an unsupported media type, 422 for invalid fields. Only **omitting**
`login` selects legacy file-key registration. Explicit `null` returns 422.
The server list returns `labels` as a JSON-encoded string, while registration
and settings take an array. Delegated entries include `permissions` with the
member ID and all four Boolean rights.

`POST /api/v1/servers` requires a current human superadmin session. Managed
enrollment admits eight concurrent attempts per process (429 when busy).
Jewel verifies the original session and any selected vault key again when
registering the server. A missing or replaced key returns 404 `ssh_key_missing`.
After the first remote edit starts, client disconnect does not cancel commit
or cleanup. If the outcome is unclear (including 502 `server_registration_unknown`),
check the server list, audit and host before submitting another request.

### Long-running node installation and updates

`node-update` also accepts `{"action":"offline","confirm":true,"installed_sha256":"…","bundled_sha256":"…"}`.
This action requires a human superadmin session. Both digests come from `check`.
The controller checks a pinned, managed, idle worker or registered trusted worker
twice, including after the SSH digest read. It must be connected and excluded
from job and agent dispatch. The worker must already hold a [private copy of
the bundled executable](OPERATIONS.md#update-from-a-staged-file). No path,
URL, command, executable bytes or resume offset can be supplied. SSH carries
the fixed command, digests and length. There is no fallback upload.
Expect 403 for insufficient permissions, 409 `node_offline_unavailable` for
ineligible workers or `node_offline_source` for a missing or invalid source.
The usual replacement, rollback and probe outcomes still apply. A successful
probe can report a blocked sandbox. The audit event is `server.update_node_offline`;
it has no upload counters. The publication result precedes the probe.

A human superadmin can confirm one [rolling worker update](OPERATIONS.md#rolling-worker-updates)
with `POST /api/v1/servers/{id}/node-update`. Send `{"action":"rollout","confirm":true,"name":"build-1","host_key_fingerprint":"…","arch":"x86_64","installed_sha256":"…","bundled_sha256":"…"}`.
Use the current server name and pinned fingerprint, and the architecture
(`x86_64` or `aarch64`) and full lowercase digests from `check`. The browser
orders the requests. The server does not queue the rest of the selection.

Admission requires a ready, probed, idle worker with a dedicated SSH key
and unique active fingerprint. A trusted worker also needs a matching trust
registration. Key rotation, running jobs, agent or evaluation slots and
retained workspaces block admission. Jewel rechecks host and operator after
the SSH reads. Expect 403 for insufficient rights, 409 `node_rollout_unavailable`
for ineligible workers and 409 `node_update_changed` for stale architecture,
changed digests or an already current version.

The final admission transaction records `server.rollout_node` with outcome
`started` and sets the worker to `degraded` to block new claims. Publication
uses the normal upload, backup and rollback paths. The result audit precedes
the capability probe. A successful probe restores `ready`. If interrupted,
reconcile the host before another attempt. A subsequent manual or scheduled
probe can restore scheduling even if the browser lost the receipt.

For `install-node`, `prepare-worker` and `node-update` with `action:apply`, `action:rollout` or `action:offline`, send `X-Jewel-Node-Receipt: 1`
to receive HTTP 202 after admission. The body is one JSON object with leading
whitespace heartbeats every ten seconds: `{"status":200,"body":{...}}` or,
for example, `{"status":409,"body":{"error":"node_already_exists"}}`.
Only the completed object reports the final status and the normal response body.
Pre-admission errors, `action:check` and requests without the header retain their
original HTTP responses. A dropped connection does not cancel an admitted upload;
check the installed digest and probe again before retrying. A busy host returns 429.

Jewel verifies the original human session and current management rights after
the SSH checks and before upload admission. If access is lost before admission,
the request can return 403 without uploading. If access is lost **after**
admission, the final receipt can report 403 even though installation succeeded.
Use a fresh authorized session to check the digest before any further write.
The web client requires an `x86_64` or `aarch64` comparison and two full
lowercase SHA-256 digests. A different architecture in the update receipt
requires a new check, even if the enclosed status is 200.

For a different installed version, `check` may include
`"resume":{"verified_bytes":262144,"total_bytes":10452592}`. This is a
read-only comparison of the retained candidate with the bundle at check time.
`verified_bytes` is a positive multiple of 262144, strictly less than the
bundled executable's `total_bytes` (at most 67108864). A trailing partial
block is excluded. A missing, busy, unsafe, unverified or mismatched candidate
produces no hint. Absence does not establish how many bytes are on disk.
The field is never null. Do not send it back with `apply`: only the installed
and bundled digests bind confirmation. The receiver negotiates again under lock.

While an admitted upload is active, `GET /api/v1/servers` and the `servers`
array in `/api/v1/bootstrap` include `node_upload` for the host manager and
superadmin. A resumed first installation can show
`{"updating":false,"reused":262144,"received":524288,"total":9666104,"elapsed_seconds":39}`.
All byte counts use the original executable size. `received` includes `reused`,
the verified prefix accepted at the start of this transfer. Older controllers
can omit `reused`. Intermediate counts acknowledge complete 256 KiB blocks.
After interruption, check capabilities first. For updates, compare both digests
again. A new confirmation is required for every attempt. A first installation
always refuses an existing target, including a symlink. The controller and
receiver verify the retained prefix against the current bundle before reusing it.
There is no client-supplied offset, file or prefix digest. `received == total`
means publication succeeded and probing is in progress. The field is absent
after completion or process restart; absence alone does not imply success.

### Worker prerequisites

If a Linux worker fails a required agent or job sandbox test, the controller
can add `node.worker_checks` to the probe result and `last_probe` snapshot.
Only the superadmin and members with `operate` or `manage` see this field.
`root` is the effective SSH account's root flag. `bwrap`, `prlimit` and `git`
are booleans for executable files in `/usr/bin`. With `bwrap:true`, the
optional boolean `bwrap_size` indicates whether a successful, recognizable
`/usr/bin/bwrap --help` lists `--size`. It is absent for older probes,
inconclusive checks and missing executables. `python` reports the system
interpreter as `unavailable`, `outdated` (before 3.11), `failed` (including
timeout) or `ready`. This optional SSH check accepts no user arguments. A
missing result is inconclusive. These flags do not grant scheduling eligibility.

The optional `release` string identifies a recognized `/etc/os-release` pair:
`ubuntu_22_04`, `ubuntu_24_04` or `debian_12`. It is omitted for older samples,
unreadable files and unrecognized releases. The diagnostic never returns the
file contents. Package availability, installed options and actual sandbox
results are separate checks.

### Deployment history

`GET /api/v1/deployments?limit=25` returns `{items,counts,older,newer,missing}` ordered by `(created_at,id)` descending. Pass the last ID as `before` for older results or the first ID as `after` for newer ones. Cursors are exclusive and mutually exclusive. `limit` defaults to 25 when a cursor is supplied and accepts 1–100. Empty or oversized cursors (over 128 bytes), invalid limits and unknown parameters return 400. Missing and inaccessible IDs both return the latest page with `missing:true`. Without any query parameters the legacy response is still `{items}` containing all visible deployments.

Use `outcome=failed`, `outcome=rolled_back` or `outcome=succeeded` for an exact deployment state. Omit `outcome` to include every state. `prefix` matches the start of a deployment ID, visible Run ID, revision or rollback revision. The comparison ignores ASCII case and treats `%` and `_` literally. Supply 1–128 UTF-8 bytes without control characters or leading or trailing whitespace. Invalid filters return 400. Either filter alone enables pagination with a default limit of 25.

For example, `GET /api/v1/deployments?outcome=rolled_back&prefix=abc123&limit=25` returns only matching rollbacks. Repeat both filters with `before` or `after`. A cursor outside the matching set has the same effect as a missing cursor. Hidden Run IDs never participate in matching.

`counts` is `{total,finished,succeeded}` for all visible matches, independent of the page. Bootstrap `deploymentCounts` always covers all visible deployments. Only `succeeded`, `failed` and `rolled_back` count as finished. The dashboard displays `—` when none have finished. Each page, its cursor lookup and its counts use a single read snapshot. Responses are `private, no-store`.

### Manual deployment recovery

The seven manual POST operations require a human superadmin session. The server
rechecks that session after waiting for Git or SSH, before dispatch and when
recording results. Successful responses are `private, no-store`. A managed
deployment allows `status` here for diagnosis only; its scheduler owns execution
and reconciliation. Use `inspection` for a managed hold.

1. POST `{run_id,server_id,revision,health?,rollback_revision?}` to `deployments`
   (16 KiB). A 201 response is a queued record; `health` defaults to `pending`.
2. POST `{config?,plan_id?}` to `.../plan` (512 KiB). Omit the YAML string to
   read `.jewel/jewel.yml` at the recorded revision (256 KiB). The response is
   `{deployment,plan,require_approval}`. Keep the original plan ID for recovery.
   It defaults to `deployment-{id}`, must be nonblank and at most 512 UTF-8
   bytes, and cannot be `release-{id}`.
3. POST `{plan,lease_seconds?}` to `.../execute` (1 MiB). The target must be
   ready and advertise `port_audit:1` and `manual_fence:1`. Only one deployment
   can be active per target. The claim records hashes of the plan ID and ordered
   step IDs, plus the port policy. It does not store commands or environment.
4. Execution, `status`, `cancel` and `renew` return `{deployment,node}`. A 200
   response reports the journal, not necessarily success. Send no body for
   `status` and `cancel`. POST `{lease_seconds?}` to `renew` (4 KiB). Leases
   are 1–86400 seconds, default 300. Cancellation may still be rolling back;
   renewal does not revive an expired lease or extend the plan deadline.

After a lost response, session expiry or 502 `deployment_unconfirmed`, read the
record and use `status`. **Do not replay execution.** A missing, contradictory
or interrupted journal cannot release a claimed target. If the executor stopped,
inspect the host, check for surviving commands, and verify the live revision and
health. Then POST `{"state":"failed","inspected":true,"plan_id":"…"}` to
`.../state` (4 KiB). Omit `plan_id` only for the default. The node checks the
execution lock and identity, fencing a missing journal against late delivery.
Only interruption evidence permits this transition. A live plan or stale
inspection returns 409; an unavailable node or unconfirmed result keeps the hold.
Re-read the record before acting again. No rollback command is issued by inspection.

For records without a claim, `state` accepts `{state}` with `queued`, `deploying`,
`verifying`, `succeeded`, `failed` or `rolled_back`. Reporting success also checks
target exclusion and domain policy. Terminal states cannot be reopened; a failed
record may be updated to `rolled_back`.

### Managed deployment progress

`release_phase` is `awaiting_approval`, `queued`, `transferring`, `executing`, `inspection`, `finished`, or `null` for an unmanaged record. The detail response is `private, no-store`. `transfer` is null until the first verified SSH archive manifest, including for historical releases lacking samples. List and bootstrap responses omit these fields.

If the binding has `require_approval:true`, the merge creates an `awaiting_approval` deployment and an inbox item. No transfer starts and the target stays available. Send `{"decision":"approve","server_id":"<target ID>","revision":"<full merge commit ID>","confirm":true}` to `.../decision` to queue it. Use `"reject"` to close it as `rejected` / `finished` with health `not_checked`; the Run stays `Merged`. False confirmation returns 400, a member or static token gets 403, and mismatched identity, a repeated decision or an unavailable target on approval returns 409. Approval also fails if a newer deployment on the target has entered the queue or run. Re-read the detail after a lost response. The notification retires on either decision.

During `inspection` the deployment stays `deploying` and the Run stays `Deploying` to reserve the server. The `release_interrupted` notification replaces any stall alert. No retries run. `POST .../status` reads the target journal. After verifying the host, submit `{"server_id":"<target ID>","revision":"<full deployment revision>","reason":"<findings>","confirm":true}` to `.../inspection`. The reason must be nonempty and at most 2000 UTF-8 bytes after trimming. It is visible in the Run and follow-up task. A false confirmation or invalid reason returns 400, a member or static credential gets 403, and a different target, revision, phase or repeated confirmation gets 409. Success records `release_inspected`, marks the deployment failed, moves the Run to `NeedsHuman`, creates a follow-up task and releases the queue in one transaction. No plan, rollback or proxy promotion is issued. If the reply is lost, read the detail again before acting.

For a finished managed failure, `GET .../follow-up` returns `deployment_id`, the original `run_id`, `server_id`, `revision`, nullable `rollback_revision`, `result` (`Failed`, `RolledBack` or `RollbackFailed`), `repository_owner`, `repository_name`, `task_id` and nullable `investigation_run_id`. This receipt omits the raw failure reason. To open an investigation when the last field is null, POST the four values `run_id`, `server_id`, `revision` and `task_id` from this receipt with `"confirm":true` to the same path. Both methods return 200 with the same shape and `private, no-store`. After a lost reply, GET again. The write transaction checks the active human administrator session and the linked task, then returns its first Run or creates one in `Created` with a `release.investigation_created` audit event. Concurrent confirmations return the same ID. This action never dispatches an agent or retries the deployment. A false confirmation returns 400, a member or static token gets 403, an inapplicable deployment returns 404, and stale identifiers or inconsistent links return 409.

For a completed managed rollback, `GET .../rollback-changes` returns `deployment_id`, `run_id`, `server_id`, `revision` (failed), `rollback_revision` (restored), `previous_deployment_id` and `paths` with `Cache-Control: private, no-store`. The server checks the active human administrator session, linked investigation task and previous successful release on the same repository and server before and after reading Git. Both commits must be reachable from branches or tags. The list includes binary files and both ends of renames. It can be empty. The operation reads no file contents and creates no Run. A query returns 400, an inapplicable deployment 404, and a busy comparison pool 429. Inconsistent history, unavailable commits, more than 200 paths, or any unsupported path return 409 without a partial list. Paths must be unique relative UTF-8 names of at most 1024 bytes each, without empty, dot or parent components, backslashes, control characters, line or paragraph separators or bidirectional controls.

`retry` is null outside a retry episode. Otherwise it contains `failures`, `since` (first failure, UTC), `retry_at` (earliest scheduled retry, UTC) and `alerted` (boolean). After five minutes of repeated failures the inbox shows a `deployment` item with state `release_stalled` under the usual deployment access rules. Reading it does not cancel retries. The alert retires on recovery or completion. A terminal failure or rollback has its own unread receipt. An `executing` retry checks the existing journal; it never submits another plan.

`transport` is `relay`, `git-build` or null for an unmanaged deployment. `transfer.confirmed` and `total` count uncompressed tar bytes for relay and Git bundle bytes for git-build. An already verified final tar satisfies the entire Git transfer. Sending a chunk does not advance the offset. Each validated manifest increments `manifests` and sets `resumed_at` and `confirmed` to the target's verified prefix, which can decrease after a target reset. `rtt_us` and `bytes_per_second` are the last link measurement. `estimate_ms` is for one chunk; `elapsed_ms` is null until its acknowledgement. Both times reset on a fresh manifest. `updated_at` is the UTC time of the latest transfer event. A complete transfer can still fail verification or roll back: check `state` and `health` separately.

Each manifest starts a new transfer pass. `pass_estimate_ms` sums the estimated durations of all missing chunks at the start of that pass. `remaining_ms` includes the entire in-flight chunk until acknowledged and reaches zero on the last receipt. `pass_elapsed_ms` totals only acknowledged RPC times and is null before the first receipt. These three fields are null on legacy rows, before the first send or when `resumed_at == total` (full reuse). Times exclude archive creation, link probing, retry waits and deployment commands.

Archive retention leaves deployment and transfer responses intact. A completed
transfer is historical evidence, not a promise that the tar is still on disk.
`GET /metrics` reports `jewel_release_archive_receipts` for both transports.
On upgraded deployment nodes the controller negotiates `archive_retention:1`;
cleanup uses the final tar SHA-256 and a deployment-specific receipt. For
`git-build` this SHA-256 is distinct from the transferred bundle identity.

### Smart HTTP limits

For HTTP sessions and scoped Git tokens, a failed access check after body
staging returns 403. Later checks in `pre-receive` and the locked reference
transaction report failures through Git. These checks also apply to SSH
pushes and do not depend on a workflow being enabled.

Git RPC accepts identity or gzip request bodies (including chunked HTTP).
`git-receive-pack` allows 1 GiB per request, `git-upload-pack` 64 MiB for
negotiation. Both limits apply before and after decoding. An unsupported
encoding returns 415; an oversized body returns 413. The entire request is
validated before Git starts. Fetch negotiations up to 64 KiB stay in memory;
larger negotiations and pushes use anonymous files on the data volume.
Unknown or insufficient space for staging or push admission returns 507.
After staging a push, the smallest remaining budget above the reserve on
the data, repository and objects volumes must cover the decoded request.
Later rejections are reported by Git. The server allows up
to eight concurrent pushes and 128 fetch RPCs, returning 503 when full.
Request ingestion and Git execution each have a 600-second deadline. Pack
responses stream with backpressure; a late error interrupts the stream.
The ordinary API request limit remains 2 MiB.

### Domains and certificates

Proxy management, declarations and the complete route list require a human superadmin session after password rotation. Successful replies use `Cache-Control: private, no-store`. `GET /api/v1/proxy` returns `{"enabled":false}` when disabled (approval, route changes and `expose` return 503). When enabled, it includes `suffixes`, `directory`, `acme`, `targets` and `items`. Routes and eligible targets share one authorized database snapshot. `current` refers to the deployment; `active` requires the current enabled generation to be loaded by the proxy, not a successful upstream request. `expires` and `retry_at` are Unix seconds. Private keys, reader grants and encrypted blobs are omitted.

`GET /api/v1/deployments/{id}/sites` returns `{"deployment_id":"…","run_id":"…","server_id":"…","revision":"…","items":[{"hostname":"api.apps.example.org","expires":1829000000}]}`. Compare all four identifiers with the deployment detail before offering `https://<hostname>/`. Only enabled approvals matching the loaded TLS generation, server, upstream port and current domain policy qualify. `expires` is the earlier of the stored and loaded leaf expiry (Unix seconds). A disabled proxy or no eligible routes yields an empty list for a superadmin viewing a qualifying deployment.

For a human superadmin, missing, stale or ambiguous targets return 404. The deployment must be a finished healthy success on a ready, pinned deploy node with the same successful Run. Execution on that node or a later failure blocks the lookup. A later verified rollback to this revision can preserve the result. Anonymous requests receive 401 and static credentials receive 403. Reading sites does not contact DNS, SSH or the application. A route may change immediately after this snapshot.

For a human member, `GET /api/v1/deployments/{id}` may include `"site_reader":true`. This indicates a matching stored and loaded TLS approval, personal Run ownership, deploy permission on this server and an exact local `proxy.site_readers` grant. The field is omitted otherwise, including for admins. `/sites` rechecks these conditions independently and returns 403 for a member without a match, including a missing target, disabled proxy or no eligible loaded TLS route. Only explicitly granted hostname and generation pairs can appear. Neither the flag nor the link grants access to the application.

`GET /api/v1/deployments/{id}/expose` checks the approved configuration digest at the release revision and returns `{"items":[{"host":"api.apps.example.org","port":8080,"tls":true}]}` filtered by ingress policy. It rechecks the original session after reading Git. A stale target or unavailable manifest returns 409.

An eligible TLS entry also has `"dns01":true` when `acme` is enabled and the exact host has a local Cloudflare target. Otherwise the field is absent. This advertises configuration only; file access and provider authorization are checked during issuance. Submit `{"hostname":"api.apps.example.org","port":8080,"deployment_id":"…","source":"acme-dns01"}`. No provider credential, zone, API endpoint, PEM chain or private key is accepted for DNS-01. A missing local target or disabled ACME returns 400. Poll `GET /api/v1/proxy` for the route's `active`, `expires`, `retry_at` and `last_error`. `acme_dns_failed` covers order, credential, timeout and cleanup failures. An existing certificate can remain active while renewal retries.

`global_rps` and `domain_rps` are the configured request rates for all application routes together and each hostname separately (0 disables that limit). `hsts_seconds` is null to inherit the upstream policy over TLS, 0 to clear it, or a positive max-age. These values are read-only and set at [startup](OPERATIONS.md#application-domains).

Each route includes `access`, for example `{"allow":3,"deny":1}`. These are counts of configured CIDR networks, each from 0 to 64. Zero for both means unrestricted by source. Networks stay in the local configuration. A denied direct TCP peer receives 403 with `Cache-Control: no-store` on the application listener. The rejection counts toward traffic statistics and consumes no request-rate capacity.

`upstream_rtt_us` and `probed_at` (UTC) refer to the last successful server check and may be null. `traffic` is null without a matching loaded route. Otherwise `requests` and `errors_5xx` count responses for this activation. `p95_us` is the nearest-rank 95th percentile of the latest `samples` response header times (up to 256), null before the first response. Replacing another domain or renewing the certificate preserves the window. Unloading the route, changing generation or upstream, or restarting Jewel resets it. Rejections with HTTP 429 count as requests but not server failures.

POST `{"hostname":"api.apps.example.org","port":8080,"deployment_id":"…","source":"acme-http01"}` to `/api/v1/proxy`. For `custom`, also send the PEM `chain` and `private_key` over a secure connection (combined limit 128 KiB). For HTTP use `none`. The source must match the declared TLS mode. A successful approval returns `{"ok":true}`; poll the list for asynchronous issuance. A declaration mismatch returns 403; conflicting approvals, deployments or DNS records return 409.

For subsequent changes POST `{"generation":"…","action":"disable"}` to `/api/v1/proxy/{host}` using the current `generation`. Actions: `enable`, `disable`, `delete`. Approval bodies are limited to 256 KiB, changes to 4 KiB. Both operations verify the original session under the write lock and commit the change and audit together. Expect HTTP 200 and `{"ok":true}`. On 409, timeout, 503 or malformed success, reread the list before deciding whether to retry: a reload can fail after commit. Deletion removes the stored certificate for this host. See [operations](OPERATIONS.md#application-domains).

While a deployment owns the target, approval and re-enabling return 409. Disabling and deletion remain available. Managed releases with enabled routes require `node.info.proxy_verify: 1`. After local health succeeds, `POST /api/v1/deployments/{id}/status` can show `node.pending_action: {"phase":"verify_proxy"}`. A successful check is recorded as `node.proxy_verified: true` with the terminal journal. The verdict is internal to the original SSH channel; the HTTP API cannot submit it. A negative verdict produces `failure_phase: "verify"` and starts the original rollback plan. A missing success receipt on a gated deployment requires inspection.

### Audit search and gateway usage

Both reads require the original human superadmin session after the initial
password change. Authorization is checked again on a fresh database snapshot
before returning data. Responses use `Cache-Control: no-store`.

Send `{}` to search from the newest event. The JSON body is limited to 4096
bytes (413); unknown keys or incorrect field types return 422. `q` is a
literal substring of the event code, actor ID, current username or resource
UUID. It is trimmed and ignores ASCII case. Control characters and strings
longer than 128 characters return 400. Each item contains `id` (decimal
string), `created_at` (UTC), `event`, and nullable `actor`, `username` and
`resource_id`. Unknown or oversized legacy records can appear as
`unclassified`. Raw event bodies and client payloads are neither returned
nor searched. Client events always appear under `client.submitted` when
classified and have no resource ID.

Pass `next` as `before` with the same filter. This exclusive cursor must be
a positive decimal string without leading zeroes in the signed 64-bit range
(400 otherwise). Each request examines at most 256 records plus one lookahead.
**An empty page can still have a cursor.** Stop only when `next` is null.
New inserts do not displace older rows during forward paging.

The usage response contains `as_of` (the UTC date of the server snapshot),
`days`, `repositories` and `models`. With no query, `days` contains 30 ascending
`YYYY-MM-DD` labels through `as_of`, including zero-use dates. On the main
branch, `?month=2024-02` returns all 29 UTC dates for that month. The current
month stops at `as_of`. Months before 1970-01, future months, invalid values,
duplicate fields and unknown parameters return 400.

Each bucket has `label`, `requests`, `input_tokens`, `output_tokens` and `cost`.
The repository and model rankings each show up to ten rows by combined token
count, then label. Sum the days for the full instance. Each request belongs to
the date it was admitted, even if settlement arrives later.

The three counts in `cost` sum to `requests`. Monetary amounts are unsigned
decimal integer strings in millionths of one US cent. Divide by 100,000,000
for US dollars using exact decimal arithmetic.

| Field | Meaning |
|---|---|
| `settled_requests`, `settled_microcents` | Priced calls with a usage receipt or a released reservation. A fully released call contributes zero. |
| `reserved_requests`, `reserved_microcents` | Priced calls awaiting settlement, including estimates retained when a provider did not return usage. |
| `unpriced_requests` | Calls without an admission price, including older rows. These contribute to token counts only. |

The server records the shared model rates at admission. If that policy is
disabled, an applicable credential's pinned rates are used. Later changes do
not reprice the historical estimate. The [spending limit](#gateway-spending-limits)
still applies its own current shared rates and pinned credential limit.
Standalone evaluations and probes are accounted for separately.

### Organization membership

`GET /api/v1/admin/organizations/{id}/members` returns `{revision,items:[{user_id,username,role}]}` for ordinary human login accounts. A null role means no membership. Use the organization **ID**, not the slug. Both methods require a human superadmin session after password setup and return `Cache-Control: no-store`.

POST `{user_id,role,expected_revision}` to the same endpoint. `guest` and `reporter` permit code reads, `developer` and `maintainer` also permit pushes, and `owner` additionally permits imports. `none` removes the assignment. Older `read`, `write` and `admin` rows still work but are not accepted for new assignments. A successful change returns the updated roster and records `organization.role` atomically. Unknown roles return 400, missing organization or ineligible account 404, stale revisions or unchanged assignments 409 (`organization_members_changed`). Refresh after a conflict or lost response.

If an older database contains a user and an organization with the same name, the organization owns that namespace. The matching username grants neither personal project access nor a personal import destination. Authorized organization imports remain available.

### Organization teams

Use `team_only` on the membership endpoint for an organization member with no organization-wide Git grant. Removing membership (`none`) also drops all of that user's team memberships in this organization. Rejoining does not restore them. Changing a role without leaving keeps existing teams.

`GET /api/v1/admin/organizations/{id}/teams` returns `{revision,members:[{user_id,username}],repositories:[{id,name}],items:[{id,name,user_ids,grants}]}`. Both methods require a signed-in human superadmin. Use the IDs and revision from this response.

`PUT` creates one team with `team_id: null`. For an update pass the existing ID and unchanged name. Supply both complete arrays, including empty arrays to clear members or grants. For example:

```json
{"expected_revision":"<revision>","team_id":null,"name":"docs","user_ids":["<user-id>"],"grants":[{"repository_id":"<repository-id>","role":"read"}]}
```

Only `read` and `write` are valid. The 64 KiB request limit applies to the entire body. Success returns the new roster (200) and records `organization.team` with the previous state and new assignments in the same transaction. Reload on 409 (`organization_teams_changed`) or an uncertain response before considering another write. Team changes also invalidate stale organization and repository membership forms. The strongest applicable grant wins; teams cannot grant repository administration or personal project access.

### Repository members

`GET /api/v1/repositories/{id}/members` uses the repository ID and returns `{revision,visibility,can_assign_admin,items:[{username,role,inherited}]}`. Only direct assignments appear. `inherited` is the code access remaining without the grant (`none`, `read` or `write`). Both methods require a human session after password setup and return `Cache-Control: no-store`.

POST `{username,role,expected_revision}` to the same endpoint. Use the exact login name. `read` permits browsing and cloning, `write` also permits pushes and web editing subject to branch protection. `admin` adds management of other users' read/write grants. Only personal owners and instance superadmins can assign, change or remove administrators. `none` removes a direct assignment. The result is the updated roster; mutation and `repository.role` audit commit together. Unknown roles return 400, unauthorized managers 403, ineligible or missing targets 404, stale or unchanged assignments 409 (`repository_members_changed`). Reload after conflicts or lost responses. Changes to organization membership also invalidate the revision.

### Repository visibility

Personal owners and instance superadmins can POST `{visibility,expected_revision}` to `/api/v1/repositories/{id}/visibility` using a human session. Use the revision from `GET /api/v1/repositories/{id}/members`. Success returns the updated roster with recalculated inherited access. The change and `repository.visibility` audit commit together. Invalid visibility returns 400, insufficient access 403, unchanged or stale settings 409 (`repository_visibility_changed`). Read the roster again before retrying. Visibility and membership share a revision, including changes reverted to their original values.

`private` removes the baseline read grant. Both `internal` and `public` allow all signed-in human members to browse and clone code, including history. Neither allows anonymous access. Direct grants, teams and organization roles continue to apply.

### Server permissions

Read the roster before editing. Each grant is `{user_id,manage,operate,can_use,deploy}`;
all four booleans are required. Use the same member ID in `expected` and
`grant`. All false means no existing grant in `expected`, or removal in
`grant`. The controller checks the original session, current manager rights and
the member's four stored flags in the write transaction. A different snapshot
returns 409 `server_grant_changed`. Changes for other members do not conflict.
Read the roster again after a conflict or uncertain response; do not replay a
write automatically. This comparison checks current values, not edit history.

After first login, POST `{username,password}` to `/api/v1/auth/change-password`. Members keep their assigned username. Other sessions expire. Member bootstrap returns readable repositories, personal tasks, Runs and pull requests, bound models without endpoints or key suffixes, permitted servers (with `permissions`) and filtered deployments. Member Run detail includes `can_control` for their own dispatches. Delegated Jobs are presubmit only; access to Job details, logs, streams and artifacts requires a current grant.

Repository discovery uses the Git read policy. Signed-in humans see their own repositories, direct, team and organization grants, and `internal` and `public` code. Both visibility levels require authentication. `can_push` allows code writes subject to branch protection; `can_manage_members` allows roster access; `project_access` marks the personal or instance administrator project view. These flags never replace server-side checks. Organization, team and repository roles alone do not grant Issue, pull request, task, Run, model or deployment access. The code-only view supports tree, blob, search, commits and branches. Read-only users can issue read-only personal Git tokens for these repositories.

Notifications are a current view, not an audit history. Items contain `id,kind,resource,state,title,context,run_id,created_at,unread`. `resource` identifies a Run (`run`), PR (`review`, `signature`, `team_signature`), Job (`job`), deployment (`deployment`) or server (`server`). An open local PR is not an assignment: `signature` and `team_signature` name missing approvals from a checked automatic merge. A team notification shows the repository and a short PR ID instead of the private title, links to `#/team-approval/{id}` and carries no Run link. Current eligibility is checked both on listing and marking read. Imported discussions and pending automated reviews are excluded. A host operator without repository access receives no Run link (`run_id: null`). Failed managed deliveries and rollbacks replace their corresponding Run alerts when the deployment is visible. Reads are personal and do not approve, retry or otherwise change the resource. Replacement occurrences have new IDs; the client must submit the IDs it displayed.

Server notifications use `title` for the server name, `context` for the role and `run_id: null`. Disk level (`disk_low` or `disk_critical`), artifact quota (`artifact_low` at 90% or `artifact_full` at 100% and above) and `cleanup_error` have independent receipts. Only human superadmins or members with `manage` or `operate` on this server see them. Trusted hosts are superadmin-only. Repeated samples at the same level keep their IDs. An unsuccessful probe hides the alerts until the next successful probe. A change in level, including recurrence after recovery, creates a fresh occurrence. See [server checks](OPERATIONS.md#enroll-an-ssh-server) for thresholds.

`last_probe.node.artifact_quota` and `probe-history` items on updated nodes contain `{limit_bytes,used_bytes}`. A null limit indicates an invalid or unreadable local policy. Null usage indicates an incomplete inventory, including lock contention. Old samples lack quota data. An unknown sample hides an existing quota alert without resetting its read receipts. The next measured sample determines recovery.

Only a superadmin may appoint or edit managers. Managers cannot change their own rights. `manage` allows permissions and node installation, `operate` permits Docker operations, either allows probes. `can_use` selects workers; `deploy` permits managed release binding to a deployment host. No right implies another. Members cannot delegate execution for organization repositories. Enrollment and manual deployment plans require a superadmin session. Automation tokens cannot administer hosts or receive grants.

### Registry pull credentials

`GET /api/v1/admin/registries` requires a human superadmin session. The result is
`{revision,last_operation,items:[{repository,updated_at,version}]}` in repository
order. `updated_at` is UTC. `revision` is specific to that session. `last_operation`
is the most recent committed operation ID or `null` before the first change.
Neither username nor secret is returned.

`POST` to the same path accepts a JSON object up to 16384 bytes. For `save` send
`{action,repository,expected_revision,operation_id,username,secret}`. For `remove`
omit both credential fields. Use the exact catalog revision and a fresh canonical
lowercase UUIDv4 per operation. A save at an existing path replaces both values.
The username (1–128 bytes, no colon) and secret (1–4096 bytes) must consist of
visible ASCII characters without spaces. Up to 32 repositories may be configured.

Use a lowercase DNS name with multiple labels and a path of at least two
components, e.g. `ghcr.io/acme/site`. Separate runs of lowercase letters or digits
inside components with a single `.`, `_` or `-`. The entire name is at most 255
bytes. Do not supply a URL, IP address, port, tag or digest.

Success returns the updated catalog (200, `private, no-store`). Invalid values
return 400; unknown removal targets 404; stale revisions, duplicate operations or
a full catalog 409 `registry_changed`; unexpected fields 422. After a missing or
uncertain response, GET the catalog. Check the operation ID, revision and the
exact entry's changed version or absence. A later operation can supersede that
receipt. Do not replay a POST. See [operational guidance](OPERATIONS.md#registry-pull-credentials).

### Registry pulls

All four operations require a human superadmin session. Successful replies are
200, `private, no-store`. Both POST bodies are JSON objects up to 4096 bytes.

* `GET /api/v1/admin/registry-pulls` returns `{targets,items}`. Each target is
  `{server_id,name,repository}`. Only currently configured, ready destinations
  with a dedicated key and either a saved credential or a pending operation
  appear. Only the latter's status can be checked after credential removal.
  The list is advisory;
  the server checks node capability over pinned SSH before admission. `items`
  contains pending receipts and up to 20 recent completed operations.
* `POST /api/v1/admin/registry-pulls` accepts
  `{operation_id,server_id,repository,digest,version,revision,confirm:true}`.
  Use a fresh canonical lowercase UUIDv4, an exact target pair, the credential
  `version` and the same session's catalog `revision`. `digest` is a manifest
  digest (`sha256:` and 64 lowercase hex characters), never a tag or image ID.
  Missing local authorization returns 403. Changed pins, a busy target or
  replay return 409. An unavailable or incompatible node can return 502.
* `GET /api/v1/admin/registry-pulls/{operation_id}` reads the durable receipt
  without contacting a node. If a reply is lost, read this first. A 404 does
  not prove that an in-flight request cannot still be admitted. Do not resend.
* `POST /api/v1/admin/registry-pulls/{operation_id}/check` accepts `{}`. For
  pending work it requests the node journal with no registry credential. The
  node can fence late delivery by sealing a missing operation as failed. A
  terminal receipt is returned locally. This never initiates another pull.

A receipt contains `{operation_id,server_id,repository,digest,version,state,
created_at,image_id}`. Only `verified` includes a non-null `image_id` (the full
image configuration digest). `failed` means the pull could not be verified;
some data may remain cached. `pending` requires further reconciliation. See
[target setup and recovery](OPERATIONS.md#pre-pull-an-image-by-digest).

### Container operations

`POST /api/v1/servers/{id}/docker` accepts `{"method":"ps"}` on a ready, pinned `deploy` host. `info`, `df`, `ps`, `images.ls`, `volumes.ls` and `networks.ls` read the deployment Engine. Specifying a caller-controlled `managed` flag or `pins` is invalid.

`{"method":"listeners"}` requires `operate` or a superadmin session and Linux `node.info.port_audit: 1`. It calls `node.listeners` with no arguments and returns `{"docker":{"complete":true,"items":[...]}}` with `Cache-Control: no-store`. Each item has `protocol` (`tcp` or `udp`), `address` (IP and port, bracketed for IPv6), nullable `pid` and nullable `container` (full ID). This is a local non-loopback inventory, not a connectivity test. An incomplete result may contain a partial list; missing process attribution alone does not mark it incomplete.

New manual and managed plans require `port_audit: 1`. The controller supplies the policy, and only managed releases include the reviewed `deploy.expose` ports. After local health and before proxy validation, `node.pending_action.phase` can be `audit_ports`. Administrator-only plan and status replies can include `node.port_audit: {block,complete,port_exposed}` with finding details. A blocking policy requires rollback steps. Incomplete preflight fails before mutation; a blocked post-check uses the original rollback plan.

`GET /api/v1/deployments/{id}` exposes only `port_audit: {block,complete,exposed}` for reconciled managed releases, or `null` when there is no report. `exposed` is a count. A finding creates one `port_exposed` Run event; an incomplete check without findings creates `port_audit_incomplete`. Neither includes host addresses, process IDs or container IDs. A missing or contradictory success receipt for a managed plan requiring this check holds the target for inspection.

`{"method":"df"}` requires `docker_df: 1` (otherwise 409). It returns Engine-wide `image_bytes` (layer total), `unreferenced_images` (count), `writable_bytes` (container writable layers), `volume_bytes` (reported local volumes) and `build_cache: {bytes, idle_bytes}` (non-shared records only). A missing measurement is `null`. This read does not produce a deletion preview or grant permission to prune anything.

Use `resource` with the full 64-character lowercase container ID for `inspect`, `stats` or `logs` (`tail` defaults to 100, max 500; `since` is Unix seconds). Inspect returns environment names only. For `start`, `stop`, `restart`, `kill` and `rm`, also provide `confirmation` equal to the current container name without a leading slash. Only resources with complete Jewel management labels can be changed. Removal never forces deletion or removes volumes.

`stats` requires a full lowercase hexadecimal ID. A valid node reply is stored after rechecking the original operator session and host identity. Both the live response and `stats-history` use `Cache-Control: private, no-store`. Malformed node data returns 502 without a sample. The `docker.result` audit event records the RPC outcome; storage and authorization checks can still reject the HTTP request.

Each history item is `{sampled_at,stats}`. `sampled_at` is the controller's UTC storage time (`YYYY-MM-DD HH:MM:SS`); multiple samples can share one second. `stats` has exactly `cpu` (nonnegative percentage, possibly above 100, or null), `memory` and `limit` (bytes or null), and the unsigned cumulative byte counters `rx`, `tx`, `read`, `write`. The history is shared by authorized operators. It retains up to 512 rows per server across containers. An empty list means no retained sample. A malformed container ID or a query returns 400, an unknown server returns 404 to an administrator, and an unready or unpinned deployment host returns 409.

The browser derives interval rates separately for each byte counter. It leaves a gap when the previous row is absent, the UTC second is tied or that counter decreased. A short sampling session explicitly requested by an operator issues up to 12 serial `stats` calls, each followed by a `stats-history` read. It waits 10 seconds after each completed pair. Each call uses the same access checks as a single read.

`images.ls` and `images.prune` require `image_retention: 1` (otherwise 409). `{"method":"images.prune","keep":5}` returns a dry run with `items`, `reclaimable` flags and `preview`. `keep` counts distinct eligible Git revisions per repository and environment. Repeat with the same `keep` (1–100) and the returned digest as `confirmation`. A stale preview returns 409. Success returns `removed` image IDs. Refresh after any interruption: partial progress is possible. See [ADR 0008](adr/0008-container-and-proxy-boundaries.md) for retention rules.

### Repository model selection

For `probe`, omit the body or send `{}` for `tools`, or select one challenge with e.g. `{"capability":"streaming"}`. The body limit is 4096 bytes (413). Unknown fields and unknown capability names return 422. No custom prompts, URLs or images are accepted. Admission rechecks the original session and revocation under the same write lock as the shared per-profile cooldown (429, `Retry-After: 30`).

| `capability` | Success `result` | Evidence checked |
|---|---|---|
| `tools` | `tool_call` | Exactly one structured `jewel_ping` call with the expected argument, nonblank ID and completed tool-call finish reason |
| `streaming` | `streaming` | A complete SSE text response with the expected word, finish reason and provider terminal event |
| `vision` | `vision` | Exact order of six randomly shuffled color bands in a Jewel-generated inline PNG |
| `parallel` | `parallel` | Two distinct `jewel_ping` call IDs with opposite arguments in one completed turn |
| `reasoning` | `reasoning` | Correct completed arithmetic answer with a separate nonempty `reasoning_content` field or `thinking` block in the default reply. No explicit thinking mode is requested. |
| `context` | `context` | Exact matching model ID and positive integer `limits.context_tokens` (total window) and/or `limits.input_tokens` (maximum input) |

`context` sends one GET to the provider's `/v1/models/{model}` with the configured model encoded as a single path segment. It does not enumerate models, generate tokens or send a long prompt. `context_length`, `context_window` and `max_model_len` must agree if present. `max_input_tokens` is kept separate and cannot exceed the total. Missing, inconsistent or unrecognized evidence gives `invalid_response`; only verified fields are returned in `limits`, with `usage: null`. These advertised limits are not measured capacity and do not change Run budgets. Metadata requests reject base URLs with user information, query strings or fragments.

Each test uses the configured provider format and credentials, sends no repository data, never executes tools and permits one request per profile per 30 seconds, 256 output tokens, 30 seconds and 128 KiB of response data. A 200 report may also indicate `text_only`, `truncated`, `invalid_response`, `rejected` (with upstream `status`), `unavailable`, `timeout` or `oversized`. Failure to confirm a capability does not prove it is unsupported. The `model.probed` audit record and response include `capability`, `result`, `elapsed_ms` and `usage` (input/output token counts or null), never the raw reply. Tests may incur provider charges and are separate from Run usage and benchmarks.

For example, POST `{"confirm":true,"profiles":["jewel-native@1","minimal@1"],"repeats":3,"cents_per_million":50,"max_cents":48}` to `adapt`. Use 1–4 distinct available versions, 1–3 repeats, and the higher input/output price in whole US cents per million tokens. Use zero only for a free endpoint. The server checks the full estimate against the requested budget and `JEWEL_BENCH_MAX_CENTS` before starting. A busy profile or no ready capacity returns 409. Poll reports until `status` leaves `running`/`cancelling`. Only `adapted` applies a winner. See [ADR 0007](adr/0007-harness-adaptation.md) for scoring and limits.

Use `instance`, `organization:acme` (registered organization slug) or `repository:acme/api` as a profile's `scope`. Both profiles must match the repository and use `openai_compatible`, `anthropic` or a newly registered `openai_responses` profile. Pre-upgrade records with that label remain ineligible. For `openai_responses`, the supported probes are `tools`, `streaming`, `vision` and `context`. Parallel calls and reasoning probes return 400 before admission or provider contact.

For `{"capability":"streaming"}`, Jewel asks the Responses endpoint to reply with the single word `ready`. Only this fixed text probe sets `stream: true`. It sends no tools and sets `store: false` and `parallel_tool_calls: false`. Jewel verifies the bounded `text/event-stream` body before returning one JSON report. Success requires ordered events from `response.created` through `response.completed`, one assistant message and a single text part whose deltas agree with the completed text. A JSON fallback, mixed output, inconsistent event IDs or missing terminal event gives `invalid_response`. A supported `response.incomplete` ending due to `max_output_tokens` gives `truncated`. The test checks event contents and order; it cannot establish when intermediate tokens reached a client.

For `{"capability":"vision"}`, Jewel sends a single user message to the profile's Responses endpoint with a server-generated PNG data URL (`input_image`) and fixed instructions (`input_text`). The probe accepts no user images, URLs or prompts. The request disables storage, streaming and parallel tool calls and declares no tools. A completed answer must list the six colors in the order shown. The report includes neither the image nor the answer. This probe does not enable image input for Agent runs.

GET the repository's `/models` to obtain `{repository_id,revision,items}`. An unbound repository has an empty array. To replace the bindings, PUT `{expected_revision,items}` (32 KiB maximum) using the exact revision from GET and one coder followed by an optional reviewer. Each item is `{role,model_id,model,protocol,harness}` from the displayed profile, with `model_id` taken from its `id`. The original human administrator session, revision and selected profile fields are checked in the write transaction. A concurrent replacement (even if later reverted) or a changed Harness returns 409 `model_bindings_changed`; an unavailable model or invalid role order returns 400. The binding, revision and audit event commit together. Success returns 200 with the same shape as GET and a fresh revision. After a conflict or lost response, read the bindings and profiles again before resubmitting. Legacy `{"coder":"<profile-id>","reviewer":"<other-profile-id>"}` writes still replace both roles **without a revision check**; omit `reviewer` for a coder-only binding. Do not mix the two formats.

GET `/api/v1/runs/{id}/models` returns `{run_id,items}` with the ordered snapshot pinned at creation, independent of later replacements. Model lists, repository bindings and Run snapshots recheck the caller in the read transaction; successful responses use `Cache-Control: private, no-store`.

For a personal allocation, a human superadmin may register `scope: "personal:<user-id>"` using an ID from `GET /api/v1/admin/model-recipients`. It cannot be bound to a repository role. Members see their own allocations and approved project bindings with `base_url` and `api_key_last4` blank. The static API token cannot register or list personal profiles, read their usage or adaptation reports, or override the coder. Profile names are unique across scopes (409 on duplicate).

To revoke an allocation, POST `{"recipient_id":"<user-id>","confirm":true}` to `/api/v1/models/{id}/revoke` (4096 bytes maximum). The original administrator session and recipient ID are rechecked in the write transaction. Returns 204, including retries for the same recipient; 400 for missing confirmation (`false`), 409 for a shared profile or recipient mismatch, 404 for an unknown ID and 422 for missing or unknown fields. Revocation invalidates gateway tokens and pending publication attempts, requests evaluation cancellation and records one `model.revoked` audit event. Work already admitted may finish billing. Queued coding and rework are routed to `NeedsHuman`; a running coder cannot renew or start publishing. Previously published work, role snapshots, usage, encrypted credentials for historical redaction and reports are retained. Administrators see `revoked_at` on the original profile. Grant future access with a new profile and a new Run.

`coding-options` returns `items` with `model_id,name,scope,model,protocol,harness`, ordered by personal, repository, organization, instance, then by name and ID. Personal eligibility requires the caller's own personal repository, a human login without a pending password change, and no organization with the same slug. Members can also select the approved repository coder; human superadmins can select all matching shared profiles. Other users' personal allocations are never candidates.

Omit `coder_choice` to keep repository bindings. A signed-in user may specify `"priority"` to resolve the first eligible candidate at creation, or provide an eligible profile ID. Only the coder changes; the reviewer stays bound. On `POST /api/v1/tasks/{id}/runs`, specify the choice in the request body; it is resolved afresh for each Run. An unavailable choice returns 409. Selecting a model does not dispatch an Agent.

For a single Run, a human superadmin can set `role_harnesses` on `POST /api/v1/tasks/{id}/runs` or `preview.role_harnesses` on `POST /api/v1/task-runs`. Keep `preview.models` at the original selected coder and reviewer values: the transaction checks these before overrides. An example for a group:

```json
{"role_harnesses":{"planner":"jewel-native@1","coder":"text-tools@1","reviewer":"minimal@1"},"tester_harness":"jewel-native@1"}
```

Supply at least one bound role. The coder accepts the six worker profiles. Group planners accept `minimal@1`, `text-tools@1` or `jewel-native@1` and use only read, search, glob and delegate. An explicit planner creates a separate snapshot and requires integer `planner_harness: 1` both in the worker probe and at workspace open. Without an override, planner and tester inherit the effective coder Harness; `tester_harness` remains a separate group option. Review overrides accept `minimal@1` (concise, 2048 output tokens) and `jewel-native@1` (4096); both use the same evidence and strict verdict validation with no tools. Overrides do not change profile settings or permissions. An unavailable role or unsupported profile returns 400, insufficient authority returns 403, and a stale preview or changed request under the same idempotency key returns 409.

Creating a Run with selected models snapshots them and records a `models.selected` event, including `coder_choice` only for overrides. Rebinding and later Harness changes affect future Runs only. `POST /api/v1/models/{id}/tokens` accepts only a matching shared profile selected for that Run; Runs created without bindings retain instance-profile access only. A personal coder requires dispatch by the eligible Run creator. Only the worker flow issues its credentials; the gateway rechecks ownership and eligibility at issuance and on every request.

`health` counts `samples`, `steps`, `tool_parse_failures`, `edit_failures` and `loops` for up to 50 role attempts with the current Harness since the last selection. More than 10% parse failures over at least 20 steps flags `needs_retest`. Selection resets the window, not the usage history. A report with `usage.unsettled` may omit provider charges for an unanswered request.

### Gateway chat

For text questions from an editor, see the [ACP v1 stdio agent](ACP.md). It uses a dedicated short-lived gateway credential and this same endpoint.

`POST /api/v1/models/{id}/chat` accepts up to 2 MiB of JSON. Send one
`x-jewel-gateway-token` header (OpenAPI security scheme `gateway`). No Bearer
is needed. A legacy client using only the `gateway_token` body field must
also authenticate as an administrator or with the automation token. A Bearer
cannot replace a gateway credential. Duplicate headers, contradictory tokens,
revocation and expiration return 401. A live token for a different model or
Run returns 403 before reading the provider profile or contacting the provider.

Supply `run_id` and `messages` (1–128 objects). Optional `tools` contains
up to 128 objects, `max_tokens` defaults to 256 (1–8192), and `stream` defaults
to false. The upstream model comes from the profile. The gateway does not
forward the Run or gateway credential fields. Successful responses are private
and non-cacheable: a JSON object by default, or provider `text/event-stream`
frames with buffering and transformation disabled for `stream: true`. The
gateway returns 502 for a non-object or oversized buffered reply (over 4 MiB),
or a stream without exactly one SSE content type. Invalid replies without
trustworthy usage retain the reservation; do not automatically replay them.

#### OpenAI Responses

Register `protocol: "openai_responses"` using an HTTPS base URL with an optional path prefix and optional trailing `/v1`. Loopback testing also permits HTTP on `localhost`, `127.0.0.1` and `[::1]`. Omit user information, query strings, fragments and the `/responses` endpoint suffix. Generation uses Bearer authentication and POST to the configured prefix plus `/v1/responses`. The `context` probe uses the metadata GET described above.

Call Jewel's existing `/chat` operation with string messages and optional Chat Completions function tools. The gateway sends the supplied history on each turn, sets `store: false`, `stream: false`, `parallel_tool_calls: false` and maps `max_tokens` to `max_output_tokens`. Supply each assistant function call with a unique ID followed by its matching `tool` result. Streaming and unsupported message shapes return 400 before the provider request. Remote conversation state, media inputs, parallel calls and provider-hosted tools are unavailable.

The reply uses Chat Completions `choices`, with a single text answer or one declared function call. The tool ID comes from `call_id`. Truncated or filtered output yields `length` or `content_filter` without executable content. Invalid responses return 502. Valid `input_tokens` and `output_tokens` become `prompt_tokens` and `completion_tokens`. The usual reservation and retry rules apply.

### Gateway spending limits

`GET /api/v1/models/{id}/budget` returns `{revision,rates}`. Initially `revision` is `"0"` and `rates` is null. Send the observed revision when enabling or updating the policy:

```json
{"expected_revision":"0","enabled":true,"rates":{"input_cents_per_million":125,"output_cents_per_million":500,"run_max_cents":50}}
```

Prices are whole US cents per million tokens. The cap is whole US cents per Run **for this profile**. All three numbers must be integers from 0 to 10000000 and at least one price must be positive. A zero cap blocks calls. To remove the shared limit, PUT `{"expected_revision":"<current>","enabled":false}`. A stale revision or unchanged settings return 409 `gateway_budget_changed`. The update and `gateway.budget` audit event commit together. Budget and token issuance requests accept at most 4096 bytes each.

`POST /api/v1/models/{id}/tokens` takes `run_id` and optional `ttl_seconds` (1–86400, default 900), positive `input_budget` and `output_budget` (defaults 100000 and 16000), `requests_per_minute` (1–10000, default 60) and `max_cents`. It returns `{token,token_id,model,expires_at}` once. An explicit amount must be between zero and the enabled shared cap. This additional credential limit uses the prices at issuance, even if the shared policy changes or is disabled. Omitting it still enforces the current shared policy.

Before each attempt, the gateway checks the credential and the shared total under one SQLite write lock. It values all input and output tokens for this Run and profile at the **current** shared prices, including prior attempts, revoked credentials and outstanding reservations. It compares millionths of a cent without per-call rounding. Limits apply across roles using the same profile. HTTP 429 `gateway_budget_exceeded` means the blocked attempt did not contact the provider. Issuing a replacement token does not reset the shared total.

When either limit applies, reserve one input token per byte of serialized provider JSON and the requested maximum output; otherwise use one input token per four bytes rounded up. Both estimates count against token limits. A complete usage report replaces the reservation, a non-success HTTP response releases the reserved tokens, and a missing report retains the estimate. Provider-reported overruns can exceed the cap and then prevent further calls. These estimates are admission controls, not provider invoices. Probes and Harness evaluations are separate.

For chat requests the gateway retries connection establishment failures and explicit upstream 429, 503 or 529 responses at most twice, within the original 120-second provider timeout. Backoff starts at 250 then 500 ms, plus up to 127 ms of jitter. A single integer `Retry-After` of 0–5 seconds is a minimum delay. Larger, malformed, duplicate or date-valued hints stop retries. Each attempt rechecks the credential, current spending limits and RPM. Rejected attempts and failures to connect release their token reservations but still count toward RPM and request totals. The gateway does not replay ambiguous transport failures, timeouts, invalid JSON or interrupted streams. A local 429 during backoff stops the next attempt; earlier attempts may have reached the provider.

### Issue revisions and links

Use `?summary=true&state=open&q=release&offset=0` for 25 summaries per page, newest first (creation time, then ID). `open` and `closed` counts cover the full title search, `items` respects the state filter (`open`, `closed` or empty), and `more` indicates another page. Search is a literal substring with ASCII case folding, trimmed to a maximum of 128 characters without controls. Any filter or offset also selects summaries. An unfiltered request without `summary=true` retains the original full `{items}` response. Pages can shift between requests.

Writes require a human session with project access. The server supplies the author. Titles are nonblank and at most 200 UTF-8 bytes. Descriptions and nonblank comments are each at most 100000 bytes. `GET` details include `edit_revision`, `task_ids`, `pull_request_ids` and `comment_count`. `PATCH` replaces title, body and state (`open` or `closed`); imported issues allow local comments and links only. Set `target` to exactly one of `{"task":"<id>"}` or `{"pull_request":"<id>"}` and `linked` to `true` to add or `false` to remove. Edits and link changes increment the same revision and return the new details. Comments leave the revision unchanged. A stale revision, no change, invalid target repository, missing target, duplicate link or more than 64 links yields 409 `issue_changed`. Refresh before resubmitting.

### Atomic Task creation

`POST /api/v1/task-runs` takes `{request_id,task,preview}`. Use a fresh 32-character hexadecimal request ID per submission. `task` contains `owner`, `repository`, `title` (1–200 UTF-8 bytes, nonblank), optional `description` (≤100000 bytes), `mode` (`single` by default or `group`), `merge_policy` (`human_required` by default, `agent_plus_human` or `auto`) and `max_rework` (0–20, default 2). Members can only create tasks on personal repositories.

Send `preview` with `repository_id`, `default_branch` and `models` (the ordered `items` from the repository models endpoint, including an empty array if unbound). When setting `preview.coder_choice`, replace or prepend the coder in `preview.models` with `{role:"coder",model_id,model,protocol,harness}` from the chosen option. Keep the repository reviewer and omit the tester. If the effective selection changes, the transaction returns 409 `task_preview_changed` without creating a Task. A group requires a coder and may set `preview.tester_harness` to override the tester's inherited Harness. Both `agent_plus_human` and `auto` need a coder and reviewer. `auto` requires a superadmin session and distinct profiles; confirming the test command and dispatching remain separate actions. The branch name is checked at creation; this does not reserve a Git revision.

Optionally add `preview.issue` as `{"id":"<issue-id>","expected_revision":0}` using the reviewed revision. This requires a human session. The link, its audit event and the issue revision increment commit with the Task. An issue is a reference only; its text is not added to the Task.

Success returns 201 with the Run, including its `task_id`. The initial Run, model snapshots, child records, events and Task commit together. Retry an unconfirmed submission with the same ID and fields as the same actor to read the original Run, even after model or issue changes. A mismatched preview or reusing the ID with different fields returns 409 `task_preview_changed`; check the latest settings and linked issue before a fresh submission.

### Native Agent dispatch

The private worker Gateway caps each response at 4,096 output tokens for coding and testing or 1,024 for planning, further reduced to the role's remaining output budget. A single Agent has a 100,000/16,000 input/output budget. The public chat endpoint still defaults to 256 output tokens. Harness evaluation and the connectivity probe use their own 256-token limit.

Updated workers discard OpenAI `length` and Anthropic `max_tokens` responses, including otherwise valid tool calls. Each role loop can request one shorter response within the existing step, time and token limits. The discarded turn counts toward usage. A further truncation or truncation on the last step produces `error` with `data.error: ModelOutputTruncated`. OpenAI `content_filter` yields `ModelOutputFiltered` immediately. No partial reply is executed or included in the checkpoint transcript.

Bind the repository model **before** creating the Run. Dispatch once and follow `events/stream` or `events`. A ready worker needs an updated `jewel-node`, Git, Python 3.11+, Bubblewrap, unprivileged Linux user namespaces and SSH loopback forwarding. `node.info.agent_runtime` verifies that the embedded runtime loads; absent/null means unknown. Both agent and evaluation selection require `last_probe.node.agent_sandbox: 1`. The node repeats the isolation test at `agent.open` before accepting credentials. Agents wait if no worker qualifies; evaluation creation returns 409. Failed reports expose a bounded `checks.failure` diagnostic code such as `bench_sandbox`, not the worker's stderr. Agent and Job attempts share worker capacity. Agents use up to eight slots globally, one Run per repository. An expired 120-second worker lease requires manual reconciliation.

Set `mode` to `group` on the Task. The Run reserves two free slots on a single worker. A read-only planner delegates to `coder` and `tester`. Both inherit the coder profile; only the tester's Harness version may be overridden when creating the Run. The three independent contexts receive separate input/output token budgets (20,000/2,000 for planning, 40,000/7,000 per child). The worker starts two detached worktrees at the same base, then cherry-picks both commits before returning the combined files. The total limit is 16 distinct edited files. Children must each produce a nonempty change.

Follow `group.plan`, `child.started`, and `child.finished` for the assignments, pinned versions, changed files, risks, reported tests and usage. Tool IDs carry a role prefix. Child `patch_ref` values identify temporary worker commits; the combined `agent.published.source_oid` is the durable business commit. `Completed` means a child reported its patch; only joint publication marks the children `Succeeded`. On conflicting patches `group.conflict` lists the paths and the Run enters `NeedsHuman` without publishing partial results. Child reports are not platform test results.

On updated workers, if one child concludes normally without trying to change
a file and the other completes its patch, the first can restart once. This
requires a clean worktree at the original commit and at least two of its 16
steps remaining. Both initial loops must have exited. Tool errors, formatting
repairs, truncation, ambiguous provider failures, two missing patches and
merge conflicts are ineligible. A fresh conversation uses the same role,
assignment, Harness, gateway token, time limit and remaining allowance. The
planner and successful peer do not run again.

A `child.retry` event such as `{"role":"tester","previous_steps":2}` marks
the restart within the existing attempt. There is still only one
`child.started` and at most one `child.finished` per role. New tool IDs
start with `tester:retry:` or `coder:retry:`. The role's final
`harness.metrics`, child usage and successful Run totals include both passes.
The retry event alone does not imply success or publication. Update the
controller before the workers so it recognizes the new event.

After a successful edit, a child that returns plain text or submits an empty or oversized report can spend one remaining step on a report alone. This uses the original worktree, role token, deadline and 16-step ceiling. A second unsuccessful report, an attempt to run any other tool on that turn or a gateway failure stops the child. An optional `report_retry` field on that child's `harness.metrics` records `missing` or `invalid` when the extra turn was requested. It does not indicate success. Check `child.finished` and the Run outcome. Older records omit the field.

Use the enclosing Run event's `sequence` (not its position in the checkpoint transcript) to request a read-only child snapshot. It returns `role`, `target_oid` (checkout base), `source_oid` (worker commit), `files` and `patch` with `Cache-Control: private, no-store`. The Run's permissions apply. Snapshots are separate from the combined PR diff, including when the group could not publish. They remain keyed to the original event after rework. The worker limits the complete UTF-8 Git output, including metadata, to 256 KiB. Older workers, binary or sensitive changes, oversized output and mismatched commit, parent or file lists can leave no snapshot (`404`). Never use a snapshot as approval or publication evidence.

`agent.assigned` identifies the attempt. Native events include tool calls and results. The server verifies the live transcript against the checkpoint, updates `agent/<run_id>` and `refs/jewel/runs/<run_id>` in one Git transaction and emits `checkpoint.appended` and `agent.published` (PR ID and source SHA). A human `request_changes` automatically schedules another attempt on the same branch and PR, subject to the Task budget. A merge conflict on a dispatched Run goes to `NeedsHuman`.

Run controls, takeover and new release bindings are unavailable while a native publication is pending. If publication is interrupted, wait for [reconciliation](OPERATIONS.md#interrupted-agent-publications) and read the Run and PR again. The recorded source and checkpoint identify the published pair even if a branch later advances. A recovered attempt does not create a second PR or a duplicate reviewer request.

Pause invalidates the old attempt. Returning a takeover requeues interrupted work in a fresh checkout with the handoff summary, or restores `Reviewing` for a paused review. If the personal coder is revoked, the coding attempt rejects new events and guidance, stale takeover previews fail, and a paused coder cannot resume. An existing holder can copy edits until the original deadline, but committing the workspace returns 409. A plain return goes to `NeedsHuman`; an independent paused review can still resume. Uncommitted worker files are ephemeral. The manual workflow endpoint cannot advance dispatched Runs.

Returning a takeover of a stopped dispatch restores `NeedsHuman`, without starting work or resetting the rework count. A direct `Queued` request cannot restart a stopped dispatch. Closing a paused review retires the pending review. `Succeeded`, `RolledBack` and `Cancelled` are final. After `Merged` only deployment may advance the Run; a bound deployment is advanced by its executor. See the [generated transition table](run-state-machine.md) for the underlying domain rules.

### Run state controls

`RunRecord.state` must match a `RunState` name exactly. A database value containing JSON escape sequences is not decoded. Event history uses separate string labels and can contain older stage names. After filtering for the caller's permissions, `GET /api/v1/runs` and `GET /api/v1/bootstrap` skip records with unreadable states and report the count as `omitted` and `omittedRuns` respectively. Both fields are absent when zero. The dashboard calculates Run metrics from the remaining rows.

Authorized detail, transition and workflow requests for such a Run return 500 `internal_server_error` without the stored value. Unknown states are excluded from Run webhook deliveries. Existing gateway credentials are revoked permanently. A running coding attempt cannot renew or publish; its slot is held until exit or lease expiry. Restoring the original `Working` state then routes the interrupted edit to `NeedsHuman`. A pending publication or merge retains its locks until Git evidence and the Run agree. Live merges also check the reserved Run version before changing Git, even if the state has returned to `Reviewing`. See [recovery](OPERATIONS.md#unreadable-run-states).

Read `GET /api/v1/runs/{id}` before acting. The state, controls, takeover preview and guidance targets share one authenticated snapshot (`private, no-store`). `state_version` starts at zero for new and migrated Runs and increases on every change of state, including background transitions. It is independent of log entries, event sequence numbers and lease-only changes.

Send the displayed `state_version` as `expected_version` on either endpoint. A mismatch returns 409 `run_changed` even if the Run has returned to its earlier state. Legacy clients may omit the field and forgo this guard. Null, negative and non-integer versions are rejected. The original session, role and any required delegation are checked under the write lock. A successful 200 describes the committed step; read the latest state after a timeout or lost response before deciding whether to retry.

- `transition`: send `{"state":"Paused","expected_version":3}` with an optional `message`. The legacy `actor` string is ignored. Members can request only `Paused`, `Queued` and `Cancelled` on their own delegated personal Runs. The response is the updated Run; requesting `Queued` for a paused review restores `Reviewing`.
- `workflow`: administrators and static automation can send `action` (`advance` by default, `approve`, `request-changes`, `resolve-conflict`, `fail-health` or `rollback`), `human_approved` and `healthy` (both default false). These are state-machine inputs for unmanaged Runs, not evidence of PR approval, Git merge or deployment. Advancing `RollingBack` returns `{run,follow_up_task}`; the task, state, event and audit entry commit together. Other successful steps return the updated Run.

### Live takeover files

The list, file and commit operations use the original human session. Jewel checks current control and checkout ownership at admission, after queuing and before returning file data. Each commit read rechecks the lease and session. The Git pin transaction verifies the same actor and session before pinning; the response is authorized against the returned lease and original attempt. A signed-out request cannot detach a different live session's checkout. An already-sent worker save can still take effect. Inspect the file again after reconnecting. Request limits are 16 KiB for list, 1 MiB for file and 256 KiB for commit. A full queue returns 429; an HTTP wait timeout returns 504.

For a checked takeover of a running single Agent, poll `GET /api/v1/runs/{id}/takeover`. Only the signed-in holder sees `workspace: {takeover_id,attempt,base}` after the Linux worker confirms process shutdown and attaches the original checkout. An absent workspace is not permission to write. Group runs, older nodes and reacquiring a paused Run do not inherit a checkout.

`POST /api/v1/runs/{id}/takeover/list` takes `{takeover_id,attempt,path}` with `path:""` for the checkout root. The reply contains `path`, `items:[{name,directory}]` and `truncated` when more than 2048 entries exist. This is a filtered live directory, not a Git change list. Opening a listed file can still fail text, content or lease checks. To compare a file against the immutable checkout, add `compare:true` to a read-only file request. Its response adds `base` and `original` (null for a new file). An inaccessible or unsafe original is not treated as empty.

`POST /api/v1/runs/{id}/takeover/file` reads `{takeover_id,attempt,path}` or replaces the file when both `content` and `expected_sha256` are present. Returns `{path,content,sha256}` with `private, no-store`. Use the exact UTF-8 bytes including line endings. Only existing regular, non-linked text files up to 128 KiB within the Agent path policy are eligible. Unsupported or sensitive files return 422; a changed digest, attempt or lease returns 409. Re-read before retrying an uncertain write. A save is ephemeral. `workspace.ready` and `workspace.saved` events contain metadata, never file contents. The checkout and its worker slot are released on return, expiry, forced release, loss of authorization or disconnection.

`POST /api/v1/runs/{id}/takeover/commit` commits selected files **and returns the lease**. Send the current `workspace` fields, `files` (map of 1–16 paths to exact SHA-256 values), a single-line `message` (1–500 UTF-8 bytes) and optional `note` (≤20000 bytes). The server re-reads the selected files, checks their digests, and derives the author, parent and line statistics. Empty changes, binary files and unsupported inputs return 422. A stale selection, lease or branch returns 409. Success returns `{takeover,files}` with the human commit ID in `takeover.commit_id`. On an uncertain response check the takeover and `workspace.committed` event before retrying. Unselected edits are discarded.

The commit transaction sets `takeover.workspace_attempt` to the exact worker attempt. It remains available on the latest takeover after publication. On a lost reply, match both the lease ID and this attempt before displaying the recorded commit; another tab could have returned the same lease, so verify the contents. A legacy `commit_id` or `diff_summary` without `workspace_attempt` is self-reported, not a commit receipt. Old records are not inferred from log messages.

Only the new dispatch can adopt the recorded private commit. There is no immediate push to the PR branch. Successful Agent publication makes the human commit its parent and appends one checkpoint. Rework still compares against the original PR head. A plain return cannot select a Git parent. Reviewers see the combined patch, not the handoff prompt.

### Worktree playback

After the worker confirms the checked-out HEAD, `agent.checkout` carries `attempt` and `data.base` (full commit ID). Pair with the preceding `agent.assigned` and use the repository tree and blob endpoints with `ref_name` set to this ID. Group tools belong to the role prefix in `call_id`. Overlay only successful writes and edits up to the selected point in that attempt and role. A failed operation never supersedes an earlier successful one.

For native `edit`, the worker reads back UTF-8 text with normalized newlines and records `result.sha256` in `tool.result`. The server replays literal replacements on the pinned Git file or the previous result of that role. When the full text matches the digest, the edits endpoint returns `{attempt, base, role, path, content, sha256, ranges}` with `Cache-Control: private, no-store`. Ranges are inclusive, one-based post-edit line spans. A deletion anchors to a remaining adjacent line when possible. Use the result event sequence, not the request sequence. The snapshot is stored separately from SSE and checkpoint data.

Missing receipts, sensitive text, unsupported replacements, digest mismatches, old workers and size limits can leave no snapshot (404). Show the recorded fragment rather than a newer branch version. Limits: 128 KiB text, 1024 replacements per operation and 4 MiB of serialized snapshots per attempt. Successful `write` calls already carry full text in the request and return the path. These views cover native tools, not arbitrary shell changes.

### Live guidance

During `Working`, Run detail can include `guidance: {attempt, roles}` for a signed-in superadmin or the personal owner who dispatched the Run. Use the exact attempt and one listed role (`coder` for single; `planner`, `coder` or `tester` for groups). The worker lease and applicable use grant must remain valid. A group can be guided before the child starts; a role closes on its final Harness metrics. The independent reviewer is never a recipient.

Supply a fresh UUID `request_id` and 1–500 characters of single-line `text` (8 KiB request limit). The message is visible to Run readers. Invalid or potentially sensitive text returns 400 `guidance_invalid`. The write transaction checks the original session and current Run control before looking up a receipt. Repeating the same request for the same user and attempt returns its original sequence even after that attempt ends. Changed payload under that ID, unavailable target or exceeding eight messages across all roles in one attempt returns 409 `guidance_changed`.

`guidance.queued` carries `attempt`, `author` and `data: {role, text}`. The private Agent gateway adds ordered guidance as user input to each subsequent request for this role before budget authorization. A successful non-streaming JSON response records one `guidance.responded` event per newly included message with `data: {role, sequence}` referencing the queued event. This confirms a provider response, not compliance. A request already in flight cannot acknowledge newer messages. If there is no subsequent response before the attempt ends, no receipt is guaranteed. Guidance is not forwarded to another attempt on resume or rework. Use Run events or SSE for replay; these server events are separate from the worker checkpoint transcript.

### Human takeover

`GET /api/v1/runs/{id}` reports `can_control` for the caller and, while paused, `can_resume`. Check the latest lease as well: active leases block other transitions. Lease mutations require a signed-in user with control of the Run. A member may control only their own delegated dispatch. Static automation cannot take over, return or forcibly release a lease.

| Method | Path under `/api/v1/runs/{id}` | Contract |
|---|---|---|
| GET | `/takeover` | Latest `takeover` or `null`; status is `active`, `returned`, `expired` or `released` |
| POST | `/takeover` | `{ "lease_seconds": 1800, "expected": … }` (default 1800, range 1–86400); 201 returns `takeover.id` and pauses the Run if necessary |
| POST | `/takeover/return` | `{ "takeover_id": "…", "note": "…" }`; only the same user can return this exact active lease. Optional `note`, `diff_summary` and `commit_id` are user input, not verified Git evidence |
| POST | `/takeover/release` | Superadministrator only: `{ "takeover_id": "…", "reason": "…" }`. A trimmed reason of 1–2000 UTF-8 bytes is required and visible in the Run timeline |

For interactive confirmation, use `takeover_preview` from `GET /api/v1/runs/{id}` for a signed-in controller. Pass it unchanged as `expected` on acquisition and use a fresh preview on plain return. The server compares `state`, `state_version`, `return_state`, `rework_count`, the running `attempt` and the most recent lease ID (`previous_lease`, possibly null) in the write transaction. A mismatch yields 409 `takeover_changed`; reload and confirm again. Ordinary tool events do not invalidate the preview. Older clients may omit `expected` or its `state_version`, losing protection against state changes that return to the same state. Explicit null for either is invalid.

Lease reads use one authorized snapshot (`private, no-store`); writes recheck the original session and current privileges after acquiring the write lock. Request limits: acquire 4 KiB, return 256 KiB (`note` and `diff_summary` up to 20000 UTF-8 bytes each), release 16 KiB. All three return `{takeover}`; return and release use HTTP 200. If a receipt is missing or inconsistent, re-read the Run and lease before deciding whether to try again.

Omit `holder` on acquisition and return; if provided, it must match the authenticated username. A changed, expired or previously returned lease yields 409 `takeover_changed`. A legacy lease with no recorded user ID must expire or be released by an administrator. Expiry and forced release leave the Run paused, preserve its rework count and do not deliver a handoff to the Agent. A new lease may be acquired while paused. Lease-only events carry an audit reference to the same Run event sequence; expiry is attributed to `system`.

### Independent Agent review

When the Run has a pinned `reviewer`, each native publication queues a read-only model request with a separate context and Gateway token. Evidence includes the task, bounded patch, checkpoint usage, eligible group plan, target `AGENTS.md` when present, and advisory check counts for this exact Run, PR and source/target pair. Counts are a point-in-time snapshot; an empty map is not evidence of a passing test. No job names, commands, tool schemas or worker access are supplied. The reviewer emits `review.started` and `review.completed`; the latter includes `review_id`, `model_id`, `source_oid`, `target_oid`, `pull_request_id`, and `verdict`.

`GET /api/v1/pull-requests/{id}/reviews` returns the `jewel[reviewer]` entry with the serialized report in `body`: `{"verdict":"request_changes","findings":[{"severity":"error","file":"health.py","line":7,"message":"Missing coverage","suggestion":"Add a test"}],"confidence":0.96}`. A request for changes consumes the existing rework budget; escalation, invalid output, timeout or a revision change during review sends the Run to `NeedsHuman`. An Agent approval cannot satisfy a human signature. A merge attempted with human approval for a new target but an old Agent approval returns 409 and queues a fresh review.

### Path approvals

Both methods require the original human superadministrator session to remain valid inside the policy transaction. Successful responses are HTTP 200 with `Cache-Control: private, no-store`. The PUT envelope is limited to 256 KiB (including JSON escaping). The response increments the revision by one and returns sorted, deduplicated rules without comments. After a conflict or an uncertain write, read the current policy and compare it with the draft before attempting another update.

`GET` returns `{"revision":0,"rules":""}` for an unconfigured repository. `PUT` replaces all platform rules, for example `{"revision":0,"rules":"src/ @acme/reviewers\nCargo.lock @admin"}`. Use the last returned revision. Concurrent updates return 409 `path_policy_changed`; an empty rules string clears the platform rules. Changes are audited and platform reviewers are stored by user or team ID. Only human superadministrators and the personal repository owner can submit general PR reviews.

Platform rules also accept `@organization/team` in place of `@username`. A team must belong to the repository organization, hold an explicit read or write grant and have an eligible ordinary human member. Each matching team rule needs one current signer. Repository `.jewel/owners` files accept individuals only. Removing the signer, the team grant or organization membership retires the corresponding signatures permanently. Replacing the policy requires fresh team signatures. A missing team or signer blocks the affected paths until an eligible member signs or the administrator changes the policy.

`GET /api/v1/pull-requests/{id}/team-approval` returns `pr_id,edit_revision,policy_revision,assignment_revision,source_branch,target_branch,source_oid,target_oid,patch,files,items` for the open local PR. The diff compares the target to the proposed merge tree. Only matching assignments for the current member are shown. `POST` to the same endpoint with `{expected_revision,policy_revision,assignment_revision,source_oid,target_oid}` (4096 bytes maximum, `expected_revision` is the PR edit revision) signs these assignments and returns the updated snapshot. Echo the opaque `assignment_revision` from GET: a changed organization roster or assignment requires a fresh review. Both return 200 with `private, no-store`. Stale versions return 409; missing eligibility returns 403. Read back before retrying an uncertain write. A team item uses `username: "acme/reviewers"` and includes `signed_by` when approved. The signature does not create a general review, authorize a merge or give access to PR metadata or jobs.

One rule per line: an exact repository-relative file, a directory ending in `/`, or `*` for every path, then whitespace and one `@username`. Matching is case-sensitive. Blank lines and lines starting with `#` are ignored. Patterns cannot contain whitespace, backslashes, `.` or `..` components or other glob syntax. Each policy permits up to 128 distinct rules and 32 KiB of UTF-8; patterns are limited to 512 bytes. All matching reviewers must approve. Git rules from `.jewel/owners` in the target and prospective merge tree add to platform requirements. Editing or removing this file requires all reviewers named in either version. Malformed files, symlinks, ineligible reviewers or uninspectable changes block publication. Use a regular file and valid users before enabling this feature on an existing repository.

Open PR `/diff` includes `path_approvals.items` with `pattern`, `username`, `platform` and `approved`, or `invalid:true` / `conflict:true` if the check cannot be calculated. The gate compares the actual merge tree with the target (at most 10,000 UTF-8 paths and 1 MiB of NUL-delimited names), including both sides of renames, deletions, mode changes and binary files. The publishing transaction rechecks the latest non-comment decisions for the exact source and target, even after a successful automated test. Missing path signatures return 409 `path_approval_required` once the general review requirements pass. The merge audit records the satisfied rules.

Automatic candidates awaiting signatures retain their tested tree and report `awaiting_signatures:true`, `position:null`. They yield to other candidates until a decision, policy update, merge into the same target or retest wakes them. A changed base requires fresh review and testing. Use `/retest` for changes made outside the platform.

### Merge methods

Send the current `expected_revision` and both full Git IDs from the reviewed diff. `method` defaults to `merge` (ordered target and source parents). A human session on an ordinary local PR can also select `squash` (one commit with the PR title) or `rebase` (replay each commit onto the target). Both require the two IDs. Only `merge` accepts omission of both IDs for legacy callers. The request body limit is 4 KiB. Unknown methods or fields return 422. A stale revision, incomplete pair or changed head returns 409. The method is recorded in the intent and the merge audit. An approval covers the exact reviewed changes and PR version, not a particular history layout.

Rebase accepts 1–64 linear commits with UTF-8 commit objects up to 64 KiB each, including the rewritten versions. It preserves author, author date and message, replacing the committer and dropping signatures. Each step is a three-way merge. It must stay within the final reviewed paths and may only change `.jewel/owners` when producing the final tree. A conflict returns 409 with `paths`; unsupported history or a different final tree returns 409 `rebase_unavailable`. Two concurrent replay preparations are allowed. Jewel never switches methods on failure.

### Interrupted merges

The final approval check reserves the PR and target before Git publication. During this interval Jewel rejects competing merges into that target, review changes on the PR, Run controls, new deployment bindings and repository policy changes. If a merge request is interrupted, read the PR and `/diff` again after [reconciliation](OPERATIONS.md#interrupted-pr-merges). A recovered `pull_request.merged` audit retains the original `actor`, `source_oid`, `target_oid`, `tree_oid`, `merge_oid`, `path_approvals` and optional required `job_id`, with `recovered:true` and a unique `attempt`. An unpublished attempt produces `pull_request.merge_aborted`.

### Automatic merge pool

The default Task policy remains `human_required`. For an `auto` Task, bind distinct coder and reviewer profiles before creating the Run. A superadmin with a rotated password must POST `{"confirm":true,"command":["python3","test_health.py"],"held":true}` to the Run's `auto-merge` endpoint before dispatch. The command is a non-secret argument vector, runs on a worker and is immutable for this Run. A deployment token cannot confirm. A release binding is optional and separate.

`GET` returns 200 with `run_id` and `configuration` (null until confirmed). `POST` accepts at most 32 KiB of JSON, 1–64 arguments of at most 4096 UTF-8 bytes each, no NUL, and a nonblank program outside the reserved `__jewel_` prefix. `held` defaults to false. Confirmation requires a `Created` single or group Run. It rechecks the original session and administrator role under the write lock and records the audit event in the same transaction. Success returns 201 with the Run ID and saved configuration; a duplicate or ineligible confirmation returns 409. On an ambiguous response, read the current settings before deciding whether to retry.

The PR's `merge-pool` endpoint returns `{pr_id,run_id:null,candidate:null}` for manual PRs. For managed PRs it includes the current Run `state` and `held` flag even before approval or after the `candidate` has retired. A null candidate does not imply manual approval is allowed. Authorization, queue binding and candidate are read together. The candidate never includes the pinned command. All three successful responses use `Cache-Control: private, no-store`.

After Agent approval, the pool selects one candidate per repository and target. `position` starts at 1; held, failed and cancelled checks are skipped. An administrator can submit `comment` reviews with the current `source_oid`, `target_oid` and body `/hold`, `/unhold` or `/retest`. Retesting discards the previous result and retains the hold flag. Platform checks cannot be replaced by an explicit Job execution or retried via the Job API. A changed target requires a fresh review and check. The `merge.testing` Run event identifies the exact Git tree and Job. Manual merge is unavailable for a pool PR. Blocked paths, non-text files, deletions, conflicts or limits (16 paths and 256 KiB total resulting text) require human intervention.

### Repository checks on a pull request

Preview and manual submission return 413 `workflow file limit exceeded` above 32 workflow files, or 413 `changed path limit exceeded` above 10,000 paths or 1 MiB of NUL-delimited path names. Automatic discovery records `limit_exceeded` immediately without queuing a partial plan or retrying. `?results_only=true` can still read existing results without scanning definitions or paths.

`GET /api/v1/pull-requests/{id}/checks` returns `{pr_id,edit_revision,source_oid,target_oid,items,workflows,dispatch,discovery_pending}`. For an open PR, `workflow_changed` flags changes under `.jewel/workflows`, `.gitea/workflows` or `.github/workflows`. Discovery lists up to 32 regular `.yml` or `.yaml` files directly under those directories **at the target commit**, with `{path,matches,reason,jobs?,digest?}` for each. `matches` requires a matching `pull_request` trigger and a valid expanded plan, including pinned checkout and size constraints. `jobs` counts the expanded instances on a match. `digest` is the target file's SHA-256 on a match or `paths_mismatch`. `reason` is `event_mismatch`, `paths_mismatch`, a definition diagnostic, or null on success. An omitted `on` is valid for direct Job submissions; explicit `on: null` is invalid.

After Git discovery, one database snapshot checks the original session, personal namespace, PR identity, state, edit revision and branch names, then reads dispatch eligibility, results and any visible watch. A concurrent edit invalidates the snapshot (409). Check dispatch and watch creation each accept up to 16 KiB of JSON. Writes recheck the original session and permissions after taking the write lock. An approved watch outlives the session; each scan still requires the grant to be valid.

When the dispatching user opts into `auto_checks`, publishing the initial agent PR or a rework records the publication attempt and the actual source and target commits with the review transaction. Recovery uses the same record. Later publications supersede pending discovery for that Run. No existing Runs or imports are subscribed. While `discovery_pending` is true, keep polling even if `items` is empty. Both values come from the same database snapshot and are filtered by the current grant.

Discovery rechecks both branch tips and queues matching `pull_request` definitions as secret-free `presubmit` jobs under the original actor, subject to current permissions and review state. The combined limit is 256 instances and 8 MiB per publication; exceeding it schedules nothing. Each definition commits independently, with the same deduplication key as manual dispatch (PR, source, target, path). Invalid definitions do not block valid siblings. The `workflow.discovery` audit records `matched`, `no_match`, `stale`, `ineligible`, `invalid_definition`, `limit_exceeded` or `unavailable` (after five retries at 1, 2, 4, 8 and 16 seconds). `matched` does not report a test result. Use `items` for actual execution states.

`dispatch` is `closed`, `unlinked` (no eligible Run), `forbidden` (no current grant), `available` (implicit agent Run) or `select_run` (explicit history destination). It does not guarantee worker capacity. Use `?results_only=true` for status updates: it skips discovery, returns `workflows: []` and omits `workflow_changed` and `runs`. Only reuse a preview if both commit IDs still match. A merged PR reads its recorded revision pair. Imported PRs return 409.

`POST` to the same endpoint with `{path,source_oid,target_oid,expected_revision?,runner_server_id?,run_id?}` manually schedules one matching target definition for an open PR targeting the repository default branch. The caller must have the corresponding Job permission. Match `expected_revision` to the displayed PR and the preview's `edit_revision` as well as both commit IDs.

- For `agent/<run>` omit `run_id`. The branch must match the associated Run; there is no fallback to a manually chosen Run.
- For an ordinary branch, sign in as a human superadmin or a personal repository owner with worker use permission. `select_run` includes `runs` with the latest 50 `{id,title,state}` entries from this repository. Supply an explicit `run_id` from the same repository. This only selects where to store jobs and logs; it does not start an agent, change Run state, subscribe to events or bind a merge candidate. Changing the destination does not bypass duplicate detection.

The entire graph, check bindings and `workflow.requested` audit commit together. A stale pair or duplicate dispatch returns 409. A 201 returns `{pr_id,edit_revision,source_oid,target_oid,workflow,items}`. Check the revision, workflow path, instance count, unique job IDs and keys, destination Run and `presubmit` trust level before accepting the receipt. On an uncertain result, reread instead of replaying the POST. An active checkout must come first and cannot override `ref`: a narrow clone without checkout is followed by a detached checkout of the requested source commit. An unavailable commit fails the job. Retries reuse the plan; `/execute` cannot substitute another command. Only visible jobs for that PR and pair appear in GET `items` (`path`, `instance`, `job_id`, `run_id`, `state`, `attempts`, `finished_at`). These are advisory and cannot satisfy `Jewel required`. Paginated Run job summaries retain `check_pr_id`, `check_source_oid` and `check_target_oid` for these jobs even after the branches move.

`pull_request.paths` considers the diff from the unique merge base to the source, including deletions and both sides of a rename. Patterns are anchored at the repository root and case sensitive: `*` stays within one component, `**` as a whole component matches zero or more components. The last matching rule wins separately per file; `!` excludes. At least one file must remain included. Supply 1–64 patterns, at least one positive, each up to 256 bytes after `!`. `push` accepts the same filter syntax. `workflow_dispatch`, `jewel.merged` and `jewel.run` accept no parameters. Unknown options are rejected.

### Ordinary PR watches

`POST /api/v1/pull-requests/{id}/checks/watch` takes exactly `{run_id,path,source_oid,target_oid,expected_revision?}` and returns the new watch (201). Use the same human identity, same-repository history destination, edit revision and current pair required for manual ordinary checks. The PR must be open, local, from a non-`agent/` branch and target the default branch. Select one valid target `pull_request` definition; an initially filtered path is allowed. No implicit subscriptions. Stale previews, duplicate watches and the 32-watch per actor limit return 409. Only one watch per PR, including paused watches.

`GET` on the same URL returns `{watch}` without reading Git, even if a branch disappears. The watch is visible to its creator and human superadmins, otherwise null within the caller's namespace. `dispatch: select_run` includes this field in both full and results-only check responses. A watch contains `id,pr_id,run_id,path,digest,source_branch,target_branch,source_oid,target_oid,outcome,due,failures`. The digest pins the target definition (SHA-256). The nullable pair describes the last processed revision, not necessarily today's branch tips. On a lost POST response, reread before taking another action.

The first scan is due immediately, subsequent ones about 15 seconds after processing. Only the latest observed pair is checked; intermediate updates can coalesce, including during downtime. `queued`, `existing` (including a manual batch) and `filtered` advance the cursor; the check graph, cursor and scan audit commit atomically. These are secret-free advisory checks. Read `items` for job outcomes. Moving tips during planning prompt a fresh scan; temporary Git failures retry at 1, 2, 4, 8 and 16 seconds. `due` is a Unix timestamp or null for a paused watch (`changed`, `limit_exceeded`, `ineligible` or `unavailable`).

`POST /api/v1/pull-requests/{id}/checks/watch/{watch_id}/stop` by the creator or a human superadmin returns 200 `{stopped:true,pr_id,watch_id}`; a stale ID returns 404. Stop and re-enable to approve a new definition. Closing the PR, changing the actor's role or removing their last worker grant removes the subscription. Stopping discards unfinished scans and preserves already queued jobs under their existing access controls.

### Push checks

Only signed-in human superadmins can manage these subscriptions. They are disabled by default. A Run holds the results even after it ends.

For both push checks and UTC timers, GET reads current subscriptions and verifies the original session in one transaction after Git discovery. Responses use `Cache-Control: no-store`. Enabling and stopping verify that same session under the database writer lock. Enable requests are limited to 16 KiB of JSON (413 if larger). If an acknowledgement is missing or inconsistent, read the list before acting again. Logging out does not cancel a committed subscription.

- `GET /api/v1/runs/{id}/pushes` returns `{branch,revision,items,grants}`. Preview entries contain `{path,jobs}` or `{path,reason}` from the default branch. Each grant includes `pending` (all outstanding receipts), `unconfirmed` (waiting for proof of a Git update) and `retrying` (waiting after a read failure). The last two are subsets of `pending`. If discovery fails, `unavailable:true` replaces the branch and revision; existing grants remain removable.
- `POST /api/v1/runs/{id}/pushes` with exactly `{branch,revision,path,watch}` creates a grant (201). Use the preview values and one exact short branch name in `watch` (up to 255 UTF-8 bytes, no leading dash, excluding the default branch and `main`). Branch creation is supported. A stale preview, duplicate repository/branch/path or a 33rd grant on the repository returns 409. The definition's SHA-256, actor and preview version are recorded.
- `POST /api/v1/runs/{id}/pushes/{grant}/stop` returns `{stopped:true}` and drops pending receipts. A wrong Run or missing grant returns 404. Already queued jobs continue.

Only pushes by the enabling account via Git SSH or session-authenticated Smart HTTP qualify. Each receive snapshots grant IDs before accepting the pack. Git's `reference-transaction` hook reserves receipt order while refs are locked. Only confirmed branch creates and updates count. No tags, deletions, unchanged refs, static tokens, imports, internal publications or online edits. `push.paths` compares the old and new trees (empty tree for creation) with rename detection disabled. A filtered diff must fit 10,000 UTF-8 paths and 1 MiB. Checks use the approved default-branch definition, never YAML from the pushed branch.

`last_oid` and `outcome` report the most recently processed receipt: `queued`, `filtered`, `limit_exceeded` (too many workflow files or changed paths, or path names too large), `unavailable` (cannot read the target, definition or diff after five retries), `unconfirmed` (the proposed OID could not be verified as published), `changed` or `revoked`. The latter two pause the grant until removed and reauthorized. Limits skip only this receipt without retry. Read failures use persistent delays of 1, 2, 4, 8 and 16 seconds. Only the oldest outstanding receipt for each grant can advance; unrelated grants remain eligible. Secret-free `presubmit` jobs carry `push_branch` and `push_oid` and reject `/execute` overrides. Checkout detaches the pushed commit; if it has become unreachable, checkout can fail. Receipt consumption, jobs and `push.processed` audit commit together. Duplicate confirmations cannot enqueue twice. See [interrupted push checks](OPERATIONS.md#interrupted-push-checks) for recovery and retention.

### Dispatch-time checks

Every agent dispatch, including an empty POST, requires the original human session to remain valid when the database writer lock is acquired. The server rechecks administrator status or delegated worker access in that transaction. HTTP 202 with an empty body indicates acceptance. The web client waits up to 30 seconds and re-reads the Run on an uncertain response instead of repeating the dispatch.

Preview `GET /api/v1/runs/{id}/workflows?event=jewel.run` using the same credentials and response format as manual workflows below. Pass only the returned `branch` and `revision` in `run_checks` on the initial `POST /api/v1/runs/{id}/dispatch`. Omitting `run_checks` skips discovery. The server re-reads the default branch, builds all matching graphs and rechecks the tip before opening the write transaction. A stale preview or repeat dispatch returns 409. An unreadable or invalid definition, no match, or a combined plan above 256 jobs or 8 MiB prevents dispatch. Refresh the preview to see affected files.

The agent reservation, subscriptions, graphs and one `workflow.requested` audit per definition commit together. `agent.queued` records `run_checks` and `run_oid`. Jobs carry `run_oid`, are secret-free `presubmit` jobs, and cannot use `/execute` overrides. Checkout uses the previewed commit even if the agent later starts on a newer tip. These checks are independent of PR and deployment gates. Rework, resuming and restarting do not trigger another batch. If the response is lost, inspect the Run and its jobs.

### Manual repository workflows

`GET /api/v1/runs/{id}/workflows` requires a signed-in human superadmin or the personal repository owner with worker use rights. It reads the Run repository's default branch, using the same three directories and file limits as PR discovery. Returns `{branch,revision,items}`. Entries with `on: workflow_dispatch` include `{path,jobs}` (expanded count including skipped jobs). Invalid definitions show `{path,reason}`; valid unrelated triggers are omitted. The only query parameter is `event`: `workflow_dispatch` (default) or `jewel.run`. The original session and access are rechecked after Git discovery. Previews and launch receipts use `Cache-Control: no-store`.

`POST` to that endpoint with `{branch,revision,path,request_id}`. Use the preview's exact values and a fresh 32-digit hexadecimal ID for each intentional launch. A changed branch tip returns 409; refresh before resubmitting. A missing file returns 404. The server reads the definition from that revision, pins any checkout to it and enqueues a separate `presubmit` graph. No caller-supplied inputs, secrets, runner selection or `/execute` overrides. The Run is the log container; its state and PR checks do not change.

Requests over 16 KiB return 413. Success returns 201 `{workflow,items}`. Jobs carry `dispatch_oid` here and on subsequent job detail and Run job list reads. After a lost response, repeat the same request as the same user. The stored receipt returns the original job IDs in submission order with current states, even after the branch moves or disappears. Each request's session is checked in the receipt read and again inside the enqueue transaction if needed. Reusing the ID for different fields or another Run returns 409. Job creation, the receipt and `workflow.requested` audit (`trigger: workflow_dispatch`) commit together.

### Scheduled repository workflows

All three operations require a signed-in human superadmin. A repository file or an import alone never starts a timer.

- `GET /api/v1/runs/{id}/schedules` returns `{branch,revision,items,schedules}`. Default-branch candidates have `{path,cron,jobs}` or `{path,reason}`. If discovery fails, `unavailable:true` replaces the branch and revision, and existing timers for this Run remain removable.
- `POST /api/v1/runs/{id}/schedules` with exactly `{branch,revision,path}` from the preview returns 201 with the timer. A stale preview or existing timer for the same repository and path (including a paused one on another Run) returns 409. The timer records the original actor, branch, revision and SHA-256 `digest` of the workflow file. `due` and `last_at` are UTC slot times in Unix seconds; null `due` means paused.
- `POST /api/v1/runs/{id}/schedules/{schedule}/stop` removes that exact timer and returns `{stopped:true}`. A missing or mismatched ID returns 404. Previously queued jobs retain their normal lifecycle.

`on.schedule` must be a list of exactly one `{cron: string}`. Specify five UTC fields: minute (`*`, 0–59 or `*/N` for N=1–59), hour (`*` or 0–23), then `* * *`. Steps restart on the hour. No timezone keys, ranges, day selectors, lists or extra fields.

Each due slot rechecks the grant and definition. The scheduler pins any checkout to the sampled default-branch commit and queues secret-free `periodic` jobs with `schedule_oid` and `scheduled_at`; `/execute` overrides are denied. The graph, `schedule.tick` audit and next slot commit together. `outcome` is `queued`, `busy` (previous scheduled work still queued or running), `changed` (definition changed or unavailable) or `revoked` (authority lost). The last two pause the timer. A restart processes at most one overdue slot per timer and advances past the current time. The Run supplies job history even after it ends.

### Post-merge checks

Dispatch with `{"post_merge_checks":true}` or combine it with `"auto_checks":true`. A successful merge of this Run's agent PR into the default branch durably schedules discovery in the merge transaction, including recovery. Aborted merges, historical imports and existing Runs do not trigger it. The scheduler reads `on: jewel.merged` definitions from the **pre-merge target**. An active checkout must come first without a `ref` override. The worker clones the target branch and detaches at the exact recorded merge commit, failing if unavailable. The source branch is no longer needed.

The same aggregate limits, retry policy and discovery outcomes apply. Each definition can enqueue once per merged PR, independently from its PR checks. The original actor must still be a human superadmin at enqueue. These `postsubmit` jobs run without vault access by default, independently from deployment, and cannot be overridden via `/execute`. `GET /api/v1/runs/{id}/jobs` includes `post_merge_discovery` (`pending` or the final discovery outcome) once the merge is recorded. Each resulting job in the list and `GET /api/v1/jobs/{id}` carries `merge_oid`. Delegated members see neither these jobs nor this discovery receipt. PR `/checks` continues to show presubmits only. Audit records distinguish `trigger: jewel.merged` from `trigger: pull_request`.

### Post-merge access

The workflow vault, grant preview, grant creation at dispatch and revocation require a human superadmin session. The server checks the original session inside each vault or grant transaction, and again before returning the preview after reading Git. A different login for the same account cannot authorize an expired request. Logging out does not revoke an already committed grant. Vault writes accept up to 32 KiB of JSON (including escapes); the decoded value is limited to 4096 UTF-8 bytes. Malformed inputs return 400 without parser details, oversized requests return 413. After an uncertain write, read the metadata and compare revisions before retrying.

`GET /api/v1/runs/{id}/workflow-grant` returns `{branch,revision,items}`. Each candidate contains `path` and either `bindings` or `reason` (`invalid_definition` or `unavailable`). Valid definitions without references are omitted. Each binding specifies `{job,env,kind,name,scope,revision}`. The outer revision is the default-branch commit; each inner revision identifies a stored value. A matching repository value wins over its organization, then the instance. Resolution is by name **and** kind.

At first dispatch only, include `post_merge_checks:true` and `workflow_grant:{branch,revision,path,bindings}` for one candidate. Send the entire ordered array unchanged (1–128 bindings). Missing opt-in returns 400. A changed target, modified mapping, different precedence or stale value returns 409; refresh before confirming again. Grant, subscription and agent reservation commit together. No permission is inferred from a job label, a previous Run or the presence of a reference.

Repository YAML may use `jobs.<job>.secrets` with up to 16 environment names per job, each mapped to a single `${{ secrets.NAME }}` or `${{ vars.NAME }}`. Both names follow the vault naming rules. The workflow must include `jewel.merged`; overlapping workflow, job or step `env` keys are rejected. References never expand in stored plans. Only matching jobs at the authorized pre-merge target can receive values, and only if neither the PR diff nor the merge result touches a workflow directory. Other triggers, agents, checkout, direct YAML submissions and unrelated jobs have no access. See the [operator example](OPERATIONS.md#post-merge-access).

`GET /api/v1/runs/{id}/jobs?limit=25` includes `workflow_grant:{branch,revision,path,attached,revoked}` for human superadmins when a grant exists. `attached` indicates a job binding, not that a script read a value. Bound summaries carry `trusted:true`. These jobs require a dedicated managed `trusted` host with `job_env_pipe:1` in addition to the normal sandbox capabilities. Cancellation and retry require a human superadmin and `expected_version`; retry also requires a live grant. Rotation, removal, operator revocation or loss of administrator status permanently revoke the grant and cancel pending and running bound jobs. Values already delivered cannot be recalled. Audit events include `workflow.granted`, `workflow.values_opened`, `workflow.revoke_requested` and `workflow.revoked`.

### Job dispatch

`GET /api/v1/runs/{id}/jobs?limit=25` returns a private, non-cacheable page of job summaries, newest first by `(created_at,id)`. Supply `limit` (1–100, default 25), `level` (`presubmit`, `postsubmit`, `periodic`), or one cursor: `before` the last job ID for older rows, `after` the first for newer rows, or `focus` to start at a particular job (inclusive). Use `newer` and `older` for navigation. A cursor outside the visible filtered set returns the latest matching page with `missing:true`. The unparameterized endpoint retains its original full list and order.

`items` omits commands, environment, step environments and worker labels. `counts` by trust level, `queued` (any waiting job) and `workers` (distinct assigned servers with a started job) cover **all** visible jobs in that Run, independent of the filter or cursor. The page, totals and any `post_merge_discovery` come from the same read transaction. Delegated access is checked on every request.

Both list formats use `private, no-store`. Session validity, personal Run ownership, delegated job visibility and the returned records share one database snapshot. The compact format omits commands, environment and required labels. A static automation token does not receive `workflow_grant`.

For a direct `actions/checkout` with no `ref`, the default-branch generation is captured at enqueue. Switching the default invalidates subsequent retries, including force and group retries (`409`), even if the default is later switched back. Submit a fresh plan. An explicit checkout ref does not depend on the default generation.

`POST /api/v1/runs/{id}/jobs` accepts a YAML `workflow` string, optional `workflow_name`, `labels`, `runner_server_id` and `trust_level` (default `presubmit`). The request limit is 2 MiB. Members can submit only `presubmit`; direct submissions cannot bind vault secrets. Direct submissions and user-requested PR checks recheck the original session and current authorization after acquiring the write lock. The direct graph and its `workflow.requested` audit (`trigger: direct`, ordered job IDs, no commands or environment) commit together. `201` returns `{workflow,items}` in dependency order. A duplicate Job key in the same Run, even under another workflow name, returns `409 workflow_job_conflict`; no partial batch is visible. The expanded workflow is limited to 256 instances and 8 MiB of serialized plan fields. An include-only matrix creates just its listed combinations.

The submitted YAML is limited to 256 KiB. Each matrix row resolves `${{ matrix.axis }}` in `runs-on` (one label), `env`, `run` and checkout `ref`/`path`. Step env overrides job env, which overrides workflow env. In a script, substitutions must be nonempty and use only ASCII letters, digits or `_./:+-`; pass other data through env and quote shell variables. `if` on jobs and steps supports `true`, `false`, `success()` or a case-sensitive `matrix.axis == literal` / `!=` comparison, optionally inside `${{ }}`. Literals are quoted strings, booleans or integers. `success()` uses the normal dependency and step success gates.

A false job condition or no remaining steps produces a finished `skipped` row with zero attempts. This propagates to dependents of any skipped instance. Skipped jobs cannot be retried or manually executed (409). Unsupported expressions, actions, checkout options and `permissions` reject the entire plan. See [the sample workflow](../scripts/demo-service/.github/workflows/ci.yml). Submitting YAML directly does not subscribe to repository events and rejects nonempty job `secrets`.

For both Agent and Job claims, binding a release **before** the claim gives eligible workers in the target's `region` priority over workers elsewhere. Region labels ignore surrounding ASCII spaces and ASCII letter case. A blank label supplies no preference. This changes only the ranking within a Run or Job, never queue order, worker eligibility, or an explicit runner. Claims already held are not moved. A later automatic retry ranks the eligible workers again.

Both scheduled and explicit execution claim a ready, host-key-confirmed worker with all required labels and available capacity. An explicit `runner_server_id` restricts the candidate set. All instances of each dependency in the workflow must succeed. Each attempt owns one SSH channel and a fresh node directory. Heartbeats, log writes, checkout grants and completion require that exact running attempt. Checkout uses a repository-scoped read grant, revoked at clone completion or when leaving `running`. Workflow `env` values are stored configuration, not a secret store.

`GET /api/v1/jobs/{id}/attempts` returns `{job_id,run_id,state_version,attempts,items}` from one SQLite snapshot with `Cache-Control: private, no-store`. It rechecks the human superadmin session before looking up the job. Anonymous requests receive 401, members and automation receive 403, and an authorized lookup of a missing job returns 404. Compare all four header fields with the selected job before showing the rows.

Each row is `{attempt,server_id,name,role,claimed_at,ended_at,state,cross_region?}`. `attempt` starts at 1. The server ID, display name and role (`worker` or `trusted`) reflect the assignment at claim time. Timestamps are Unix seconds; `ended_at` is null while `running`. Final outcomes are `succeeded`, `failed`, `cancelled` or `requeued`. `requeued` means this attempt returned to the queue directly. Explicitly retrying a failed or cancelled job preserves that outcome. `attempts` counts all claims, including those before recording began. A shorter list indicates missing history; never infer an earlier worker from the current assignment. An empty list with `attempts:0` means no claim has taken place.

When present, `cross_region` is a boolean. `true` means the worker and the Run's bound deployment target had different configured regions when the worker claimed the job. `false` means the labels matched after SQLite `trim` and `NOCASE` comparison. Older claims, missing bindings and empty labels omit the field. Current settings never fill gaps or change past results. Region names and the target's identity are excluded.

`GET /api/v1/jobs/{id}/check-preview` returns JSON `{job_id,run_id,state_version,attempt,pr_id,source_oid,target_oid,html}` with `Cache-Control: private, no-store`. Match the first seven fields to the selected job's `id`, `run_id`, `state_version`, `attempts`, `check_pr_id`, `check_source_oid` and `check_target_oid`. The two full Git object IDs describe the checked pair, which may now be historical. The endpoint leaves the PR, job and deployment unchanged.

The controller rechecks the human session, job log access, ordinary worker assignment and job result in one SQLite read transaction. Anonymous callers receive 401; automation and unauthorized members receive 403. A missing or ineligible job, expired or ambiguous logs, invalid output or a missing final assignment gives 404. A successful presubmit PR check can [declare one page in stdout](OPERATIONS.md#preview-a-page-produced-by-a-pull-request-check). The response contains the retained, masked log text after the marker. Treat `html` as untrusted data. Never interpolate it into a page, serve it as HTML, or use it to authorize a merge.

When a [workflow batch reaches its parallel job limit](OPERATIONS.md#parallel-jobs-per-workflow), eligible siblings stay queued. `POST /api/v1/jobs/{id}/execute` returns 409 `job_not_claimable` without incrementing attempts or the state version. Other scheduling conflicts can return the same response. Refresh the job before deciding whether to retry.

All Job trust levels require `last_probe.node.job_sandbox: 1` and `last_probe.node.job_deadline: 1`. Without both, jobs remain queued until workflow expiry and manual claims return 409. The node repeats the check at attempt start. One `actions/checkout` may run as the first active step. The node clones without checkout, then materializes files offline after revocation. Commands run in `/work` or `/work/<checkout path>` (default `/work/repo`), with a fresh `/tmp` per command and `JEWEL_JOB_ATTEMPT` set by the node. `POST /api/v1/jobs/{id}/execute` rejects `allow_secrets:true` (403) and explicit non-null `cwd` (400), and discards caller environment overrides. Declaring `postsubmit` does not authorize access to credentials.

`timeout-minutes` takes an integer from 1 through 360 at either level:

```yaml
timeout-minutes: 45  # Jewel extension: entire graph, including queue time and retries
jobs:
  verify:
    timeout-minutes: 5  # per attempt, including connection, checkout and all steps
    steps:
      - uses: actions/checkout@v7
      - run: python3 -m unittest
```

The defaults are 360 minutes per graph and 30 minutes per attempt. Each command still has a separate 600-second cap. Job responses include `timeout_minutes`, `workflow_deadline` and `attempt_deadline` (UTC Unix seconds, nullable for historical data or no current attempt). The attempt deadline is the earlier of the two limits. `job timeout` fails that attempt without automatic retry; an explicit retry needs both attempts and workflow time left. `workflow timeout` fails all remaining queued and running jobs, including blocked dependencies, and prevents retry (409). Expiration records `job.timed_out` once per affected Job and prevents late results, logs or checkout grants. Neither heartbeats nor service restarts extend a deadline.

### Cancelling and retrying jobs

Job details, previews and controls recheck the original human session and current privileges in the transaction that reads or updates the job. Members need a job delegated to them and a current worker grant. The automation token can read details and operate on ordinary jobs. Controlling a trusted job requires a human superadmin. Successful responses are private and not cached. Single-job writes accept at most 4 KiB; group writes accept 32 KiB.

Job records carry an integer `state_version`. Send `{"expected_version": 0}` (using the version actually displayed) to `POST /api/v1/jobs/{id}/cancel` or `/retry`. The legacy `/state` endpoint requires the same guard with `state:"cancelled"`. A missing or null version in a JSON object, or an empty cancellation request, returns 428 `job_version_required`. An intervening state change returns 409, even if the job was cancelled and queued again before its first attempt. Re-read the job before deciding whether to act again. Heartbeats do not invalidate the version.

For `/execute`, send e.g. `{"expected_version":0,"argv":["python3","--version"]}` (32 KiB JSON; 1–256 nonempty arguments without NUL). Only queued inline jobs can accept this one-attempt override. Protected plans, stale versions, unmet prerequisites and unavailable capacity return 409; an otherwise eligible job without a version returns 428. The original session, live delegation, worker selection, claim and `job.execute` audit share a write transaction. The override is not stored in the audit or reused by the scheduler. Normal retries use the original plan.

HTTP 200 returns `{job,result:{status,stdout,stderr}}`; inspect `status` for command failure. Output is private and requires renewed access checks on the original session. A disconnect does not cancel the attempt. After a lost reply or 502 `job_execution_interrupted`, read the job and its logs before acting again.

Cancellation applies to queued or running jobs. A retry requeues the saved plan without resetting the attempt count or extending the workflow deadline. `force:true` only labels the audit event; it does not override these limits or the `/retest` requirement for platform checks. A successful response contains the updated job, including any pinned dispatch or merge revision. The state change, checkout revocation and operator audit commit together.

For a failed or cancelled job with `grouped:true` in paged history, GET `/api/v1/jobs/{id}/retry-group`. `expected` is the ordered list of `{id,state_version}` for **every** job in that invocation (2–256), even outside the current page. `targets` lists only failed and cancelled jobs, with `job_key`, `state`, `attempts`, `max_attempts`, `trusted` and the same identity fields. The response is private and not cached. Historical jobs without an invocation ID, singletons and platform checks have no group preview.

POST `{"expected":[...],"target_ids":[...]}` to the same URL with the exact version vector and the IDs of the displayed targets, both in preview order (ascending job ID). A missing entry, reordered list, changed sibling, expired workflow or exhausted target returns 409 with no changes. Legacy clients may omit `target_ids` to retry all eligible targets using only the version vector; explicit `null` is invalid. Every member must still be authorized (403); a group containing trusted jobs requires a signed-in human superadmin and live bindings.

Success returns HTTP 200 and `{"queued":[{"id":"…","state_version":3},...]}` for the retried jobs only. Each version advances by one. Individual `job.retry` and collective `workflow.retry` audit entries commit with the updates. Plans, pinned commits, logs, dependency gates, remaining attempts and deadlines are preserved. Successful, skipped, queued and running siblings are left alone. A new invocation of the same workflow has a separate graph. If the receipt is missing or inconsistent, refresh history before deciding whether to retry.

### Ordinary pull request changes

Read `edit_revision` from the PR. A signed-in human personal owner or instance superadmin who has completed the initial password change can PATCH `/api/v1/pull-requests/{id}` using one of these JSON bodies:

```json
{"action":"edit","expected_revision":0,"title":"Handle empty files","body":"Include a regression test."}
```
```json
{"action":"close","expected_revision":1}
```
```json
{"action":"reopen","expected_revision":2}
```

Edit and close require `open`; reopen requires `closed`. Edit replaces both fields. The title must be nonblank and at most 200 UTF-8 bytes, the body at most 100,000 bytes. Unknown fields are rejected. Success returns the updated PR (200) with an incremented revision. Stale revisions, no change, invalid state, import history, `agent/` sources, Agent bindings and pending merges return 409 `pull_request_changed`. Fetch the latest PR before deciding whether to resubmit. Closing removes the automatic check watch; reopening does not restore it. Existing jobs stay associated with the original Git pair.

### Review and conflict handling

When Git detects a conflict during the merge preview, `/diff` includes
`path_approvals:{"conflict":true,"paths":[...]}`. These are display hints for
the returned pair of commits, limited to 64 paths of 512 characters each.
The list can be empty or incomplete. It is not a list of lines to edit or a
substitute for checking the merge result. A rebase can also fail at an
intermediate commit even if this preview is clean.

Send the displayed PR's `edit_revision` as `expected_revision` on reviews (including inline comments), merges, manual checks and new watches. For these POSTs, omission means zero for compatibility. PATCH always needs an explicit revision. Migrated PRs and reviews start at zero. Only decisions with the current edit revision **and** the current source and target commit IDs count for general and path approval. Old reviews remain visible in history. An edit or close/reopen invalidates both approvals and requests for changes even if neither branch moved.

`GET /api/v1/pull-requests/{id}/diff` returns `pr_id`, `edit_revision`, `source_branch`, `target_branch`, `source_oid`, `target_oid`, the unified `patch` (up to 2 MiB) and ordered `files` with `{path,start,additions,deletions,binary}`. `path` is the unquoted UTF-8 Git path. `start` is the zero-based line index in `patch`; stop before the next file's `start` or at the end. Renames appear as deletion and addition. A file type change can include two Git headers in one entry. Empty diffs have no entries. The reader rejects oversized output rather than returning a partial patch.

The server checks the original caller before Git inspection and again before returning a diff. A PR edited, closed, reopened or merged during inspection returns 409. Match the PR ID, edit revision and both branches against the displayed detail before enabling review. Successful PR list, detail, diff, review, create, edit and merge responses use `Cache-Control: private, no-store`.

For example, to comment on an added line, POST `{"source_oid":"<source commit>","target_oid":"<target commit>","decision":"comment","body":"Check the empty input case.","anchor":{"path":"src/lib.rs","side":"source","line":7}}` to `/reviews` with both exact OIDs from `/diff`. Use `target` for deleted lines. Lines are 1-based in the corresponding file, not offsets into the patch. A stale pair returns 409; an invalid position, binary file, unchanged line, blank body or anchored approval/rejection returns 422. Anchored comments never execute pool commands. The review list includes the anchor and both revisions; only show a note inline when **both** match the displayed diff. The audit record identifies the review, actor, pair and inline flag without copying the comment text.

To flag a specific problem, add `"annotation":{"severity":"warning","suggestion":"Add an empty-input test."}` to that inline comment. Severity is `info`, `warning`, `error` or `critical`. The optional suggestion is plain text (up to 2000 UTF-8 bytes, no NUL). Unknown fields, an invalid annotation or an annotation without an anchor return 422. Even a critical comment does not block merging, trigger rework or apply a patch.

The created review and history expose `findings:[{severity,file,line,message,suggestion}]`. For human annotations there is one entry: `file` and `line` come from the verified anchor, `message` from `body`, and the side from `anchor.side`. The audit includes severity but omits the suggestion. Ordinary comments omit `findings`. Valid independent reviewer reports expose up to 32 source-side findings and `confidence` (0–1), retaining their original JSON `body`. Never infer an independent report from comment text.

For a PR from `agent/<run_id>` into the same repository's default branch, a `request_changes` review while `Reviewing` sends the Run to `Rework`. Its event references the review and both Git revisions. Concurrent rejections in the same review round spend one attempt. A reviewed merge that conflicts returns HTTP 409 with `{"error":"merge conflict","paths":[...]}` (up to 64 paths, 512 characters each). Both branches and the open PR are preserved. Run events record `MergeConflict` and then `Rework`, or `NeedsHuman` if the Task's shared rework budget is exhausted. A changed branch requires fresh approval.

### Job artifact transfers

GET `/api/v1/jobs/{id}/artifacts` returns `items` for this job. A signed-in human superadmin also receives `workflow_usage` when at least one limit applies. Each enabled limit adds a pair of integers to the same SQLite snapshot. `running` and `parallel_limit` count concurrent jobs across the batch; `artifact_bytes` and `artifact_limit_bytes` include pending reservations in batch usage. Jobs without a batch ID have only individual artifact accounting. Usage can exceed a reduced limit. Members and API tokens receive only `items`, subject to their existing job access. Responses are `private, no-store`.

When a [workspace budget](OPERATIONS.md#workspace-budget-per-workflow) applies, `workflow_usage` also includes `workspace_limit_bytes` and `workspace_per_slot_bytes` alongside `running` and `parallel_limit`. The first is the configured batch allowance in whole MiB expressed as bytes. The second is `floor(workspace_limit_bytes / parallel_limit)`, from 1048576 to 2147483648 bytes inclusive. Neither value reports disk usage. Disabled budgets and jobs without a batch ID omit both fields.

For those batches the controller includes the per-slot integer as `workspace_limit_bytes` in `sandbox.open` and requires an exact match in the worker result before issuing a Git token or sending commands or trusted values. Clients cannot set this parameter through manual execution. On a failed node capacity check, the command status is `-2`, the job records `workspace limit`, and automatic retries stop. The node samples the workspace throughout checkout and execution and checks it at step completion.

```json
{"items":[],"workflow_usage":{"running":2,"parallel_limit":2,"artifact_bytes":524289,"artifact_limit_bytes":1048576}}
```

POST one JSON chunk at a time to `/api/v1/jobs/{id}/artifacts`. The outer request limit is 2 MiB **including** Base64 and JSON. `encoding` is `identity` (default) or `zstd` before Base64. Each decoded chunk must contain 1–4194304 bytes within `total_size` (1–4294967296 bytes). `offset` starts at zero. `name` is a nonblank basename of at most 255 UTF-8 bytes. `media_type` defaults to `application/octet-stream` and `retention_days` to 30 (1–3650). Send `complete:true` to request verification and publication; the default is false. A 200 returns `{artifact,transfer:{digest,received,complete}}`. `received` is the staged file length, not proof that all earlier ranges were received. Only final verification publishes a binding.

The server rechecks the original session, delegation, runner and Job version when recording the upload intent and when accepting the reply. A rejected or missing receipt cannot grant download access. On `409 artifact_job_changed`, reread the Job and its artifact list before deciding whether to upload again. A lost reply may leave a file on the worker until cleanup.

HTTP 507 `workflow_artifact_quota_exceeded` indicates the [workflow batch quota](OPERATIONS.md#artifact-quota-per-workflow) would be exceeded. The controller reserves `total_size` per digest and worker, including unfinished copies. The rejected chunk is never sent to the worker and does not extend retention. Changing the chunk size does not change the reservation. HTTP 507 `artifact_storage_full` indicates a separate worker storage refusal.

GET `/api/v1/jobs/{id}/artifacts/{digest}?offset=0&length=262144` returns `{digest,offset,total_size,data,complete}`. `length` defaults to 4194304 bytes (range 1–4194304). At EOF the response has empty Base64 `data` and `complete:true`. The controller rechecks access to the original worker before and after the read and rejects changed bindings (`409 artifact_source_changed`) and invalid replies (502). Successful transfers use `Cache-Control: private, no-store`.

Verify SHA-256 over all decoded bytes before using a file. The controller can check the entire hash only when a single response contains the entire file. In a secure browser context, the Job panel reads 256 KiB ranges and suggests `jewel-<digest>.bin`. Up to 32 MiB it buffers the bytes and verifies them with Web Crypto. Above 32 MiB through 4 GiB it requires `showSaveFilePicker`, hashes each range incrementally and commits the temporary write only after verifying the full length and SHA-256. On other browsers use the API for large files.

On a temporary read failure, select **Resume** in the same panel to retry
the first unwritten byte range. Optional [encrypted progress](OPERATIONS.md#save-a-large-job-artifact)
also allows a fresh save in the original tab within 24 hours. The cursor
is scoped to the authenticated session, job ID and state version, digest,
length and creation timestamp. The browser keeps only full 256 KiB blocks,
always excluding the last range. It requires a successful authenticated
read of the next missing range before replaying any prefix into the new
writer. No server-side download session or new endpoint is required.
The destination is committed only after verifying the complete file.

### Event replay

The JSON event, log and artifact lists return `{items:[...]}` with `Cache-Control: private, no-store`. Artifact metadata appears once per digest even when several names bind the same content. Its order is first binding time, then digest. Members must still own the personal Run and have a live delegation for the Job when reading its logs or artifacts.

Both replay streams check the original session and current access in the same read transaction as each page (up to 16 records), including idle polls. The first check precedes HTTP 200. Logout, expiry or loss of access closes the stream at a subsequent check; already buffered records can still arrive. A different session for the same account cannot keep the old stream alive. Resume only after checking the new session's access.

Run events and Job logs use their persisted `sequence` as the SSE `id`, starting at `0`. Use `?after=N` for an exclusive cursor. On reconnect a nonempty `Last-Event-ID` header takes precedence over `after` and must be a nonnegative integer. The server drains historical pages before waiting for new records. SSE responses send `X-Accel-Buffering: no` and `Cache-Control: private, no-store, no-transform`. Disable response buffering for these routes if your proxy ignores the upstream hint; otherwise the last frame may not arrive until a heartbeat.

Job log records in both JSON and SSE include `attempt`, the one-based claim number within `job_id`. The controller checks the active claim and stamps the segment in one SQLite statement. Legacy output carries `attempt: null`, even when an assignment exists. Older servers may omit the field. Treat both cases as unknown. A claim can produce no output. To display one attempt, advance the shared sequence cursor for every complete record and filter locally. This uses the existing log permission. Looking up the matching worker in `/jobs/{id}/attempts` separately requires a human superadmin session.

Job logs only: when retention expires earlier segments, JSON and SSE return a persisted boundary `{job_id, sequence, attempt:null, stream:"expired", content:"", created_at}` at the next unused sequence. `created_at` is the cleanup time. For the selected job, discard earlier displayed segments and advance to this boundary even across a gap. A cursor equal to the boundary skips it. Later attempts continue with increasing IDs. Treat other gaps as incomplete delivery and resume from the last complete frame. Workers cannot append this reserved stream.

The web client advances only after delivering complete, contiguous records with one matching SSE `id` and, for Job logs, the selected `job_id`. It ignores repeated records, reconnects from the last delivered sequence on gaps, truncation or 45 seconds without data or keep-alives, and retries after 1–30 seconds or immediately when connectivity returns. HTTP 400/401/403/404 stop the subscription and clear the affected Run detail or Job logs and artifact panel. Import progress uses snapshots numbered from 1, not a persisted history of intermediate states.

New `run.created` and `run.transition` audit rows reference the exact event (including its reason) by `run_id` and `sequence`. The server records the authenticated user ID, `api-token` for static automation or `system` for background schedulers. Treat the message as user content, not proof of who performed the action. `pull_request.reviewed` records the review ID, decision and revision pair; `pull_request.merged` records the merge actor separately from the approver. Existing rows without attribution remain historical.

### Managed releases

Set `deploy.require_approval: true` in the default branch's `.jewel/jewel.yml` to require a decision for every new managed binding. The field is a boolean and defaults to false. Neither omission nor explicit false in the request can override a true repository policy. Unknown keys directly under `deploy` are rejected. The standalone `/plan` response reports the YAML setting beside `plan`; standalone administrator operations are separate from managed releases.

`POST /api/v1/deployments/{id}/plan` maps `deploy.timeout_seconds` (1–86400, default 1800) to `plan.timeout_seconds`. It maps `health` and `rollback_health` to `health_check` and `rollback_health_check`. Both support the same flat fields for `http`, `tcp` and `command`:

| Field | Default | Constraint |
|---|---:|---|
| `attempts` | 3 | 1–30 total probes, including the first |
| `consecutive_successes` | 1 | 1–`attempts`; any failure resets the streak |
| `interval_ms` | 100 | 100–60000 between the end of a probe and the next start |
| `timeout_ms` | 5000 | 1–60000 for TCP or HTTP, 1–600000 for command |

The node stops once the required streak is reached or becomes impossible. HTTP uses one time budget for connection, request and response. Generated plans require `node.info.deployment_policy=1` before archive transfer. A manual `/execute` plan without a deadline and using default retry settings remains compatible with legacy nodes. An unsupported policy returns 409 before claiming a manual deployment. Malformed policy values return 400 after JSON decoding.

Preview the ready `deploy` target with `POST …/release/preview`. The private, non-cacheable response contains `expected:{server_id,branch,revision,config_digest}`, `strategy`, `steps` and `rollback_steps` (counts), `timeout_seconds`, repository `require_approval`, `transport`, `archive_bytes` and `estimate`. A usable probe gives `{probed_at,link:{rtt_us,bytes_per_second},wire_bytes,estimate_ms}`; otherwise `estimate` is null. These numbers assume the current default-branch commit and an empty target cache. The server allows two concurrent previews (429 when busy), at most 64 MiB of tar data (413) and 30 seconds for archive and snapshot generation (504).

`transport` defaults to `relay`. For `{"server_id":"…","transport":"git-build"}`, the response also includes `expected.transport:"git-build"`. Only a human superadmin can select Git (403); a missing `node.git_build:1` probe returns 409. The snapshot includes **all** tracked objects at this commit, even files excluded from tar by `export-ignore`. More than 32,768 objects or 10 MiB of uncompressed objects returns 413. Its estimate counts raw bundle bytes and four round trips per chunk. Binding and execution check authority and node capability again. A demotion invalidates the original Git grant permanently. The binding and deployment detail report the selected transport.

Upgraded Linux nodes return RPC error `-32011` if Git staging would exceed 256 MiB, the shared `artifacts` budget (default 8 GiB) is invalid or would be exceeded, or the estimated write would leave less than 1 GiB free. The deployment fails before execution with `deployment staging quota or disk reserve exceeded`. The artifact budget covers job uploads, relay partials and final archives from either transport. Already verified archives can be reused at capacity. A full 512 MiB Git cache only prevents caching a new base. Preview does not reserve target storage.

`"transport":"auto"` is a human-superadmin preview option only. When both methods are available, `estimate.comparison` contains `relay` and `git-build`, each with `wire_bytes` and `estimate_ms`. The faster estimate wins. A tie, missing link sample, unsupported node or oversized Git snapshot selects relay. The response `transport` and `expected` describe only the selected method. Review the scope and send back that exact `expected`; `expected.transport:"auto"` is rejected (422). A future probe or merge cannot silently enable Git on a relay binding.

Send the complete `expected` object back unchanged on bind. A different target, default branch, commit or config digest returns 409 `release_preview_changed`; refresh and review again. Legacy clients may omit `expected` for `script`, `systemd` or `compose`; null or an incomplete object returns 422. Neither a preview nor an estimate reserves a target or grants permission.

For `strategy:"compose_digest"`, only a signed-in human superadmin can preview or bind. The preview includes `digest_images:{service,image,rollback_image}` with both full manifest references, one forward step, one rollback step and `require_approval:true`. Check both references, then bind with the original `expected` (409 if omitted). Do not submit `digest_images` in the request (422). The binding transaction records the pair in `release.bound`. Approval after merge is mandatory even if the client requests `false`.

Preview and binding require numeric `1` for `compose_digest`, `compose_preflight`, `deployment_policy` and `port_audit` on the target probe (409 with `compose_digest_unavailable` in the diagnostic). Execution checks the live SSH node before transfer. The [offline switch](OPERATIONS.md#switch-a-single-compose-service-by-digest) uses the existing archive or Git transport and never sends registry credentials. Preview does not inspect the target cache. Standalone `/deployments/{id}/plan` rejects this strategy and `/execute` rejects the internal switch operation (400).

Preview accepts up to 4 KiB and binding up to 16 KiB. Both require the original human session. Preview rechecks the caller, repository and target after cost estimation. Binding holds the reviewed direct branch at its commit while the write transaction verifies the session, role, repository generation, target and applicable permissions, then stores the binding, optional Git grant and audit together. All three success responses use `private, no-store`. Automation may read the binding but cannot preview or bind. If a binding reply is lost or inconsistent, read `GET …/release` before deciding what to do; never replay the write automatically.

Bind a ready `deploy` target before merging `agent/<run_id>` into the repository's default branch. Binding pins the SHA-256 digest of `.jewel/jewel.yml` on the default branch. The plan requires a health check, rollback commands and a rollback health check. A change to that file stops delivery. After review and merge, poll the binding (`bound` → optional `awaiting_approval` → `queued` → `transferring` → `executing` → `finished`) and read the Run for the result. Manual state changes, execution, cancellation and renewal through the standalone deployment API are rejected for managed deployments.

The target receives a Git tar archive (up to 64 MiB) under its node state directory at `artifacts/$JEWEL_ARCHIVE_SHA256`. Commands receive that digest, `JEWEL_REVISION` and `JEWEL_ROLLBACK_REVISION` (empty on first delivery). The deployment commands must install the archive and preserve the last healthy revision. A verified rollback ends in `RolledBack`; a failed rollback or delivery requires human intervention. Read `follow_up_task_id` for the failed revision and diagnostic context. See `scripts/demo-service/.jewel/jewel.yml` and `scripts/demo-release.py` for the isolated demo.

The controller reconnects with `deploy.reconcile` using the deployment ID, plan ID and revision. A missing journal is fenced against delayed delivery. A missing journal or a lost executor on an active managed plan returns `interrupted` and requires inspection. The controller also recognizes the previous node's explicit manual-verification diagnostics. Upgrade the node for per-action evidence. An optional `pending_action` has `phase` (`deploy`, `verify`, `rollback`, `verify_rollback`) and a `step` ID for commands. It records intent, not proof of execution. `completed_steps` and optional `completed_rollback_steps` record successful commands in order. The node checks the lease during forward commands and health checks, and refuses to extend expired or ownerless leases. A live executor can roll back on cancellation, lease expiry or step failure even before verification. The journal's `failure_phase` distinguishes `deploy` from `verify`. A standalone `cancel` can return `cancelling`; use `status` to observe `rolling_back`, `rolled_back` or failure. Only configure rollback steps that are safe after a partially executed deployment.

Fine-grained repository permissions across all API endpoints and complete per-user
audit attribution remain pending.
