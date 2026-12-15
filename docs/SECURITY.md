# Security model and current hardening

## Boundaries

* Model credentials, ACME accounts and proxy certificate material are encrypted
  with the store master key. The API omits secrets from read responses.
* Git and remote command boundaries use validated paths and argv arrays rather
  than shell strings.
* Agent tool policy, prompt data filtering, checkpoint redaction, host-key
  confirmation, and bubblewrap-before-Docker selection are explicit policies.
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

Fine-grained repository and Run permissions, Git over SSH, request rate limits,
OS-level isolation of untrusted jobs and Agents, workspace secret scanning,
deployment-time listener auditing and OAuth import isolation remain incomplete.
