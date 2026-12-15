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
