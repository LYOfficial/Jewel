# Security model and current hardening

SSH enrollment uses a verified host fingerprint before sending the one-time
login. The forge installs a separate Ed25519 public key in the account's
`~/.ssh/authorized_keys` and authenticates again before saving the server,
encrypted dedicated key and audit entry together. The one-time login never
saves a password, inline key or passphrase. Explicit imports and generated
keys in the personal vault are separately encrypted using the master key,
with the owner and key IDs as authenticated data. Only the owner can select
or remove a key; the API never exports private material. Removing it does
not remove remote public keys or affect existing dedicated connections.
Identity discovery, registration and key import reject unexpected fields
and suppress JSON parser diagnostics in responses: even a field name or
invalid login method can contain a misplaced credential. An explicit null
login cannot fall back to registration with a local key file.

Vault operations bind the original request actor to the exact unexpired
human session inside the transaction. Decryption for enrollment also requires
current superadmin rights. A key-use audit records access to the bootstrap
credential, not successful enrollment. The controller rechecks the original
session, host isolation, name and any selected key ID before SSH login, before
remote mutation and at registration commit. Network I/O holds no database lock.
Use TLS or a local tunnel for the
browser and API, and disable request body logging at the reverse proxy.
After a crash or uncertain enrollment, reconcile the server ID, host and
dedicated public key before removing an unused line on the host. Never select a
line for deletion by its `jewel-<server-id>` comment alone.

Fingerprint discovery checks the original administrator session before SSH
and before returning the fingerprint. Manual probe results and history require
current management or operator rights. Node installation and updates recheck
management after platform and digest inspection; Docker requests recheck
operator rights after capability discovery. Each admission audit commits with
the session, role, host pin and lifecycle checks. Losing access later can hide
the result but does not undo an admitted operation. Scheduled checks are
independent of human sessions. Dedicated key rotation and removal also check
the exact login before reading encrypted keys and at every durable transition,
including after SSH authentication and before editing `authorized_keys`.

For a root SSH worker, protect the controller and its managed key as root
access to the host. Restrict management rights and trust the host OS, APT
sources and bundled node. Only a human superadmin can explicitly prepare an
idle, unschedulable worker. The controller checks the host pin, role, key,
session and dispatch state both before connecting and after verifying the
installed node digest. The fixed SSH script accepts no caller-supplied command,
package, user or path. Preparation and subsequent capability checks are audited.

The Linux worker entry point verifies the root-owned identity marker, system
UID/GID, private home and non-login shell before starting runtime threads. It
sets `no_new_privs`, clears supplementary groups, changes real, effective and
saved IDs and replaces the environment. Each root worker channel requires an
explicit positive `worker.identity` response before workload RPCs. Old nodes
and missing identities only allow diagnostics; malformed replies fail closed.
Sandbox checks run as the execution account. This mode does not apply to
deployment servers. Keep trusted workers separate from ordinary workers.

The disposable Compose acceptance run checks its own generated credentials and
fixture markers in API responses, joined job logs, checkpoints, service logs,
SQLite/WAL and node user/temporary files. It also checks for persistent Docker
login files. These checks cover known values and key formats, not arbitrary
secrets. The offline OAuth and import fixtures check their own credentials.

The main Compose workflow scans the `docker save` archive before uploading it.
It verifies the scanner download, uses a fresh Trivy database (maximum age
48 hours), compares the image ID and checks the runtime package inventory.
Any HIGH or CRITICAL match, including one without a published fix, blocks the
image. A missing report, unsupported OS, database failure or scanner error also
blocks publication. The pinned Alpine 3.25 series has an explicit support cutoff
because Trivy can treat an unknown release as supported. Review that cutoff and
the package checks together with any base upgrade. This gate covers recognized
packages in the runtime image; Rust and Web dependencies require separate checks.

## Boundaries

* Human sign-in returns a bearer token. Only its hash is persisted by Jewel;
  the Web client keeps the token in origin-local storage and sends it explicitly.
  No authentication cookies are issued or accepted. Do not serve untrusted
  scripts or applications on the forge origin. Cross-origin CORS access is not
  granted. API and Git writes with Fetch Metadata require `same-origin`;
  non-browser clients without this header still need normal authentication.
  Sign-out revokes the current session. Password changes revoke other sessions,
  including concurrent logins verified against the previous password.
* The password login window is local to one process. It permits five pending
  or failed attempts per exact username and 60 in total over 60 seconds.
  Success clears the account window; restart clears all windows. Two Argon2
  operations may run concurrently, including password changes. A full pool
  returns 429. The application does not infer client addresses from forwarding
  headers. Enforce per-client limits at the trusted reverse proxy as well.
* Model credentials, OAuth client secrets, ACME accounts and proxy certificate material are encrypted
  with the store master key. The API omits secrets from read responses.
* [Registry pull credentials](API.md#registry-pull-credentials) use one encrypted
  envelope for username and token, authenticated against the exact repository,
  internal ID and credential version. The catalog is human-superadmin only.
  Writes authenticate existing registry envelopes and check the same credential
  samples as `doctor` before mutation. Listing metadata does not validate the
  key or contact the provider. The path and operation ID are audit metadata;
  never put secrets in either. Removing an entry cannot revoke a provider token
  or erase earlier backups.
* [Digest-pinned pre-pulls](OPERATIONS.md#pre-pull-an-image-by-digest) require
  separate local authorization for a server UUID, host key and exact repository.
  The trust boundary includes the SSH account, node binary, Docker daemon,
  registry and its authentication service. The node's local Unix socket and
  disabled HTTP redirects/proxies constrain only the node-to-Engine request.
  They do not constrain the daemon's DNS, network egress, mirrors, redirects or
  token exchanges. Use a dedicated, least-privilege token and enforce those
  restrictions outside Jewel. Authorization is committed before the single
  SSH delivery. Revoking access after admission cannot recall those bytes.
  A journal receipt is evidence from a trusted node, not attestation of the
  node, provenance of the image or approval to run it.
* [Repository webhooks](API.md#repository-webhooks) are an outbound data channel
  controlled by human superadmins. The URL and signing key are encrypted with
  the repository ID, hook ID and hostname as associated data. The host and event
  metadata, including Git ref names, are visible to operators. Each attempt
  pins a validated public address and uses HTTPS without redirects or proxies.
  Receivers must authenticate the raw body, deduplicate signed delivery IDs and
  treat ref names as untrusted text. A signed event conveys no permission to
  execute code, merge or deploy.
* OAuth sign-in requires a previously linked provider ID. Neither email nor
  login name authorizes access. Old caller-supplied identity records cannot
  authenticate. Single-use state binds provider, client generation, tab and
  (for linking) local session. Login access tokens are discarded after profile
  retrieval. A verified email is an attribution hint, not a login credential.
* Import jobs require an authenticated user. A queued PAT is encrypted with
  the job ID as associated data and discarded at termination. Git receives
  the credential through a child-only environment and `GIT_ASKPASS`, not
  argv, remote configuration or a URL. Same-UID processes on the server are
  trusted. Fetch allows HTTPS to the fixed forge only, disables redirects,
  global credential helpers and hooks, and never checks out imported code.
  Archived reviews are not Jewel approvals. Review imported code before
  binding models or arranging execution on workers.
* Ordinary PR edits require a human project session. The write transaction
  rechecks the original session and project access for edits, human reviews
  and session-initiated merge reservations. A reservation freezes the decision
  through publication or recovery. Editing or closing invalidates existing
  review decisions, including path signatures. A database trigger rejects
  older servers' revision-zero reservations for edited PRs. Use a matching
  backup and binary for downgrades: older clients can display obsolete reviews.
* Squash and rebase require an ordinary PR, a human session and the two
  reviewed tips. Agent and automated merges retain both parents. Replay
  checks the final tree and rejects intermediate paths outside the reviewed
  changes. Review individual commits before choosing rebase: a reviewed file
  can have different intermediate contents. Rewritten commits retain the
  original author information, not the original cryptographic signature.
  The reviewed source is pinned privately in the same ref transaction.
* The optional Git SSH listener accepts signed Ed25519 authentication as `git`.
  It stores unique SHA-256 fingerprints, audits changes, and rechecks key ownership
  and repository access before starting a single Git command. Removal does not
  interrupt a transfer already in progress. No shell or forwarding is provided.
  Git SSH and human Smart HTTP sessions combine personal ownership, organization
  roles, direct repository grants and repository visibility. Repository admins
  can delegate read and write access but cannot appoint other admins. Their
  grants do not confer access to project automation, secrets or deployment.
  Only personal owners and instance superadmins may change visibility. Both
  public and internal repositories expose code history to all signed-in human
  members. Returning to private affects subsequent authorization checks; it
  cannot recall transferred data or interrupt an already authorized download.
  The deployment credential remains instance-wide.
  Both transports hide `refs/jewel/` and `refs/replace/` and block direct changes to an initialized
  default branch and `main`. Hidden refs are not an object confidentiality boundary.
  Browser initialization shares the per-repository first-push reservation with
  both transports. It accepts only new files, creates the exact default ref
  without dereferencing aliases and rechecks the empty ref namespace, disk
  reserve and writer while Git holds the ref lock. Do not write to the bare
  repository outside Jewel: the reservation covers only Jewel's own writers.
  Internal publications reject symbolic refs, including same-object aliases,
  after Git prepares the entire ref transaction. Recovery rejects symbolic
  receipts, including dangling ones. Reviews, merge trees, Git transport and
  deployment archives ignore replacement objects.
  The web tree, file and history handlers resolve a direct branch, a direct tag
  that peels to a commit, or a full commit ID reachable from one of those roots.
  They ignore replacement objects and do not traverse submodule commits. Code
  reads and search recheck session and read access before returning results.
  Publishing a commit on a branch or tag makes its history readable by code readers.
* Scheduled agents and Harness trials require a verified Linux Bubblewrap
  sandbox. The dedicated SSH channel accepts one trial or one checkout and
  agent attempt. Only a node-built `git clone --no-checkout` uses the temporary
  Git grant. The forge disables it before the node checks the expected HEAD
  and materializes files offline. Group worktrees share one sandbox, not one
  sandbox per role. Child patch extraction also runs offline.
* The Python package is mounted read-only at `/runtime`. A Unix socket there
  relays to the single SSH loopback forward chosen for this attempt. It is a
  byte relay, not a URL filter. The forge validates role tokens and Run IDs;
  the sandbox has no direct external network. Keep the worker account, its
  system binaries and the node trusted. General node RPC and deployment
  commands on other channels still run with the SSH account's privileges.
* All workflow jobs require a successful offline Bubblewrap probe and repeat it
  before setup. A dedicated SSH channel accepts one optional no-checkout clone
  into a fresh directory before any job step. Subsequent commands use separate
  user, PID, network, IPC and UTS namespaces, a read-only runtime, a private
  temporary filesystem and the attempt directory. Resource limits apply per
  process or user, not as an aggregate memory or disk quota per attempt.
* Only a signed-in human superadmin can opt into `jewel.merged` on a new
  agent Run. Enqueue rechecks the subscription, administrator role, merge
  attempt and all three commits. Plans come from the target before merge;
  the checked-out tree can still execute code from the PR. These jobs use
  the offline sandbox and do not gate deployment. Vault access defaults to off.
* A separate [post-merge grant](API.md#post-merge-access) binds one Run,
  target commit, workflow and exact revisions. Affected jobs require a
  dedicated managed trusted worker. The controller checks authorization
  before opening values for each script step and fences logs, checkout tokens
  and completion against the running attempt. Rotation, removal, demotion or
  explicit revocation stops further use. It cannot undo disclosure to an
  existing process. Only authorize reviewed scripts and everything they invoke.
  The host administrator and SSH account can see a running script's environment.
* Manual workflow launches use only the default branch and require a human
  session with worker access. They are always unprivileged `presubmit` jobs.
  Retrying an actor-scoped request ID checks current permissions before
  returning any original job, including after a worker has been assigned.
* Grants are per host and human account, denied by default. Roster reads and
  changes verify the original login session and current manager authority in
  their respective transactions. Member creation rechecks the administrator
  after password hashing. Grant changes and audit entries commit together.
  Only superadmins can change a manager's rights. The web form compares all
  four rights before writing; legacy POST clients replace them unconditionally.
  Delegated execution requires a personal repository
  and is checked again at dispatch and before starting a release. Grants control
  scheduling, not OS isolation. Only delegate to people trusted with that account and
  its files, network and socket privileges. Use separate hosts for different
  trust domains. A server manager can grant these rights to others.
* The optional deployment approval is per Run. It is a separate action from
  reviewing the PR, but does not require a different person. Only a human
  superadmin session can decide for the exact target and merge commit. The
  default branch can require the gate with `deploy.require_approval: true`;
  a Run can add the gate but cannot remove it. Review changes to this file.
  This policy applies to managed releases, not standalone administrator plans.
* Keep deployment nodes separate from job workers. Only the deployment node
  needs access to a Docker socket. The node checks managed labels and container
  identity before changing a resource; trust administrators of that Engine.
* Application proxy listeners are opt-in. Only an administrator may approve a
  declared domain after a healthy managed release and DNS check. A pinned SSH
  connection forwards to a fixed loopback port on the target. Treat deployment
  scripts and the target's local users as trusted: a loopback port is not an
  application identity. Keep administrative services off declared ports.
* The Compose service is non-root, has no `docker.sock`, drops capabilities,
  and uses a read-only root filesystem.
* API and Git requests can require a bearer token, request bodies are bounded,
  and responses receive baseline browser security headers.
* Run HTML previews reuse the existing authorized blob or edit response.
  For published changes, the Run event, PR ID, agent branch and source
  commit must agree. The diff supplies file choices only. Each selection
  requests a complete blob by commit ID and checks the returned path and
  revision. An inaccessible commit cannot fall back to a moving branch,
  a partial patch or a role's tool arguments.
  The browser parses a bounded string with parse5, rebuilds selected HTML
  elements from fixed names and escaped text, and discards all supplied
  attributes. Only that result enters a sandboxed `srcdoc` frame with no
  permissions, no referrer and a restrictive document policy. It does not
  receive a session, a repository URL or a network endpoint. Treat its text
  as untrusted repository content, including any instructions it displays.
* Explicitly saved inline reviews use `sessionStorage`. Web Crypto derives
  separate slot and AES-GCM keys from the login token and request ID using
  HKDF-SHA-256. The encrypted record includes its timestamp, exact revision,
  both commits, location, comment and submission state. The browser checks
  the 24-hour limit on read. Expiry does not erase stored bytes. A copied
  tab may inherit the original tab's initial storage. Same-origin scripts or
  someone with access to the logged-in browser can still read sensitive data.
  Do not put secrets in review comments. Resuming requires fresh authorized
  reads. The server still checks version, changed line and session on send.

## Threat model for a private installation

The trust roots are the forge host and service account, the master key, the
operator's DNS/TLS configuration, instance administrators and the binaries
installed on nodes. A database copy alone should not disclose encrypted
credentials. A live forge compromise affects every connected repository,
model and server: the service can decrypt those credentials. A backup contains
source, personal data and encrypted keys. Restrict backup access separately
from the master key. Neither a SHA-256 manifest nor an audit row proves
integrity against a writer with access to both data and metadata.

Follow the data across four boundaries:

1. Browser or Git client → forge → SQLite and bare Git. A session identifies a
   person; an instance token is not a per-user credential. An origin that can
   run script in a signed-in browser must be trusted with that session.
2. Forge → external provider. Repository text sent for coding or review leaves
   the installation. Limit what each provider is allowed to receive. Credential
   encryption at rest does not make a model endpoint a private compute boundary.
3. Forge → SSH account → node processes. Scheduler leases fence attempts in
   Jewel. They cannot constrain processes on a compromised host. Different
   worktrees, directories or roles under one UID share a trust domain.
4. Public application client → separate proxy listener → deployment loopback.
   The SSH host key authenticates the machine, not the application listening
   on a particular port. Only publish applications intended for that audience.

| Failure or misuse | Control and evidence | Residual risk and operator action |
|---|---|---|
| Repository text, generated patches or tool output instruct the reviewer to approve | The reviewer gets bounded evidence in a new context, no worker tools and a schema-checked verdict. Auto-merge requires distinct profiles, prior administrator confirmation and a pinned check. `scripts/e2e-demo.sh` includes untrusted repository instructions, rework and a changed base. | Two profiles can share a provider or make the same mistake. Keep human approval for changes to workflows, tests, deployment policy and privileged paths. A scripted provider tests orchestration, not model resistance. |
| A Harness fixture or model output changes what a benchmark is allowed to do | `adaptation.rs` uses fixed cases, attempt-local requests, independent usage accounting and bounded trials. The worker uses temporary fixtures rather than a user's repository. | A worker can lie about tool outcomes. Treat a score as routing advice, never as approval to publish or execute a repository. |
| A client pushes protected refs or an approval outlives its diff | Both Git transports enforce branch restrictions. Reviews bind both object IDs; publication checks both refs. New PR merges save an intent and private Git receipt for [reconciliation](OPERATIONS.md#interrupted-pr-merges). | Git and SQLite are separate stores. Conflicting evidence, legacy merges and interrupted Agent branch publications need manual inspection. Do not infer approval from a branch name or PR text. |
| A PR job reads a production credential | No job trust label permits secret injection. Only the node's managed clone receives a temporary read grant. The grant is revoked before checkout and workflow commands start with a clean environment inside the sandbox. | Keep secrets out of workflow text, job variables, read-only runtime directories and co-resident deployments. Log masking does not protect against intentional disclosure. |
| An SSH account or worker is compromised | Enrollment pins the host key and creates a distinct key per server. Delegation is checked at dispatch and during execution; `scripts/test-server-access.py` covers revocation. | Treat all work and output from that host as affected. Stop dispatch, revoke grants and the matching remote key, retire the host and revalidate outputs on a clean worker. Revoking a grant cannot undo a running process's external effects. |
| A model request runs beyond its authorization | The gateway checks the Run, model, expiry, revocation, rolling request count and input/output reservations in a transaction. `scripts/test-agent-gateway.py` checks cancellation and usage. | An already sent request may still be billed. Token limits are not currency ceilings. Monitor provider usage and rotate provider keys at the provider if exposed. |
| A deployment command changes another service or opens an application port | Deployment bindings pin the configuration digest. Compose preflight checks the expanded model, including overrides, before executing it. `scripts/test-deploy-recovery.py` exercises rejection and replay. | Docker control normally implies host root. Arbitrary scripts and network drivers are not covered by Compose lint. Separate deployment accounts and hosts, restrict ingress independently and verify actual publication after changes. |
| A routing change redirects public clients or reaches an unrelated service | A reviewed declaration, current managed release, allowed DNS suffix, address check and administrator approval are required. The SSH destination is fixed to deployment loopback. `scripts/test-proxy.py` exercises approval and reloads. | DNS and process ownership can change after approval. Disable stale routes before reassigning DNS or ports. Keep the forge and tenant origins separate. |
| A cross-region link changes identity or drops during a release | Pinned SSH rejects a different host identity. The relay verifies chunks and final digest. Node journals, leases and reconciliation distinguish lost acknowledgments from failed execution. | Losing connectivity is not proof of rollback. Check the existing journal and application health before a new switch. A stopped node cannot guarantee timely lease processing. |
| OAuth profile data links the wrong account | Sign-in uses stable provider IDs and single-use state. `scripts/test-oauth.py` verifies linking and callback behavior. | A provider account is a login authority once linked. Unlink it and revoke provider access if control is lost. Display names, emails and imported bylines do not grant rights. |
| An import token grants more access than the job needs | Login and import use separate grants. A queued PAT is encrypted and provider endpoints are fixed. The Git subprocess uses explicit HTTPS refspecs, no redirects, hooks or checkout. | GitHub classic `repo` can include write access. Prefer a short-lived, read-only token restricted to selected repositories; revoke it at the provider after migration. A local deletion cannot revoke a provider grant. |
| Imported names, objects, history or repository size affect other tenants | Validate source and target names, compare branch/tag refs, enable transfer object checks and verify connectivity in staging. Publish privately; archive discussions separately from local approvals. `scripts/test-import.py` checks preservation, interruption and absence of execution side effects. | Size sampling and provider estimates are not a filesystem quota. Reserve space outside the live data budget. Review imported workflows, links and attribution before enabling any execution; commit authorship is not proof of identity. |

The evidence above is scoped to the indicated code and fixtures. For a release,
record the commit and test results in [STATUS.md](STATUS.md). Revisit these
boundaries when adding a new transport, authority, secret store or executor.

## Threats still requiring implementation

Fine-grained repository and Run permissions across all APIs, general request rate limits,
aggregate job quotas, OS-level isolation of Agents, workspace secret scanning,
deployment-time listener auditing and OAuth scope upgrades remain incomplete.
