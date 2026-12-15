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
