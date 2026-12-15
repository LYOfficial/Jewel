# Operations

## Compose quick start

```sh
cp .env.example .env
docker compose up -d --build
curl http://127.0.0.1:3000/healthz
```

The container runs as UID 10001, drops Linux capabilities, uses a read-only
root filesystem, and writes only to the `/data` volume. It does not mount
`docker.sock`.

## Deployment-node containers

Install the matching `jewel-node` on the deployment target and probe it from
the server pool. Access to a standard Docker socket (including membership in
the `docker` group) is equivalent to root on that host. Prefer rootless Docker.
Set `JEWEL_DOCKER_SOCKET` in the node's environment to an absolute socket path,
or use `$XDG_RUNTIME_DIR/docker.sock` or `/var/run/docker.sock`. Probe results
include `docker`, `docker_rootless` and `docker_rpc`. Never share this socket
with Jewel, build workers or Agents. The operator and anyone able to label
resources on that engine must be trusted.

The E2E overlay uses a privileged, networkless, disposable Docker-in-Docker
service. Its named socket volume is shared only with the simulated deployment
node. Run the demo on a Linux Docker host supporting nested cgroups. Production
Compose does not need this service.

### Compose deployment preflight

Upgrade `jewel-node` before deploying a generated Compose plan. The server
requires `node.info.compose_preflight=1`; this advertises the policy version,
not an installed CLI. Install Docker CLI with the Compose plugin on the target.
`project_dir` is the absolute, administrator-managed directory on that node;
`compose_file`, if given, is relative to it. Keep build inputs, `.env`,
overrides and hooks under trusted administration.

Before any step the node runs `docker compose --profile '*' config --format json`
in each project. Every published port needs an explicit loopback address and
fixed host port, e.g. `127.0.0.1:8080:80`, not `8080:80`. Use `expose` for
container-only ports. Remove public mappings from the source, including
overrides: adding another mapping can retain both. Host and shared network
modes are rejected. An invalid model, absent CLI, or more than 2 MiB of
expanded models fails the journal at `preflight` with zero completed steps;
no rollback runs because nothing has switched. The validated JSON goes to
`pull` and `up` via stdin. It is not persisted in the journal.

This policy covers generated Compose actions, not arbitrary administrator
scripts, host processes, or custom network drivers. Prefer Docker Engine 28+
and restrict ingress at the network perimeter: older engines could expose
loopback publications to adjacent hosts. See [Docker port publishing](https://docs.docker.com/engine/network/port-publishing/).

## Backup and restore

Stop the service before restoring. Backups contain `jewel.db`, bare repositories
under `repos/`, and a manifest. The master key is deliberately excluded and
must be backed up separately.

```sh
docker compose exec jewel jewel backup --output /data/backups/latest
docker compose down
docker run --rm -v jewel_jewel-data:/data -v "$PWD/backup:/backup" jewel:local \
  restore --input /backup
```

## Diagnostics

Use `docker compose ps`, `docker compose logs jewel`, `/healthz`, `/readyz`, and
`/metrics`. `jewel doctor` checks Git, data directory permissions, and the
default HTTP port.

## SSH archive delivery

Upgrade `jewel-node` with the server. `JEWEL_RELAY_BYTES_PER_SECOND` limits each
managed release's outgoing data stream in bytes per second (0 for unlimited,
otherwise at least 4096). This includes base64 and RPC framing, excluding SSH
overhead and control messages. The `relay.sending` Run events contain the
measured round-trip time, throughput, encoded size, estimate and deadline for
each missing chunk. Acknowledgements include measured elapsed milliseconds.

`sh scripts/e2e-demo.sh` uses a disposable `NET_ADMIN` helper in the demo
deployment container's network namespace to apply Linux `netem` during both
releases. For kernels without netem use `JEWEL_E2E_NETEM=0` to skip that part.
