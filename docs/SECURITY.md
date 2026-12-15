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
Use TLS or a local tunnel for the
browser and API, and disable request body logging at the reverse proxy.
After a crash or interrupted enrollment, check for an unused `jewel-<server-id>`
key on the host. Remove the matching line on the host to revoke access.

The disposable Compose acceptance run checks its own generated credentials and
fixture markers in API responses, joined job logs, checkpoints, service logs,
SQLite/WAL and node user/temporary files. It also checks for persistent Docker
login files. These checks cover known values and key formats, not arbitrary
secrets. The offline OAuth and import fixtures check their own credentials.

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
* The optional Git SSH listener accepts signed Ed25519 authentication as `git`.
  It stores unique SHA-256 fingerprints, audits changes, and rechecks key ownership
  and repository access before starting a single Git command. Removal does not
  interrupt a transfer already in progress. No shell or forwarding is provided.
  Git SSH and human Smart HTTP sessions use personal ownership, organization roles
  and repository visibility. The deployment credential remains instance-wide.
  Both transports hide `refs/jewel/` and block direct changes to an initialized
  default branch and `main`. Hidden refs are not an object confidentiality boundary.
* Agent tool policy, prompt data filtering, checkpoint redaction, host-key
  confirmation, and bubblewrap-before-Docker selection are explicit policies.
* Grants are per host and human account, denied by default. Grant changes and
  audit entries commit together. Delegated execution requires a personal repository
  and is checked again at dispatch and before starting a release. Grants control
  scheduling, not OS isolation: jobs and deployments can run repository commands
  as the SSH account. Only delegate to people trusted with that account and
  its files, network and socket privileges. Use separate hosts for different
  trust domains. A server manager can grant these rights to others.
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

## Threats still requiring implementation

Fine-grained repository and Run permissions across all APIs, general request rate limits,
OS-level isolation of untrusted jobs and Agents, workspace secret scanning,
deployment-time listener auditing and OAuth scope upgrades remain incomplete.
