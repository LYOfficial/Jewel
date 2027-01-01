# Operations

## Compose quick start

On a **new** installation with Docker Compose v2 and BuildKit, run from the repository root:

```sh
umask 077
(set -C; cat .env.example > .env)
docker compose build jewel
docker compose run --rm --no-deps jewel gen-master-key
```

Save the generated value as `JEWEL_MASTER_KEY` in `.env` and back it up
separately. Never replace the key of an existing instance. Set
`JEWEL_PUBLIC_BASE_URL` to the exact browser origin if using HTTPS. Leave
`JEWEL_API_TOKEN` empty unless automation needs instance-wide access.

```sh
docker compose up -d --no-build jewel
curl -fsS http://127.0.0.1:3000/readyz
docker compose exec jewel cat /data/bootstrap-admin.txt
```

Sign in locally or over HTTPS, then change the initial password.

### Install from a verified archive

For a **new Linux amd64 host** with Docker Engine, the Compose plugin, Bash,
Python 3.10+, Git and a clean checkout of the intended commit, you can skip compiling.
For a published version, follow the pinned commands in [Releases](https://github.com/LYOfficial/Jewel/releases).
Use the Docker ZIP and the two hashes from that release. Keep the download outside
the checkout. The source ZIP and native Linux packages have different contents.

For a development build, use the successful **Compose acceptance** main push for that full SHA and its
`jewel-linux-amd64-<SHA>` ZIP (retained for one day). Check the scan from the
same run and copy the **ZIP** digest from the artifact listing. For `zip_digest`,
use the 64 lowercase hex digits after `sha256:`. The installer checks the entire
download against this digest before opening it and accepts exactly `image.tar.gz`
and `image.id` at the top level. Do not run this sequence against an existing
Compose project, `.env` or data volume. Use a clean checkout. This path
requires Docker's classic image store so the loaded image ID is the scanned
config digest. On a new Engine 29+ host, set
`{"features":{"containerd-snapshotter":false}}` in `/etc/docker/daemon.json`
**before first starting Docker**, as the acceptance guests do. Do not switch
storage backends on an existing host; use the source build there instead.

Use a Compose plugin supporting `run --pull never` and `up --no-build --pull
never --wait --wait-timeout`. The installer checks the plugin's available
options before loading the archive. Use a dedicated local Docker daemon at
`/var/run/docker.sock`. Run as the
owner of the checkout with permission to use Docker. Use a fresh shell with
no Docker, Compose or Jewel overrides. Keep the checkout, download and new
installation in separate trusted directories. The two SHA-256 values below
cover different files. For `tar_digest`, copy the 64 lowercase digits beside
`image.tar.gz` in **Export the tested runtime image** in that same run.

```sh
set -eu
umask 077
sha=REPLACE_WITH_FULL_ACCEPTED_COMMIT
zip=/path/to/download.zip
zip_digest=REPLACE_WITH_64_HEX_DIGITS_WITHOUT_SHA256_PREFIX
tar_digest=REPLACE_WITH_EXPORTED_ARCHIVE_DIGEST
mkdir -m 700 "$HOME/jewel-live"
python3 -I scripts/install_runtime.py "$zip" "$HOME/jewel-live" \
  --commit "$sha" --zip-sha256 "$zip_digest" --sha256 "$tar_digest"
```

The ZIP may be up to 257 MiB and `image.tar.gz` up to 256 MiB. The installer
uses a private temporary directory under `/tmp` and removes it on normal exit
or a handled failure. It leaves the original download in place. If you already
verified the ZIP separately and extracted it into a private directory, pass
that directory in place of `"$zip"` and omit `--zip-sha256`. Both modes require
the independent `--sha256` value from the export step.

The installer verifies the checkout, archive, tag and image ID, generates a
master key, writes a private `.env` and starts the stock service without a
build or pull. It checks the container, `/readyz` and the embedded homepage.
Open `http://127.0.0.1:3000/` on that host. To use another free loopback port,
add `--port 3300` **on the first installation**. For a remote host, forward
the loopback port over SSH. In a private terminal, run:

```sh
cd "$HOME/jewel-live"
docker compose exec jewel cat /data/bootstrap-admin.txt
```

Sign in and change the initial password. Back up `.env` separately and
privately; it contains the master key needed to recover encrypted data.
Keep both `.env` and `docker-compose.yml` in that directory. Remove the
download when no longer needed.

Run only one installation on the host. A directory lock and a Linux abstract
socket prevent two copies of this command in the same network namespace from
installing the same project concurrently. They cannot lock out other Docker
clients. The installer refuses nonempty
directories, existing project resources, an existing release tag and busy
ports. It leaves configuration and data in place on failure. Before taking
any further action, inspect `docker compose -p jewel ps -a` in the install
directory, `docker volume ls` and `docker image inspect --format '{{.Id}}'
"jewel:verified-$sha"`. Compare the image ID with `image.id` from the verified ZIP. Preserve
any `.env` and volume together. Do not start over with a new key or use
this command to upgrade an existing instance.

### Clean guest acceptance

When runtime, installation or demo inputs change, the Compose workflow passes its
original, unexpanded Actions ZIP to separate KVM guests for Ubuntu 22.04 (`jammy`), Ubuntu
24.04 (`noble`) and Debian 12 (`bookworm`). Manual main runs also exercise
these guests. They use independent disks, kernels and Docker daemons. Check
two 600-second targets for each guest:

- `VM start through first verified /readyz` uses the runner's monotonic clock
  from the start of VM preparation through receipt of the guest's readiness
  check over SSH. It includes source export, cloud image download and verification,
  boot, cloud-init, file transfer, package and Docker installation, loading the
  verified archive, key generation and startup. The runner has already checked
  out the source, acquired the scanned Jewel archive and installed KVM tools.
- `Local archive load through first verified /readyz` uses the guest's own
  monotonic clock from just before archive loading. The separate key generation
  measurement is a subset of this interval. Do not add the three readings.

Use the printed target verdicts, which use unrounded elapsed times. A missed
target leaves the remaining tests and cleanup running, then fails the VM job.
Keep the first readiness measurements even if a later step fails. The final
`VM result` also includes backup, restore, the demo and teardown. These times
do not measure a source build or the initial download of the Jewel artifact.

Each guest receives the ZIP digest, image archive digest and expected image ID
separately from the export job. It verifies the ZIP before passing the original file
to the same installation function as the CLI, with a unique test project and port.
The runner verifies the source commit before exporting it without `.git`.
Look for `Archive setup:` after the guest reopens the configuration and
checks that a second installation was refused. The initial Compose job
still exercises a stock installation directly. The test verifies the private push by reading the remote ref,
backs up offline, restores onto a second volume, then compares the cloned
commit, file bytes, paused Run and events. The 16-scenario demo runs on a
separate temporary project using that same runtime ID, building only the
fixture worker. The initial Compose job also covers browser handoff, OpenAPI
and interrupted lease recovery. Check each guest's cleanup and the host's VM
teardown before counting it as passed. Run the VM scripts only on disposable
KVM runners; the guest setup installs packages as root.

After the worker guests shut down, the disposable `workers` runner also tests
the raw ZIP downloaded with automatic extraction disabled. Its own
clean checkout exercises the ZIP command on local Docker, checks the homepage
and `/readyz`, and tries both the same directory and another empty directory.
Require `ZIP installation:` with the commit, image ID, archive and ZIP digests,
both refusals, unchanged configuration and container, and successful cleanup.
This additional check runs outside the three guest timers.

### Verify post-merge placement on separate kernels

The `workers` matrix entry uses its own disposable KVM runner. It checks the
release tag, config digest and layer hashes before reading the static controller
and node from the scanned archive. The controller listens on loopback. Four
Debian 12 guests use separate disks, boot IDs, pinned SSH identities and
unprivileged execution accounts. The trusted guest starts without Bubblewrap.
The controller enrolls it with root SSH, prepares the worker and rechecks the
sandbox. The fixture verifies the process credentials, environment pipe,
audit and duplicate request denial. Each guest reaches the host checkout endpoint through
QEMU's `10.0.2.2` alias. No production host or model credential is needed.

If guest preparation fails, check `Worker setup failed` for the last stage.
At `sudo-policy`, the pinned Debian image must report explicitly that the
worker has no sudo rights. A successful privilege listing alone is ambiguous.
When updating the guest image, verify the C-locale denial text and the exit
status before changing this check. Keep the seed, SSH keys and raw cloud-init
logs private.

Check all four `Worker enrollment` receipts and the `Worker merge` line.
Only two ordinary workers and one trusted worker should contribute capacity.
The fourth guest has the deployment role. Look for `Worker task` before
`Worker review`. A fresh 390×844 Chrome session opens the task form, checks
the private repository and both model bindings, and requests single-agent
execution with agent and human review and at most one rework. One `task-runs`
request must create both records. Reload the same undispatched Run, log out
and compare its creator, request ID, model snapshot, audit and Git tip. If the
browser loses its receipt, read the task and Run lists and stop without retrying.
The administrator account is automated and both models are fixtures.

Require `Worker binding` after `Worker task` and before `Worker dispatch`.
In a fresh mobile administrator session, open the unbound Run and select
`deploy-b · west`. Check the current `main` revision, configuration digest,
SSH relay, archive size, deployment and rollback steps and mandatory approval.
Refresh the preview and compare both responses with the controller's plan.
Bind once, reload and verify the same target and the undispatched Run. After
logout, reconcile the release, audit and unchanged Git tip before granting
workflow access. If the receipt is lost, read the Run and release and stop.
The separate rollback drill still binds its target through the controller.

Require `Worker dispatch` before `Worker check`. In a
new mobile administrator session, enable post-merge checks, select
`.github/workflows/ci.yml` and compare the full `main` revision and the
repository-scoped `REPORT_KEY` version for `report`. Never enter the secret
in Chrome. Refresh the preview and confirm the binding again. Submit once,
reload the Run and sign out. Check the grant, queue event, audit, release
binding and unchanged Git tip. If the response is lost, read the Run and
job history and stop. Do not repeat the dispatch.

Require a fixture rejection for the missing response format, a second commit
on the same pull request and fixture approval. The stale check request must
return 409 with no jobs. Require `Worker check` after `Worker dispatch` and
before `Worker review`. In a fresh mobile administrator session, compare both
revisions and start `.github/workflows/rework.yml` once. Reload the PR and
follow the same job link in the subsequent review. After logout, verify the
single check batch and its audit entry, both Git tips and unchanged reviews.
If the receipt is unclear, read the PR checks and Run jobs and stop without
resubmitting. Verify the ordinary worker's checkout,
log and static HTML preview before approving. This ordering belongs to the
demo. A merge before the administrator review must still return 409 and
leave `main` unchanged.

Before `Worker merge`, require the `Worker review` receipt. The automated
administrator opens the two rounds of review on mobile Chrome, follows the
PR check link and opens the static preview. Reload and reopen it to confirm
the same job, both Git revisions and the JSON response description. This
browser session must make no writes beyond signing in and out. After logout,
compare the two reviews, preview and both branch tips again. Stop on any
mismatch before allowing the next mobile session to approve. Require the
`Worker approval` receipt and check that the branch tip stayed unchanged.

Require `Worker team` between `Worker review` and `Worker merge`. After the
administrator approves the PR, assign `health.md @acme/reviewers` to a team
with read access to this repository. Verify that the administrator cannot
sign for the team, its member cannot approve or merge the PR, and the missing
signature blocks the administrator's merge with HTTP 409 and an unchanged
`main`. Sign once from a separate mobile session as `signer`, reload and check
the signature, actor and audit entry. If the reply is uncertain, read back
the assignment and PR diff and stop. Recheck both branches, all three reviews
and the preview after logout. Both accounts are automated; production still
requires independent human review. For `Worker landing`, the administrator
signs in again and merges the approved revision once. Check both Git parents,
the merge audit and the absence of a second administrator review.

Check the final merge ID and the `Worker cluster` result. The Run must have
one pre-merge and three post-merge jobs. Compare the original check, worker
assignment, logs and preview with the saved receipts. Each post-merge sandbox reads
both revisions of `health.md` from the merge history, verifies their parent
chain and checks the final file. The two ordinary post-merge jobs must run on
different workers. Only the authorized report can use the trusted worker and
its disposable secret. All four assignments should report the same configured
region as the bound target. These labels do not measure network latency.

Before approval, match `Worker artifact` to the same merge ID. The controller
creates a 33,554,437-byte test file from this ID and publishes it in 33 writes
to the ordinary `linux` job. Its list must stay empty until the final receipt.
An ambiguous write ends the test after a readback. A fresh 390×844 Chrome
session retrieves 129 chunks through the authenticated API and verifies the
saved file, reloads the job and logs out. The picker uses temporary browser
storage. Check the digest and completion marker on `worker-a` and absence of
the copy on `worker-d` and `trusted-c`. VM teardown removes the test file.

After all checks, verify that the target has no active service and the release
is awaiting approval. Approval for the pre-merge revision must fail with 409.
Approve the merge ID once. Match the `Worker deployment` receipt to that ID,
the completed relay, the installed service and `/healthz` on the fourth guest.

Keep this exercise on disposable guests. A second task in the same private
repository changes the service response from 200 to 503. Review and approve
the new commit, confirm the original service still responds before release,
then approve the second merge for the same target in Chrome. The worker runner
installs Playwright in a temporary Python environment and uses its own Chrome
with a 390×844 touch viewport. Before booting the four guests it checks a
temporary loopback page with the same proxy, request and touch settings.
The automated administrator signs in separately,
cancels once, then confirms the exact deployment, target and revision. Only
one approval request may pass. If the browser loses the reply, read the
deployment and fail the exercise without resubmitting. This run requests no new
workflow jobs. Require the `Worker rollback` line: its first Git ID must be
the second merge, and its restored ID must match `Worker deployment`. The
deployment must report failed health, a successful rollback and a linked
investigation task with no run. Check that the restored process serves HTTP
200 while the private repository's `main` still points to the second merge.

Require a `Worker mobile` receipt after `Worker rollback`. The same session
must show the rollback, reload the detail, list only `health.py` on demand,
open the previous successful deployment and return. Verify that the investigation
still has no run and that the browser signed out.

Next, require `Worker investigation`. In a fresh mobile administrator session,
check the same deployment and task. Cancel the first confirmation, then create
one investigation run. Reload the deployment and open the same run. It must
remain in `Created` with no jobs or agent dispatch. On a missing or inconsistent
reply, read the link again and stop without resubmitting. After logout verify
the creation audit, original jobs, deployment records, branch tip and restored
service again. The exercise must neither retry the release nor change `main`.

The test checks job logs, free slots, empty workspaces and leases on the three
workers before tearing down all four guests. The runner starts a Linux child
subreaper outside the cluster timeout. The 25-second Chrome startup check runs
inside this tree before guest boot. If the command dies, it adopts orphaned
descendants, including helpers in other sessions. It allows two seconds for
exit, then kills only its remaining children and fails the job. Require
`Worker supervision: all descendants exited without forced cleanup` after the
cluster receipt, followed by clean VM teardown and the same archive and image
digests as the three installation tests. If the runner itself is killed, discard
the run unless all required receipts and successful job results are present.
This exercise has its own timer. It uses a scripted model and an automated
administrator session. Separate physical hosts, an external model and
independent human review still require their own acceptance evidence.

For a failed demo, check `Release diagnostic` and `Recovery diagnostic` in
the guest log. `stop` and `listen` identify a failed service switch. Listening
only confirms the new process bound its socket; the node still checks HTTP
status and the proxy separately. The SSH recovery test cuts the client during
verification, then checks expiry, cancellation and renewal through independent
channels. A successful install or an earlier rollback alone is insufficient.

### Check worker capacity before a workflow

As a human superadmin, open the server pool (`#/servers`) and expand worker
capacity. The panel counts ordinary workers and trusted workers with at least one
free slot. For the multi-host exercise, aim for **two ordinary workers and one
trusted worker**. Expand the affected server's diagnostics, resolve the reported
issue, probe it again if its capabilities changed, then refresh the panel.

`GET /api/v1/servers/worker-readiness` reads the last probes and current slot
usage in one SQLite snapshot. It excludes revoked servers and flags all workers
sharing a pinned fingerprint with another enrolled server, including a deployment
target. A worker also needs a confirmed identity, a stored SSH key, job sandbox
and deadline support. A trusted worker additionally needs the environment pipe
and matching trusted enrollment. Running jobs, agents and active evaluation
reservations consume slots. The check does not connect to SSH or reserve slots.

Confirm physical separation and run real jobs before signing off. Freshness of
the stored probe, key usability, labels, permissions, workflow quotas and the
exact merge grant still matter at dispatch. The panel leaves scheduling unchanged.

### Check which worker was assigned

As a human superadmin, open **Run → Jobs**, select the job, then expand its worker history. Compare the server IDs and roles across attempts. A retry can land on another worker. Names are captured when the controller claims the job and may differ from today's server pool. Use the IDs to distinguish reused names. Refresh the job if its status changes while you read the history.

The controller records an assignment before opening SSH. A failed connection can therefore leave a record without any command output. To verify the multi-host exercise, compare the two ordinary assignments and the trusted assignment with the merged revision, job logs and trusted report. Check physical host separation separately. An unavailable historical assignment stays unknown after upgrade. Back up the data volume before upgrading and keep scheduling stopped if temporarily running an older binary, which cannot record new claims.

To investigate a retry, compare the region indicator on each assignment with the log filtered by that attempt number. The controller compares the worker's configured region with the bound deployment target at claim time, for automatic and manual execution. A missing binding, a blank region or a claim from an earlier release leaves the comparison unknown. Later edits to either server leave these records intact. Cross-region assignments can include explicitly selected workers. Investigate latency, host location and eligibility separately. If a cached older UI rejects the extra field, reload the current web assets before opening the history again.

### Workflow settings

In **管理 → 工作流密钥与变量**, a signed-in human superadmin can select one repository, organization or the whole instance. Each save uses a fresh data key wrapped by `JEWEL_MASTER_KEY`. Both XChaCha20-Poly1305 envelopes authenticate the scope, type, name and revision. Names, timestamps and revision IDs are visible to administrators. Values cannot be displayed or exported. Keep originals in a separate password manager. If a save or deletion loses its response, refresh and check the revision before submitting again.

Changes and their `workflow_value.saved` or `workflow_value.removed` audit entries commit together. Backup snapshots contain encrypted entries; restoring the matching master key is essential. `jewel doctor` authenticates a sample entry, including its wrapped key. Saving an entry alone does not grant a job access.

Reserve a separate Linux host for **Trusted worker** in the server pool. Only a signed-in superadmin can enroll it, using a verified host key and a dedicated managed credential. Jewel rejects a matching host name or SSH fingerprint in either enrollment order. These checks cannot identify separate SSH daemons with different names and keys on the same physical machine. Keep the host separate from general workers and deployment targets. Members cannot receive permissions on it. Normal jobs, including manually submitted `postsubmit` jobs, cannot select it. Enrollment alone does not enable workflow access to secrets.

The container runs as UID 10001, drops Linux capabilities, uses a read-only
root filesystem, and writes only to the `/data` volume. It does not mount
`docker.sock`.

BuildKit caches npm downloads, the Cargo registry and release dependencies on
the builder. Release targets use a locked per-architecture cache. When sources
change, the build cleans workspace packages before compiling so older archive
timestamps cannot mask changes to embedded Web assets or Python sources.
The runtime image contains the installed binaries, not the build caches.

For the isolated 16-scenario acceptance suite use a disposable Linux Docker
host with a local Unix socket, Compose v2, Buildx, `sch_netem`, `flock`, Git,
curl and Python 3.10+. Run `sh scripts/e2e-demo.sh` from the checkout.
The demo ignores the checkout's `.env`, selects a free IPv4 loopback port and
prints its local URL. An existing installation can keep using port 3000.
For a fixed port, set `JEWEL_HTTP_BIND=127.0.0.1:33134`. If `JEWEL_E2E_URL`
is also set it must be exactly `http://127.0.0.1:33134`. The selection is
not a reservation. If a concurrent process takes the port during the build,
Compose startup fails; rerun with the overrides unset. The script checks
the published address again after restarting or recreating the controller.

On Ubuntu 24.04 with restricted unprivileged user namespaces, load the
provided AppArmor profile on a disposable host before running the demo:

```sh
sudo modprobe sch_netem
sudo apparmor_parser -a scripts/demo-worker.apparmor
JEWEL_DEMO_WORKER_PROFILE=jewel-demo-worker sh scripts/e2e-demo.sh
sudo apparmor_parser -R scripts/demo-worker.apparmor
```

The profile applies to two ordinary workers and one dedicated trusted worker.
Remove it after the test containers have exited, including on failure.

Step 16 starts the second ordinary SSH worker after the proxy checks. A single
workflow uses the `linux` and `secondary` labels to check out the same private
`main` commit on different runners. Compare the runner IDs with the trusted
report from step 9: that report must still refer to its original merge and the
workflow authorization on its first parent. The `Worker proof:` receipt also
requires four distinct SSH host keys (including the deployment target), empty
job and lease directories, and the final credential scan. These containers
share one host kernel. Production acceptance still requires separate hosts.

The suite uses a random project name and a private `docker-container` builder.
The build uses BuildKit's bundled frontend. Docker Official Images for the
build and the demo overlay come from ECR Public by digest. GitHub-hosted
runners try Google's registry cache for the pinned BuildKit image, falling
back to the same digest on Docker Hub. For the five pinned Dockerfile bases
on these runners only, the private builder uses Google's cache, ECR Public's
`docker` namespace and Docker Hub in order. The lease holds temporary build
definitions with the same image digests; host daemon settings are untouched.
On hosted runners and their clean guests, each demo service and the Registry
helper reuse a cached repository digest first. For missing Docker Official
Images, they try ECR Public, Google's cache and Docker Hub in order, always
with the original repository and SHA-256 digest. Pebble uses GHCR only.
The private Compose overlay in the lease contains just service names and
selected image references. Local runs use only the configured original sources.
In step 1, check the four `Fixture source:` receipts for `mock-llm`,
`demo-engine`, `registry` and `pebble`. Each clean-install guest requires
one allowed registry hostname per service before step 2. Its log filter
does not publish registry responses or expanded service configuration.
Python helpers reuse
the running model fixture's image ID; only the isolated nested Engine tags it
as `python:3.11-slim`.
Before building, it pulls missing external service images (including nginx only
for the optional comparison), retrying unresolved images after 10, 30 and
60 seconds within a seven-minute preparation deadline. Compose
starts the services with `--pull never`; the nested Engine starts in step 14.
It removes the builder and its cache after loading the two temporary images.
It runs a privileged nested demo Engine and checks for fixture key leakage.
On exit, including errors and HUP/INT/TERM, it takes down the entire project
with the demo profile, removes its volumes and drops the temporary image tags.
Cleanup errors fail the run. `KEEP_JEWEL_E2E=1` retains the project and tags
for debugging except during an unfinished private registry check. Temporary
helpers are always removed. `JEWEL_E2E_IMAGE` requests an extra output tag only after
all 16 scenarios pass; use a new tag and remove it when finished. Shared base
images are not pruned.

To reuse a loaded runtime **on a disposable demo host**, set
`JEWEL_E2E_RUNTIME_ID` to its full `sha256:…` Docker image ID. The demo
checks the controller ID after startup and recreation. It never exports a
borrowed image as a verified release; `JEWEL_E2E_IMAGE` must be unset.

If a host crash or SIGKILL bypasses the exit trap, the next demo or stock
install test checks `~/.local/state/jewel/acceptance`. To run the same check
without starting a test, use `python3 scripts/demo_lease.py recover` as the
original user with the same Docker context and daemon. Only marked directories
at least an hour old with a matching device and inode and an available lock
qualify. Recovery checks the builder driver and endpoint, filters by exact
Compose project labels, limits named volumes and networks to known names,
and verifies the owner label on each temporary image. Standalone helpers
must match both the `io.jewel.acceptance.helper` project label and the
project-specific random name. They are removed by full container ID before
releasing shared volumes or network namespaces. The nested demo Engine uses
a project volume for `/var/lib/docker`. A failed cleanup retains
the marker for retry. Explicitly retained debug runs, old unmarked resources
and exported release tags require separate management. This is an on-demand
sweep; there is no background service on the host.

For a shared deployment host, build on the GitHub **Compose acceptance**
runner. Successful main runs retain `jewel-linux-amd64-<full commit SHA>` for
one day after checking a fresh install, a separate restore volume, cleanup and
the exact exported image. The separate `jewel-runtime-scan-<full commit SHA>`
artifact holds the Trivy JSON report for one day, including on scan rejection
when available. For local verification, extract the image artifact and run
`python3 scripts/scan-image.py /path/to/trivy /path/to/extracted /tmp/scan.json`
with Trivy 0.77.0 and network access to the GHCR vulnerability database.
Verify the artifact digest against the successful run for the intended commit,
then load `image.tar.gz` with `docker load` and compare the full image ID of
`jewel:verified-<full commit SHA>` with `image.id`. Use `--no-build --pull never`
when starting that image. Retain the active and previous known-good releases;
remove older release tags explicitly after checking what still references them.

To include the browser checks in scenarios 7, 10, 11 and 16, install Playwright in
the same Python environment as the suite and use a loopback URL:

```sh
python3 -m pip install playwright==1.65.2
python3 -m playwright install chromium
JEWEL_E2E_BROWSER=1 JEWEL_HTTP_BIND=127.0.0.1:33134 \
  JEWEL_E2E_URL=http://127.0.0.1:33134 sh scripts/e2e-demo.sh
```

CI uses the runner's installed Chrome (`JEWEL_E2E_BROWSER_CHANNEL=chrome`).
Before merge, a temporary administrator follows a PR check to the job and
opens the page generated by the worker. Other browser steps find a rolled-back
deployment, open an investigation, inspect review rounds and retry logs,
edit and return the running SSH checkout, and open the verified HTTPS release.
Model responses are scripted. The clean guests run the API checks without Chrome.

After `docker compose build jewel`, run `python3 scripts/test-compose-install.py`
to check the stock service without demo overrides. Set `JEWEL_IMAGE` when
testing a different local image. The check uses a temporary directory, its own
loopback port and two randomly named Compose projects. It creates a private
repository and a paused Run, then verifies login, commit identity and event
history after restoring into the second project. The first network is released
before creating the second; the source volume is mounted read-only during
restore. Both test volumes are removed on exit.

For a single-client proxy comparison, add `JEWEL_E2E_BENCH_PROXY=1` to that
command. Step 16 starts a non-root nginx baseline sharing only the deployment
container's network namespace, listening on `127.0.0.1:8081`. After traffic
shaping has been removed, the same client on the deployment node reads the
same release directly on loopback, through nginx, and through Jewel over
HTTP and HTTPS. Only the Jewel routes include the Compose network round trip
and SSH channel. All clients use HTTP/1.1 with connection reuse where available;
the sample origin closes connections. Each route gets one untimed warm-up per
path, 100 health requests and 20 downloads of 8 MiB. Each body is checked byte
for byte. JSON lines report end-to-end p50/p95 in milliseconds, median deltas,
time to response headers (`headers_p50_ms`), how many measured requests kept
the same client socket (`reused`) and throughput over summed request time.
This measures serial reads, not
saturated throughput or performance over the public internet.

## Server configuration

`serve`, `doctor`, `migrate`, `backup` and `restore` read the same settings at
startup. Use a trusted working directory. Jewel reads `./jewel.toml` if present,
or only the file named by `JEWEL_CONFIG` when set. An explicitly named file must
exist. Relative paths resolve from the process working directory. See
[`deploy/jewel.example.toml`](../deploy/jewel.example.toml) for the supported
settings. Restart to apply changes.

Precedence, highest first:

1. Nested environment overrides, e.g. `JEWEL__HTTP__PORT=3001` and
   `JEWEL__HTTP__PUBLIC_BASE_URL=https://jewel.example.org`.
2. Existing flat variables such as `JEWEL_HTTP_PORT`, `JEWEL_PUBLIC_BASE_URL`
   and `JEWEL_DATA_DIR`. The stock container supplies the internal HTTP host,
   port and data directory. `JEWEL_HTTP_BIND` controls Compose port publishing.
3. TOML values, then built-in defaults. Use `true`/`false` or `1`/`0` for
   environment flags. Unknown TOML and nested environment fields, zero HTTP
   ports, invalid quota values and malformed origins stop startup before the
   database opens. Import limits are 1–1,048,576; `bench.max_cents` is 0–100,000.

For systemd, set `JEWEL_CONFIG=/etc/jewel/jewel.toml` in the service environment.
With Compose, mount the file read-only and pass the container path in an override:

```yaml
services:
  jewel:
    volumes: ["./jewel.toml:/etc/jewel/jewel.toml:ro"]
    environment:
      JEWEL_CONFIG: /etc/jewel/jewel.toml
```

Keep `JEWEL_MASTER_KEY`, `JEWEL_API_TOKEN` and the legacy `JEWEL_SSH_PRIVATE_KEY`
path in the service environment. Do not put secrets in ordinary settings, URLs
or paths. The Git SSH host key setting is a file path, not the key itself.

### Parallel jobs per workflow

To keep a large matrix from occupying all available workers, set
`max_parallel_per_workflow = 2` under `[jobs]` or set
`JEWEL_JOBS_MAX_PARALLEL_PER_WORKFLOW=2` in the Compose environment.
Restart Jewel with the updated settings. The range is 1–256. Omit the key
or use 0 to disable this limit. A nonzero setting is included in backups;
before downgrading, remove the key from the active configuration and unset
the environment override. Older servers cannot read snapshots with this key.

With a limit of two, the first two eligible jobs of one workflow batch can
run on separate workers. A third waits for a slot in that batch. Another
invocation of the same workflow has its own allowance. Worker capacity,
trust, permissions and dependencies still apply. Queue time counts toward
the workflow deadline. Check running and queued jobs in the run's job list
before reducing the limit. Already running jobs keep their slots until
they leave the running state. Legacy jobs without a batch ID remain independent.

Manual execution also checks the limit. On HTTP 409 `job_not_claimable`,
refresh the job and check its batch and worker availability. A rejected
claim consumes no attempt. This setting limits concurrent jobs; disk space,
CPU time and total jobs across batches need separate controls.

### Workspace budget per workflow

Upgrade all ordinary and trusted Linux workers first. Drain running jobs,
then configure `[jobs]` and restart the controller:

```toml
[jobs]
max_parallel_per_workflow = 3
workspace_mib_per_workflow = 193
```

For Compose, set `JEWEL_JOBS_MAX_PARALLEL_PER_WORKFLOW` and
`JEWEL_JOBS_WORKSPACE_MIB_PER_WORKFLOW`. Omit the workspace setting or
set it to 0 to retain the node's default 2 GiB check. Otherwise the total
must be an integer from 1 to 2048 MiB times the configured slot count.
The controller divides the total bytes equally and drops the remainder.
In this example each slot gets 67458389 bytes, even if the other two slots
are idle. A retry starts with a fresh directory and the same share under
unchanged settings. Other batches have separate budgets. Legacy jobs
without a batch ID and agent workspaces retain the node default.

As a human superadmin, open **Run → Jobs**, expand a job and refresh
**Artifacts** to see the current batch and slot budgets in bytes. The
figures describe the current configuration. They do not measure disk usage
or reconstruct the limits applied to completed or in-flight attempts.
Before downgrading, drain jobs, unset the override and remove this key.
Older controllers cannot restore snapshots containing this setting.

The node must confirm its share before checkout or command execution. If
a job reports an unavailable sandbox after enabling the budget, verify
that all workers have been upgraded. For `workspace limit`, check the
attempt log and reduce checkout size or intermediate output before retrying.
The node samples the directory during execution and checks it again after
each step. Allow headroom for bursts, open unlinked files and directories
still being cleaned up after cancellation or disconnection. Use a bounded
volume or filesystem quota for a hard storage limit.

### Job log retention

In **Run → Jobs**, expand a job and select an attempt number to compare its output with a retry. All log readers can do this. The menu lists attempts with retained output. When the log also contains older segments without an attempt number, select **Unknown** to isolate them. A log containing only legacy output shows each segment as unknown. Selecting a filter keeps the stream open. Select **All** to see messages that arrived for other attempts. Expiry clears the filter and earlier output together.

The first upgrade adds a nullable column with a constraint. SQLite may scan existing `job_logs` while holding the write lock. For large logs, allow time for that check and take a backup before the maintenance window. Older controllers omit the column on write. Reopening the database with the new controller preserves previously recorded numbers and leaves unattributed output unknown.

By default Jewel keeps job logs indefinitely (`jobs.log_retention_days = 0`).
To expire logs 30 days after the job finishes, set `log_retention_days = 30`
under `[jobs]` or set `JEWEL_JOBS_LOG_RETENTION_DAYS=30` in the Compose
environment and recreate the service. The stock Compose file supplies this
variable with a default of `0`; it takes precedence over mounted TOML. The
nested override is `JEWEL__JOBS__LOG_RETENTION_DAYS`. Allowed range: 0–3650.

The scheduler checks at startup and roughly once a minute when idle. Existing
completed jobs qualify immediately based on UTC `finished_at`, including on
upgrade. Take a backup before shortening the window. Queued and running jobs
are excluded. Each pass hides up to 32 completed logs, writes `job.logs_expired`
audit events and reclaims up to 16 segments. A backlog is processed on further
scheduler ticks. Committed purges resume even if the setting returns to zero.
Job status, attempts, Run events and artifacts have separate lifecycles.
SQLite can reuse freed pages; file size need not shrink. This is not secure
erasure: pending rows, WAL and prior backups may still contain earlier output.

### Save a large job artifact

Under **Run → Jobs**, expand a job and select **Save large file**. For files over
32 MiB through 4 GiB, use HTTPS or loopback and a browser with the file save
picker. Choose a destination with room for the entire file and temporary
writes. Wait for **SHA-256 verified** before using the file. On other browsers
use the [range download API](API.md) and verify the complete digest locally.

By default, a temporary network failure can be retried with **Resume** while
the panel stays open. Closing the panel or refreshing stops the transfer.
To continue across a reload, opt in to **Keep encrypted progress** before
starting. Use a private device. The browser needs space for an additional
encrypted copy of the downloaded prefix. If browser storage fills up, the
current download continues without a saved cursor. Keep the panel open.

1. Within 24 hours, return to the same job in the original tab and login
   session. The same job version and artifact must still be available.
2. Choose **Resume saved download** and select the destination again.
   Jewel requests the next range with your current credentials before it
   reopens the cached data. It checks each encrypted block and recalculates
   the entire file digest, including bytes obtained before the interruption.
3. Choose **Clear saved progress** to start over. Cancelling the transfer,
   signing out or completing the save clears the cursor. The file picker
   can leave an empty new file after cancellation. If a final write was
   already closing, verify the resulting file before retrying.

Jewel keeps the cursor in tab session storage and encrypted blocks in
IndexedDB. It stores no destination handle. Browsers may evict cached data.
Expired blocks and leftovers from closed tabs are cleaned up on a later
cache open. The 24-hour limit applies to resuming a transfer. Use the
browser's site-data controls for immediate removal of all local copies.

### Artifact quota per workflow

Set `artifact_mib_per_workflow = 512` under `[jobs]` or supply
`JEWEL_JOBS_ARTIFACT_MIB_PER_WORKFLOW=512` to Compose, then restart Jewel.
Each workflow invocation has a separate allowance of 1–1048576 MiB. Omitting
the setting or using 0 disables the limit. Jobs without a batch ID have
individual allowances. The [parallel job limit](#parallel-jobs-per-workflow)
can be enabled independently.

As a human superadmin, open the run, select a job and choose **Refresh**
in **Artifacts**. The panel shows current usage and the configured limit
for each enabled policy. Counts cover the whole workflow invocation, even
when the selected job has no downloadable files. A full parallel limit
keeps queued jobs waiting. A full artifact limit blocks additional bytes;
an already reserved transfer can still finish. Refresh again after cancelling
a job or collecting a copy to check the new totals.

Jewel reserves the declared `total_size` before sending the first chunk.
Within one batch a digest counts once per worker, including pending uploads
and partial copies. For example, two jobs using the same 300 MiB artifact on
one worker consume 300 MiB. Uploading it on a second worker would require
600 MiB and exceed a 512 MiB allowance. Another batch using the same bytes
on the same worker uses its own allowance. This accounting covers job
uploads only. Keep separate worker disk limits and free-space checks for
workspaces, deployment archives and other workloads.

HTTP 507 `workflow_artifact_quota_exceeded` means Jewel refused additional
bytes for this batch. Smaller chunks do not reduce the reservation. Reduce
the artifact size, wait for collection, or review the configured limit.
Lowering the limit preserves existing copies. A definite refusal by the
worker releases the new reservation. If a reply is lost, check the job's
artifact list before retrying. Pending receipts remain charged until resolved
or collected; expiry alone does not free space. Check
`jewel_artifact_uploads_pending` and `jewel_artifact_uploads_overdue` when
diagnosing delayed collection.

The database tracks new copies even with the limit disabled. Existing job
bindings count on upgrade. Old unresolved uploads with no declared size
reserve the 4 GiB single-artifact maximum. Earlier partial copies with no
record of the originating job cannot be attributed to a workflow. Backups
preserve the accounting records and include a nonzero setting; preserve the
worker files separately. Before downgrading, stop uploads, resolve pending
receipts and remove the setting and its environment override. Older servers
cannot enforce this policy or read a settings snapshot containing the key.

### Job artifact retention

Successful upload receipts extend retention by the requested 1–3650 days
(default 30). Jobs sharing a digest share the longest expiry; the first size
and media type are preserved. HTTP 507 `artifact_storage_full` means a worker
rejected an upload for lack of capacity. Check its `~/.jewel/artifacts` usage
and free space, then retry the rejected chunk. A rejected request does not
extend retention.

Upgrade ordinary workers to `job_artifacts:1` and `artifact_recovery:1`
before accepting new uploads. Keep worker and controller clocks synchronized:
the worker rejects upload requests more than five minutes from its clock.
HTTP 409 `artifact_node_update_required` means the selected node needs an
update. Job copies use `~/.jewel/artifacts/job-<sha256>`; deployment archives
retain their bare digest names. The two copies count separately toward the
same disk budget. The controller records each acknowledged worker, and only
a verified final chunk publishes a download. After job reassignment a member
still needs permission on the original source worker to download its copy.

After a 60-second delay between passes, the collector considers up to 32
copies on ready, confirmed workers with a 45-second SSH budget per pass. It
skips busy digests and rechecks expiry, worker and upload receipt. The node
also checks the published bytes before removal. Do not remove `.lock` files:
they carry the receipt that prevents a delayed request deleting a new copy.
Offline workers defer collection. The controller records the intended receipt
before sending each chunk, then rechecks job version, assignment and access
when accepting the reply. After a lost response, read back the job's artifact
list before retrying. Recovery never publishes an unacknowledged file. After
24 hours the same collector can reclaim an unacknowledged copy if no active
retention covers the digest.
It leaves a different valid receipt alone and retries on a damaged marker.
The age check uses the controller's clock. No expiry is inferred from a
worker file's modification time for a completed upload.
Legacy uploads keep the original download path and require manual review
before removal. Never delete a bare digest on the basis of job expiry alone.

## Linux packages

The **Linux packages** workflow runs for `v*` tags, packaging changes on main
and manual dispatch. Select the trusted commit and native runner for your
machine (`uname -m`: `x86_64` or `aarch64`). Download the matching `.tar.gz`,
`.spdx.json` and `.sha256` files from the same [release](https://github.com/LYOfficial/Jewel/releases)
into an empty directory, or unzip the corresponding Actions artifact there.
Verify the archive and build inventory before extracting.

```sh
sha256sum -c jewel-*.sha256
tar xzf jewel-*.tar.gz
cd jewel-*/
cat REVISION
sudo install -m 755 jewel jewel-node /usr/local/bin/
```

Compare `REVISION` to the full workflow commit. SHA-256 checks file integrity,
not publisher identity. The SPDX inventory covers Cargo and npm lockfiles,
including build-time and optional packages; it is not a list of dynamically
linked libraries. The package includes the embedded UI, SSH node, license,
operating instructions and service examples. Follow the next section starting
at `useradd` for a fresh installation. Git 2.38+, CA certificates and the
OpenSSH client remain host prerequisites.

### Mixed architecture worker pools

A controller can serve Linux workers on both supported CPU architectures.
Use the current [offline helper](../scripts/prepare_nodes.py) with Python 3.11+
and the two original native packages **for the exact controller commit**.
The helper is available on main after beta.1. It makes no network connections
and does not install or execute anything. Use an administrator-owned directory
outside the source tree. Obtain the full revision and both package digests
from the trusted release or accepted build first.

The following example is specific to [beta.1](https://github.com/LYOfficial/Jewel/releases/tag/v0.1.0-beta.1).
Place the original `jewel-x86_64-unknown-linux-musl-c005f62b0e19.tar.gz` and
`jewel-aarch64-unknown-linux-musl-c005f62b0e19.tar.gz` in `$HOME/jewel-packages`.
From a checkout containing the helper, run

```sh
python3 -I scripts/prepare_nodes.py \
  --archives "$HOME/jewel-packages" --output "$HOME/nodes-c005f62b0e19" \
  --revision c005f62b0e191961d9ba21f03109a69219cc9cf2 \
  --x86-64-sha256 027591aff5011256b0a886589511908b8c67bbe3a6b5b0ab77aaa078e1d9f786 \
  --aarch64-sha256 c9a8abd2cde42c8125c3c50a87b728828de1beffe6711b9bd8f5f939ce1daa1d
(cd "$HOME/nodes-c005f62b0e19" && sha256sum --strict -c SHA256SUMS)
```

Both package hashes, full revisions and ELF architectures must match before
writing the new directory. Existing destinations are refused. Discard any
incomplete output after a write error and retry in a new directory. The
result contains the two fixed node filenames, `REVISION` and `SHA256SUMS`.
New Linux package builds also produce a `jewel-worker-nodes-<full commit>`
Actions artifact after checking the packaged payloads over loopback SSH.

Keep the controller's own `jewel-node` in place. Native and Docker builds
from the same revision can have different byte digests. Install **only the
other architecture** beside a native controller as a root-owned regular
file with mode 0644. The controller reads the file for upload. The worker
installs it with mode 0700.

For a Docker amd64 controller, an override can mount the ARM64 file read-only.
Use an absolute path to the verified file on the Docker host, for example

```yaml
services:
  jewel:
    volumes:
      - type: bind
        source: /srv/jewel/nodes-c005f62b0e19/jewel-node-aarch64
        target: /usr/local/bin/jewel-node-aarch64
        read_only: true
        bind:
          create_host_path: false
```

Keep the original Compose project, data volume and approved image. Verify
the merged configuration and recreate the controller in a maintenance window.
On each controller upgrade replace the extra file with the new matching
build or remove the mount. A suffixed file takes precedence over the default.
Check a worker's architecture and bundled digest against `SHA256SUMS` before
an update. On main, [rolling updates](#rolling-worker-updates) can include
both architectures. Loopback checks simulate the SSH peers. Native package
checks run each executable on its own CPU.

## Linux service without Compose

Install Git 2.38+ (for `merge-tree --write-tree`), CA certificates and OpenSSH client utilities. Build the
embedded service and node on the target architecture with Rust 1.94 or newer.
The repository includes the exported UI. To rebuild it, first run `npm ci`
and `npm run build` in `web/` with Node 26. On a new Debian/Ubuntu host:

```sh
cargo build --release --locked -p jewel-server -p jewel-node
sudo install -m 755 target/release/jewel-server /usr/local/bin/jewel
sudo install -m 755 target/release/jewel-node /usr/local/bin/jewel-node
sudo useradd --system --user-group --home-dir /var/lib/jewel --shell /usr/sbin/nologin jewel
sudo install -d -m 700 /etc/jewel
sudo sh -ec 'umask 077; set -C; { printf "JEWEL_MASTER_KEY="; /usr/local/bin/jewel gen-master-key; } > /etc/jewel/jewel.env'
sudoedit /etc/jewel/jewel.env
```

Back up the environment file and add `JEWEL_PUBLIC_BASE_URL=https://jewel.example.org`
with your actual origin. Keep the service and node binaries together. The
unit creates `/var/lib/jewel` with mode 0700, runs `doctor` before startup,
listens on loopback and has no Linux capabilities.

```sh
sudo install -m 644 deploy/jewel.service /etc/systemd/system/jewel.service
sudo systemd-analyze verify /etc/systemd/system/jewel.service
sudo systemctl daemon-reload
sudo systemctl enable --now jewel
curl -fsS http://127.0.0.1:3000/readyz
sudo cat /var/lib/jewel/bootstrap-admin.txt
```

Check `journalctl -u jewel` for startup errors. Stop the unit before upgrades
or offline maintenance. Run maintenance as `jewel` with
`JEWEL_DATA_DIR=/var/lib/jewel` and the same configuration as the service.

## HTTPS in front of Jewel

Use **one** of the examples in `deploy/` on the same host as the forge.
Replace every `jewel.example.org` with your DNS name. Both examples forward
to `127.0.0.1:3000`, exclude `/metrics`, support HTTP upgrades and streaming
SSE, and allow more than the Git handler's ten-minute deadline. Keep access
logs disabled or redact query strings and credentials in every proxy layer.

- **Caddy**: merge `deploy/Caddyfile` into `/etc/caddy/Caddyfile`, validate
  with `caddy validate --config /etc/caddy/Caddyfile`, then reload Caddy. Use
  public DNS and forward ports 80 and 443 for automatic certificate issuance.
- **Nginx**: install a valid chain and private key, adjust both paths in
  `deploy/nginx.conf` and include it once inside `http {}`. Run `nginx -t`
  before reloading. The 1 GiB request limit allows Git pushes; Jewel enforces
  smaller limits on other endpoints.

Check `https://jewel.example.org/readyz` and access metrics locally. The
built-in proxy can terminate HTTPS directly for deployed applications; the
forge hostname is reserved. Use separate addresses for overlapping ports, or
forward 80/443 to unprivileged listeners on a dedicated application ingress.
Keep Jewel running as its service user.

After `docker compose build jewel`, run `python3 scripts/test-front-proxies.py`
with Linux Docker, OpenSSL, Python 3.10+ and Git 2.40+ to exercise both examples
with a temporary certificate, isolated data and loopback-only TLS ports.

## Interface language

Use the language menu at the top right of the sign-in page or the workspace
to choose 简体中文, 繁體中文 or English. This browser stores `jewel_locale`
for the current origin and shares changes with its other tabs. Changing the
language preserves form values and the current page. Repository content,
user-written text and raw logs are displayed as supplied.

## Install Jewel on a phone or desktop

Open the site over HTTPS (loopback is also supported for local testing).
In **Personal settings → Install Jewel**, use **Install** if the browser
offers a native prompt, or use its menu or share sheet to add the site to
the home screen. Serve `/sw.js` as JavaScript with revalidation enabled,
and keep `/manifest.webmanifest` and `/assets/` accessible before login.

After the first successful service worker activation, a network failure
while opening `/` or a `/#/...` link displays a standalone retry page in
the saved language and theme. It reloads the original link when the browser
comes online. The worker stores no repository data, API responses or
application bundles in Cache Storage. It does not queue edits or handle
OAuth callbacks, query URLs, or server-generated error responses.

If the sign-in page is already open when the browser reports going offline,
keep it open to retain your input. Password sign-in, connecting with a deployment
token, and third-party sign-in and registration are disabled until the browser
reports a connection. You can still cancel an open token dialog to clear its
input. Continue manually once the notice disappears. Reconnecting does not
submit credentials or establish that the server is reachable.

The sign-in page includes its own translations. When connecting or restoring
a session, Jewel downloads the workspace translations alongside the session
check. If that script fails or takes over 30 seconds, check the connection
and choose **Refresh**. The page reloads the current link and checks the saved
session again. It does not submit the password again. If the problem persists
after an upgrade, check whether the HTTPS endpoint serves the JavaScript
files referenced by the current release under `/_next/static/chunks/`.

The separate request for workspace data (`GET /api/v1/bootstrap`) has a
30-second timeout including the response body. If the connection drops or
the request times out on startup, choose **Refresh** in the alert to read
the data again on the same page. Jewel does not retry the failed prefetch
automatically or resubmit credentials.

## Administration reports

Sign in as a human superadmin and open **Admin → Audit log** (`/#/admin`).
Search for an event code, actor, current login or resource UUID. Select an
event to expand the timestamp and full identifiers. A search checks one
batch at a time: continue with **Next** even if the current batch has no
matches. **Refresh** starts at the newest entries with the submitted filter.
Clear the search box and submit to see all events. Search terms stay out
of the URL. Only metadata is available; client submissions cannot supply
the top-level event code or actor.

SQLite triggers reject edits, deletions, replacements and out-of-order
inserts into `audit_log`. This protects normal SQL writes, not an attacker
who can replace the database or drop its triggers. Keep protected offline
backups and monitor data volume growth. There is no automatic audit expiry.

### Historical gateway costs

A human superadmin can open **Admin → Usage** (`/#/admin/usage`) to see the last
30 UTC days. On the main branch, choose a month and select **View month** to
review that UTC calendar month. Select a bar or use the arrow keys, Home and End
for one day. The repository and model rankings show the ten busiest entries by
tokens. The total includes all entries.

- Settled estimates use the rates recorded when each call was admitted.
- Reserved estimates may change when usage arrives. A missing provider usage
  report can leave an estimate reserved.
- Unpriced calls include calls before this feature was installed and calls with
  no configured rate. Their token counts are included. They are excluded from
  dollar amounts. Missing prices cannot be recovered from a later policy edit.

The estimates use the shared price at admission, falling back to a credential's
pinned price if the shared policy is off. A request is counted once even when
both limits apply. See the [reporting contract](API.md#audit-search-and-gateway-usage)
for exact units. Standalone evaluations have separate reports. Use the provider
invoice to reconcile actual charges.

### Model spending limits

In **Models → Model spending limit** (`/#/models`), a human superadmin can enable a separate spending limit per Run for each model profile. Enter both prices in US cents per million tokens and the cap in US cents. Settings are off on upgrade. Use a cap of **zero** to block new gateway calls; disabling the setting removes the shared cap. Probes, evaluations and requests already sent are unaffected. Refresh after a concurrent edit or unconfirmed save. Search the audit log for `gateway.budget` to identify changes.

On the next request the shared balance includes all earlier attempts and pending reservations at current prices, including usage before the policy was enabled. A token-specific cap stays at its original prices. Missing provider usage keeps the reservation. A large request may be refused even when the eventual token count would be lower. See [Gateway spending limits](API.md#gateway-spending-limits) for accounting rules. Use provider-side quotas for an invoice ceiling.

`jewel_gateway_retries_total` counts extra chat attempts observed by the running process, including failures before response headers. Compare its rate with `jewel_gateway_response_headers_seconds_count`. A sustained increase can indicate provider overload or connection trouble. The durable usage page counts attempts, including rejected ones. A one-request-per-minute credential (including the independent reviewer) cannot make a second attempt during backoff. Probes and independent evaluations do not use chat retries.

### Use an OpenAI Responses model

1. In **Models → Add model**, enter a new profile name, model ID, the provider's HTTPS base URL (for example `https://api.openai.com/v1`) and its key. Select **OpenAI Responses**. Check the scope before saving. A profile with this label saved by an older release stays inactive; register a new name after upgrading.
2. As a human superadmin, select a test on the model card. The tool test never executes the returned call. The streaming test asks for `ready` and verifies that the text fragments match the completed message. If the response is invalid, check whether an intermediary converted the event stream to JSON or the model emitted extra output such as reasoning. **Image recognition** sends a generated six-color chart and asks for the order of the colors. The context check reads advertised limits. All four tests share a 30-second cooldown per profile. Check the result and usage before retrying manually. Tests may incur charges outside the Run budget. Review provider billing and retention terms: `store: false` requests stateless generation, and the provider still receives the supplied inputs.
3. Set the per-Run spending limit before using a paid model. In **Repository → Settings → Agent models**, choose the coder, save, reload and check the model in the new task preview. Use a model that supports non-streaming text and one function call per turn without saved response IDs. Verify the committed diff and usage before approving work.
4. Before downgrading, finish active Runs and rebind to a supported profile. Older versions cannot issue or use gateway credentials for Responses. A change of repository bindings only affects new Runs.

## Organization membership

In **Admin → Users and organizations**, a signed-in human superadmin can create an organization, open **Manage members**, select an existing login and confirm a role change. Except for **Team only**, the role covers **all** current and future repositories whose owner equals the organization slug. Guests and reporters can read code; developers and maintainers can also push to unprotected branches. Owners can also import repositories. Only instance superadmins manage membership. These roles do not grant access to personal tasks, discussions, models or servers.

Select **Remove** to end membership. Signed-in users keep baseline read access to public and internal repositories. Existing Git tokens stay scoped to their repository and are checked against current permissions; restoring access can make an unexpired token usable again. Revoke the token separately if needed. After a conflict or a lost response, refresh the roster and check the current role before retrying.

### Share one private repository with a team

1. As a human superadmin, open **Admin → Users and organizations**. Under **Manage members**, choose **Team only** for someone who needs selected repositories. **Guest** already gives read access to every repository in the organization.
2. Open **Manage teams**, select **New team**, name the team, select the member, and grant read or write access for the intended repository. Save and reopen the panel. Check from the member's account that the intended private repository appears and unrelated private repositories do not. Write access is subject to branch protection.
3. To revoke access, clear that grant or remove the member from the team. Check other teams, the organization role, direct grants and visibility if access remains. Removing organization membership drops all team memberships in that organization; adding the account back does not restore them. A team cannot delegate administration, grant access to personal tasks or authorize deployment.

### Request a team signature for a path

1. Give the team explicit read or write access to the organization repository. In **Repository → Settings → Path approvals**, a human superadmin can add `src/ @acme/reviewers` to require a member of `acme/reviewers` to review changes under `src/`. Keep each personal or team requirement on its own line. Team rules belong to platform settings, not `.jewel/owners`.
2. Open a matching PR as the administrator. Share the team approval link with a reviewer. The link is not a credential. The reviewer signs in with their own account and checks the two branch tips, the code diff and all their matching assignments before signing. For automatic merges the reviewer can also open the pending assignment from the inbox after checks pass.
3. Refresh the PR and verify the signer. Team signatures do not replace a required personal approval or start a manual merge. After a changed head, PR edit or policy change, review the new snapshot. If a response was lost, reopen the link and check the current signatures before taking any further action.

On rollback to a pre-team-approval binary, automatic scheduling pauses for repositories with team rules. New merge reservations and policy replacements are rejected, even on unrelated paths. The older editor cannot display the complete policy. Restore a team-aware version before editing it or merging. Re-upgrading rechecks legacy waits against their existing jobs. Recovery of an already published Git transaction remains available.

## Prepare your first agent run

On `main` after the first beta, a signed-in user with no visible runs sees a guide on the dashboard.
If a run was omitted because its record is damaged, the guide stays hidden.

1. Create or import a repository. You can [commit a README](#first-commit-in-the-browser) and work with branches and pull requests without a model or worker.
2. Return to the dashboard. Choose a project and select **Check requirements**. Only projects you can create tasks in are listed. The check reads branch heads, model bindings, your coding options and the most recent worker reports. It never contacts a model or starts a probe.
3. If needed, make the first commit, have an administrator configure a coding profile and [prepare a standard worker](#prepare-a-worker). The worker must be authorized for the account and have passed its agent sandbox probe. Trusted job workers do not count. Select **Check again** after a change.
4. Select **Set up task**. The form stays on the checked repository and reads its models again. If the project has no bound coder, explicitly select one of the profiles available to you. Check the model and review policy before submitting.
5. Creating a task also creates a run. Review the run before dispatching the agent. The check does not reserve capacity or prove provider availability. Dispatch and execution have their own authorization, capacity and budget checks. Group runs have additional worker requirements.

The standard **New task** entry remains available for manual workflows. A run created without a coding model cannot be dispatched later. Select a model when creating a new run.

## First commit in the browser

Under **Repositories → New repository**, keep `main` or enter another default
branch such as `release/start`. Open **Clone** to check the branch name and
copy the Git URL. Creating the repository sets its symbolic `HEAD`; the branch
itself appears after the first commit.

In an empty repository, choose **New file** on the Code page, enter a path
such as `README.md` and write the content. Add other files if needed, enter
a commit message and choose **Create first commit**. This creates the default
branch and protects it from subsequent direct edits. An empty file is valid.
If another user starts a push or initializes the repository, copy any drafts
before refreshing. Check the new branch before trying again. You can also
initialize the default branch by pushing with Git.

## Rename a repository

As a human superadmin, open **Repository settings → Rename repository**.
Review both addresses before confirming. The old address stops working and
cannot be reused, even by the same repository. There is no redirect. In each
clone run `git remote set-url origin <new-clone-url>` and check `git ls-remote
origin HEAD`. For SSH use the new SSH clone URL. Update external integrations
that store the old path. Repository ID, refs, issues, access grants and PRs stay
with the repository. Exact `repository:owner/name` model scopes move with it;
choose another name if a model already targets the destination.

Let Git transfers and editor operations finish. Apply the same Run and
workflow precautions as for [a default branch switch](#switch-the-default-branch).
After an uncertain receipt, check the repository list by ID and verify the
remote before making any further change. A second rename cannot restore a
retired address.

The data volume must support hard links and atomic, no-replace directory
renames. Startup and periodic maintenance reconcile `repository_rename_intents`
against the SQLite commit decision. A moved but uncommitted directory returns
to its old path only with matching hard links to its original `HEAD`. The
`jewel-import-id` barrier blocks Git access during the move. Backup and restore
reject outstanding intents or leftover witnesses. If startup fails or
`jewel_repository_renames_pending` persists, stop Jewel and preserve the entire
volume, including WAL, both paths, `.jewel-rename-*` and hard links. Do not
delete markers or move directories manually. Restore a verified paired
snapshot on a fresh volume when ownership cannot be established. For a
downgrade, use the matching pre-upgrade database and Git snapshot together.

## Switch the default branch

In **Repository settings**, select **Switch default branch**, choose an
existing branch and compare both commit IDs before confirming. This requires
a personal repository owner or a human superadmin. New clones, browsing and
new PRs with no explicit target use the new default. Existing branches and
PR targets stay in place. The new default and `main` are protected; an old
non-`main` default loses that protection. Review its permissions and the
workflow files on the new branch first. In an existing clone, use
`git fetch origin` and `git remote set-head origin --auto` to refresh the
remote default without changing your working branch.

Finish active Runs, agent PRs, jobs, handoffs, merges and outstanding
deliveries first. A merged Run with no pending work is allowed. Stop active
schedules, push triggers and PR watches, settle pending checks and revoke
outstanding workflow grants. Re-enable only after reviewing the new default.
Direct YAML jobs using `actions/checkout` without a ref cannot be retried
after a switch, even if the original default is restored. This includes
forced retries and group retries containing such a job. Submit a new plan.

Jewel uses Git's files backend and a volume supporting hard links and atomic
file replacement. While Git holds the two branch locks, Jewel journals the
change in `default_branch_intents` and replaces the bare `HEAD`. Startup and
periodic maintenance use SQLite's committed decision and the hard-link
witnesses in `jewel-default-pending` to finish or undo an interrupted change.
No branch tip is reconstructed. A marked repository is hidden from new Git
and code browsing requests. Other repositories can still be served if the
marked repository needs inspection. A mismatch without a marker can prevent
startup. Backup and restore refuse unresolved changes.

If `jewel_default_branches_pending` stays nonzero, stop Jewel, preserve a
copy of the full data volume including SQLite sidecars, and inspect `HEAD`,
both branch IDs, the journal and witnesses together. Check for other Git
processes before investigating stale locks. Jewel never removes unknown files
or stale Git locks automatically. Do not delete the marker or edit SQLite to
force progress. Restore a verified backup to a fresh volume if the decision
cannot be established.

## Repository creation recovery

The repository volume must support hard links and atomic, same-filesystem
directory renames that refuse to replace existing targets (Linux `RENAME_NOREPLACE`).
Jewel initializes an empty bare repository without host Git templates
in `repos/<owner>/.jewel-create-<nonce>/repo`. The sibling `jewel-import-id`
is a private hard link to the repository marker. Git HTTP, SSH and code
browsing reject marked directories. Offline backup and restore refuse a
staging directory or pending marker.

After a disconnect or process exit, check the repository list and
`jewel_repository_creations_pending`. Jewel reconciles each recorded intent
before serving requests and retries during the import scheduler's idle cycles
after a minute. It waits for any SQLite writer to finish. A committed
repository is retained; an uncommitted installation is moved back into
private staging only with matching identity, branch and hard-link evidence.
The service only removes the known empty Git layout from private staging
before clearing the intent. Unexpected files, objects or refs block cleanup.

If the gauge persists, check the `repository creation needs inspection` log
for the repository ID. Stop Jewel and preserve the database with its WAL
and the repository volume, including hard links. Compare the corresponding
`repository_creations` and `repositories` rows with the directory, symbolic
`HEAD` and marker file identities. A copied marker is insufficient. Do not
recreate links or delete a repository based on its name. Restore a known
consistent snapshot if ownership cannot be established.

## Editing files on a phone

Choose **Edit** on a writable text file. Open **Repository file tree** to switch
files on narrow screens. Enter a line number starting at 1 and press Enter or
use **Go** to place the cursor at the start of the line. Indent or outdent the
current line or a selection. Each open file has its own undo and redo history.
Switch to the diff to review your changes before committing. Check the full
list of changed files: the commit includes edits in other tabs too.

### Saving drafts while editing several files

Open an existing text file, edit it and choose **Save draft**. For each other
file you want to keep, select its editor tab, check the path in the draft bar
and save separately. Wait for confirmation each time. Jewel encrypts up to
256 KiB of UTF-8 text per file in browser session storage. Browser quota also
applies. Git stays unchanged. Use **Replace draft** to update one saved copy.
The list of open tabs, later edits, undo history, commit form, new files,
renames and deletions are not saved.

Within 24 hours, use the same browser tab and login, select the same source
branch, open a file and choose **Edit → Restore draft** before typing. Use
the editor file tree to reopen the others and restore each one you need. Jewel
checks the current write permission, repository and branch tip before inserting
the saved text. If the branch moved, restoration is blocked. **Discard draft**
removes the saved copy. Closing the tab, changing login or clearing site data
can make drafts unavailable. Use HTTPS or localhost and allow session storage.

Review all changed files before submitting. One commit includes the edits in
all open tabs. A confirmed response clears the saved copies for changed files
you saved or restored during this edit. Closing a file and editing it again
without restoring its draft leaves that copy alone. If a response is lost,
Jewel checks the target branch and blocks resubmission while an open file has
an unconfirmed draft. Compare the branch history and contents of each file
before discarding its pending record. The warning shows the affected path
when several files are open. A matching branch name alone cannot confirm a commit.

## Moving and deleting files in the browser

Open an editable text file and choose **Edit**. **Rename file** takes a path
relative to the repository root. **Delete** marks a file for removal and shows
the proposed deletion. Undo either operation before committing to recover
your draft. The changes list includes the original and new paths. All changes
are submitted together. Use a new branch when editing a protected branch.

If someone pushes first, compare the latest source with your draft. For a
rename without text edits, the result starts with the latest source. If the
destination is taken, pick a different path. Confirm each deletion again
after reviewing the latest file. If the source disappeared or is no longer
editable, copy your draft before refreshing. Drafts live only in the open tab.

## Branches and tags

Open **Repository → Branches** to filter branches by name or switch to **Tags**.
The tag filter searches names across pages, including nested names like
`releases/v2`. It ignores case and treats `*` literally. Clear the field to
return to the first page. Jewel filters direct names before looking up each
distinct matching object once. This optimization uses a per-request scan under
4 MiB with at most 65,536 matches and 512 distinct objects. If a representative
ref changes, or a size limit is exceeded, Jewel streams Git's full date sort
instead. Deep pages on repositories with many distinct objects can take longer.
Up to four tag requests run concurrently; retry a 429 after other reads finish.
The short object ID copies the full ID. On an annotated tag this is the tag
object itself. **Commits** expands the history of the target commit shown when
the list was loaded. Tree and file tags have no commit history. A lightweight
tag has no creation timestamp; the date shown is its target's commit date.
Refresh after a branch or tag is moved or deleted. History is available only
while a direct branch or tag still reaches that commit.

With code write permission, choose **Tags → Create tag**. Check the source
branch and full commit ID, then leave the annotation blank for a lightweight
tag or enter release notes for an annotated tag. Jewel uses your signed-in
username and its no-reply address. If the branch moved, refresh the dialog to
review the new tip without losing the draft. An existing tag cannot be replaced.

To delete a tag, check its full **object** ID and type its exact name. A new
annotation is a different object even if the commit is unchanged. A stale
confirmation cannot remove it. If the response is lost, refresh and verify the
actual ref. The `web_tag.prepared` audit entry records permission under Git's
locks, not the final outcome. It omits the annotation. Git can leave an
unreferenced tag object after an aborted operation.

In **Commits** or an expanded history, enter a repository-relative file or
directory path, then select **Search**. The path is literal: `*` is not a
wildcard. **All commits** clears the filter. The list follows Git's path
history without following renames. Each page of 20 starts from the same tip,
including after a new push. Use **Refresh** to pick up the latest tip. If a
force push or deletion makes the old tip unreachable, refresh before retrying.
The short ID on each row copies that commit's full ID.

## Repository members

Open **Repository → Settings → Repository members**. Enter an existing member's exact username, select a role and confirm the repository and account. Personal owners and instance superadmins may grant administrator access. A repository administrator can manage other members' read and write access, but cannot change administrators, grant instance privileges, or access project models and deployments through this role.

Select a member to edit or remove their direct grant. The list shows the access that would remain after removal. For example, a developer in the parent organization keeps write access even with a direct read-only grant. To stop access, check direct grants, teams, the organization role and repository visibility. Removing an administrator leaves their previous grants to others in place. Refresh after a conflict or a lost response. Revoke personal tokens separately if they should stay disabled after regranting access.

## Repository visibility

Under **Repository → Settings → Visibility**, personal owners and instance superadmins can switch between private, internal and public. Check the repository name and audience before confirming. Internal and public both give all signed-in members read access to the full code history. Anonymous access is disabled. After switching to private, review remaining direct, team and organization grants. Previously downloaded copies cannot be recalled. If confirmation fails, refresh the member list to check both visibility and grants before retrying.

## Personal Git tokens

Sign in to **Personal settings → Personal Git tokens** over HTTPS or on
localhost. Choose a unique name, one repository, read-only or read and push,
and 1–365 days (default 30). Each user can have 32 active tokens. Store the
token when it appears; Jewel only saves its SHA-256 hash. If the response is
lost, refresh the list, revoke the entry and create a new token.

Copy the HTTPS URL from **Clone**. Supply your Jewel username and enter the
token at Git's password prompt. Keep tokens out of URLs and command history.
For multiple repositories on one host, configure Git to distinguish paths:

```sh
git -c credential.useHttpPath=true clone https://forge.example/git/alice/demo.git
git -C demo config credential.useHttpPath true
```

The token also works as a Bearer credential on the repository's Git Smart
HTTP endpoints only. It grants no browser or REST API access. Pushes retain
branch protections and use the owner's existing push workflow grants. Jewel
checks current access at the request, after staging its body, in `pre-receive`
and when Git locks the refs for an update. Authenticated HTTP fetches recheck
before streaming and on the next output chunk after each one-second window.
Revocation cannot recall buffered bytes or undo a push past the final check. Removing access
blocks use while the permission is absent; revoke the token to retire it
permanently. Signing out ends the browser session; changing the account
password revokes all its personal Git tokens.

## External agent Git tokens

In **Admin → Users and organizations → External agent Git tokens**, a human superadmin can
choose a repository, a non-interactive agent username (3–40 characters), a
scope (1–40) and a lifetime of 1–30 days (default 7). Both names must start
with a lowercase ASCII letter and contain only lowercase letters, digits and
hyphens. Each repository and prefix pair can have one active token. The
instance limit is 256. Copy the token once and store it in a credential helper.

Agent usernames reserve a case-insensitive namespace, including after the last
token expires. Do not use the name as a repository owner, organization slug or
human login. Existing collisions block both issuance and Git access; resolve
the naming conflict and revoke old tokens before issuing replacements.

For username `build-bot` and scope `docs`, enter `build-bot` and the token
at the HTTPS prompts, then push under the prefix shown in the form:

```sh
git -c credential.useHttpPath=true clone https://forge.example/git/alice/demo.git
git -C demo -c credential.useHttpPath=true push origin HEAD:refs/heads/agent/external/build-bot/docs/update
```

The token can read the whole repository. It can create, update and delete
branches under its prefix, excluding protected branches and symbolic refs.
The server rejects a mixed out-of-scope push before updating any refs. Keep
each push to 32 refs or fewer and each full ref name to at most 255 bytes.
The token cannot start a browser session, use the general API, or inherit a
human's push workflow grants. No built-in Run is created for these branches.

Revoke by token ID in the same panel. Changing the issuer's password or
removing their superadmin role also revokes the token. Reissuing an identical
prefix does not restore the old credential. The Git hook checks the original
token ID again while the refs are locked. The `agent_git.prepared` audit event
records the actor, token ID, receipt and authorized updates at that point;
it is not confirmation that Git completed the transaction. As with personal
tokens, revocation cannot undo an update past its last authorization check.

## Git over SSH

Git SSH is off by default. Use a dedicated persistent OpenSSH host key,
distinct from the worker login key. For example, create it once as the
container user in the existing volume:

```sh
docker compose run --rm --no-deps --entrypoint ssh-keygen jewel -q -t ed25519 -N '' -f /data/git_host_ed25519
docker compose run --rm --no-deps --entrypoint ssh-keygen jewel -lf /data/git_host_ed25519.pub
```

Keep the key in a separate secure backup. Add a Compose override and recreate
the service. This example publishes only to the local machine:

```yaml
services:
  jewel:
    ports: ["127.0.0.1:2222:2222"]
    environment:
      JEWEL_GIT_SSH_BIND: 0.0.0.0:2222
      JEWEL_GIT_SSH_HOST_KEY: /data/git_host_ed25519
      JEWEL_GIT_SSH_PUBLIC_PORT: 2222
```

Register your **public** key in **个人设置 → SSH 公钥**, then use the SSH URL
under **克隆**, e.g. `git clone ssh://git@127.0.0.1:2222/admin/demo.git`.
Compare the server fingerprint with the `ssh-keygen` output before connecting.
The UI uses the browser hostname and the advertised port (defaults to the bound
port). Only `git` with Ed25519 authentication is supported. The first push can
initialize the default branch. Push subsequent work to a topic branch and open
a PR. An SSH transfer is limited to ten minutes and a 1 GiB input pack. Run
`python scripts/test-git-ssh.py` after a debug build to exercise both protocols.

## Webhook delivery

In repository settings, a human superadmin can add up to eight [signed
callbacks](API.md#repository-webhooks) per repository (128 per instance).
Use an HTTPS session. Back up `JEWEL_MASTER_KEY` separately: it encrypts
the destination URL and signing secret. The host, event set, delivery IDs,
ref names, OIDs and state are visible in the database. Keep secrets out of
ref names. The receiver must be reachable on public TCP 443. Every attempt
checks all resolved addresses, rejects mixed public/private results, pins
the first validated address and verifies the original TLS name. Clients do
not follow redirects or use environment proxies. Send a test after setup;
204 from the management endpoint only means the test was queued.

The dispatcher rotates among due destinations, with four concurrent attempts,
60-second leases, a 12-second overall timeout and an 8-second HTTP timeout.
Non-2xx and transport failures retry after 5, 30, 120 and 600 seconds. Check
the last HTTP status or error category in the recent deliveries. No response
body is stored. Failed deliveries stop after five attempts. Removal cannot
recall a request already sent. Ordinary restarts retain the queue. Offline
`restore` pauses all hooks and clears pending sends and push reservations;
review the destination before resuming on the intended host only.

To investigate a missed callback, open the subscription in **Repository
settings → Webhooks** and expand its recent deliveries. Open history and
filter for failures to find older terminal errors. Compare the full delivery
ID with `X-Jewel-Delivery` in the receiver's logs. A timeout can occur after
the receiver has processed a request. Check the receiver before taking any
corrective action. Switch to all states to see requests still being retried.
If an older page expires during cleanup, return to the newest results.
Opening or refreshing history does not queue a test or retry a delivery.

Monitor `jewel_webhook_pending`, `jewel_webhook_failed` and `jewel_webhook_dropped`.
These gauges cover existing hooks only. Each retains 100 terminal rows and at
most 1024 pending rows. A full queue counts excess events as dropped without
blocking other destinations. Investigate sustained backlog and any increase
in drops. Reconcile missing events from repository and run history; there is
no automatic backfill or manual redelivery.

PR, review, run and deployment changes enqueue in the transaction that writes
them. Imported history and internal Git writes do not emit push events.
For subscribed Git receives, quarantine reserves a receipt before publication.
At most 256 concurrent reservations are allowed; failures here reject the
receive. Normal exit releases reservations and interrupted ones expire after
11 minutes. Git's `committed` and `post-receive` callbacks consume the same
requested update fingerprints, so either callback can confirm an ordinary
direct update. Only UTF-8 branch and tag refs of at most 512 bytes with changed
SHA-1 OIDs qualify. Above 1024 requested updates only `post-receive` is used;
the first 1024 accepted updates are eligible and excess ones count as dropped.
A crash or database failure before any positive confirmation can lose a push
notification. This gap is not measured by the overflow gauge. A later matching
OID is not proof that a particular writer succeeded.

## Git push storage and hooks

For browser Bearer sessions, personal Git tokens and SSH keys, Jewel rechecks
the original credential and current repository access both in quarantine and
at the locked `prepared` phase, even without a workflow. Registering the same
public key again does not authorize a push started under the old registration.
A rejection after quarantine can leave unreachable Git objects. Revocation
does not reverse an update past the last check or recall buffered bytes.
Active SSH fetches pause every 250 ms to recheck the account, key registration
and read permission. Failed or timed-out checks close the channel.

Web edits and new branches also recheck the session and write permission while
Git holds the reference locks. An expired session, changed login name, lost
permission or unavailable final authorization aborts the transaction. The
editor rejects symbolic destinations. Refresh access before retrying a 403.

Smart HTTP and SSH pushes require space above `data.reserve_mib` on the
data, bare repository and objects volumes. The smallest headroom, capped
at 1 GiB, limits the incoming pack. HTTP also needs room to stage the
decoded request. Jewel samples while forwarding input (250 ms intervals)
and checks again in `pre-receive` while new objects are quarantined. Under
pressure Git can reject the push before updating refs. This does not impose
a hard quota on expansion or concurrent writes. Normal clones still work
below the reserve; HTTP fetch negotiations over 64 KiB need scratch space.

Internal Git writes require an additional 1 MiB above the reserve for metadata,
plus the supplied file content for edits, checkpoints and workspace returns.
Creation checks the nearest existing parent before `git init`. The editor,
checkpoint, workspace return, agent and merge paths check again while Git
holds the prepared transaction's ref locks. A late
refusal can leave unreachable objects for normal Git maintenance. These checks
do not bound the size of a merge tree. Under pressure, automatic merge
candidates wait; opening a PR still returns the diff but skips `merge-tree`
and disables approval in the UI. Recovery of existing publication receipts
remains enabled. Restore space on all affected mounts, refresh, and recheck
the branch before retrying an operation that returned `git_storage_full`.

All pushes require executable Jewel hooks on the data volume, including
when no workflow is enabled. An existing receive hook in the repository's
effective hooks directory blocks pushes to avoid silently bypassing it.
Check the mount options and `git rev-parse --path-format=absolute --git-path hooks`
in the bare repository if reads work but pushes fail. Do not remove a local
policy hook without first accounting for its requirements.

## Interrupted push checks

Opt-in push workflows require Git's files ref backend, executable service hooks
and hard links within the bare repository. When Git prepares a matching ref,
Jewel reserves the receipt in SQLite and links the ref lock file into
`jewel-push-proofs/` outside `refs/`. A preparation error rejects the Git
transaction. Inspect the remote refs after a failed multi-ref push: earlier
transactions in a non-atomic push may already have succeeded.

Git's committed callback marks the proof `.ok` before confirming the receipt
in SQLite. `post-receive` repeats confirmation for successful refs. Aborted
transactions discard their reservations. If both confirmations are interrupted,
Jewel checks for the matching `.ok` file or verifies that the prepared file
and published branch are still the same file with the expected commit. A
matching OID alone is insufficient. The first check is due after five seconds;
missing proof is checked again every ten seconds, in order per grant. After
eleven minutes without proof the receipt is skipped, freeing the queue.
Check `push.recovered` and `push.unconfirmed` in the audit log. On an unconfirmed
result, inspect the remote history and run a separate check on the desired
version. A later ref replacement or copying files to a fresh volume can lose
file identity before confirmation. Never edit the proof files to force a run.

Every minute Jewel removes up to 256 completed receipts older than 30 days.
Removing the grant drops its receipts immediately. Jobs and audit records are
independent of this cleanup.

## GitHub and Gitee sign-in

Configure `JEWEL_MASTER_KEY` and set `JEWEL_PUBLIC_BASE_URL` to the exact HTTPS
origin used by browsers (HTTP is allowed on `127.0.0.1` and `[::1]` for local
testing). Use **管理 → 用户与组织 → 第三方登录** to copy `/oauth/github/callback` or
`/oauth/gitee/callback` with that origin, register an OAuth app, then save its
client ID and secret. Forward callback requests to Jewel without logging query
strings. The callback must return to the initiating tab within ten minutes.

Both providers start disabled. Sign in locally and use **个人设置 → 关联账号**
first. Login does not create accounts or grant repository scopes. Changing the
client credentials or restarting Jewel discards outstanding authorizations.
Disabling a provider deletes its client credentials but preserves links.
The offline test uses a temporary local CONNECT fixture and private CA scoped
to forge requests (`JEWEL_FORGE_PROXY` and `JEWEL_FORGE_CA`); leave both unset
in production.

### Invite a new user through GitHub or Gitee

Registration is closed by default. Verify the intended person's stable numeric
account ID directly with the provider. A matching handle or email is insufficient.
Choose a new local username and a short expiry. Add an entry to `jewel.toml` and
restart Jewel. Replace every sample value below; the example has expired.

```toml
[[oauth.invitations]]
provider = "github"
external_id = "12345678"
username = "new-reader"
expires_at = 1700000000
```

At most 128 entries are accepted. Use `github` or `gitee`, a canonical positive
decimal ID string and an expiry in UTC Unix seconds. Names are 3–39 ASCII
characters, start with a lowercase letter and contain only lowercase letters,
digits, `_` or `-`. `admin` and `root` are reserved. Each name and each
provider/ID pair must be unique. Entries do not reserve names in advance.

Enable the matching OAuth application. The invitee chooses the separate
registration button on the login page, authorizes access, then sets a local
password (at least 12 characters). A successful registration creates an ordinary
human account with no administrator role. Check `oauth.register` in the audit log.
If interrupted before setting the password, use a fresh registration flow with
the same identity and invitation (`oauth.resume`). Keep the original expiry
until it lapses. After expiry, verify the identity again, set a new expiry for
that exact identity and local name, and restart. Once complete, use
ordinary login. Unlinking does not make the invitation reusable.

Remove completed or withdrawn entries and restart. The button follows unexpired
configuration, including already used entries. Removing an invitation does not
revoke an issued session, delete an account or undo a binding. The database
backup retains accounts and consumption records. Invitations are omitted from
`jewel.restored.toml`; review active local configuration before restoring or
starting a copy, especially when the backup predates a registration.

## One-time repository imports

Set `JEWEL_MASTER_KEY`, install Git and use HTTPS. In **仓库 → 迁入仓库**
select GitHub or Gitee and supply a scoped PAT with read access to the desired
repositories, organization membership, issues and pull requests. Authorize
the token for SAML SSO where required. Sign-in scopes are independent of this
operation. Use the personal namespace or an existing organization you manage.
Inspect the private destination names and size estimate before confirming.
Read-only sources require separate confirmation; `JEWEL_IMPORT_READONLY=0`
disables copying them. Progress and reports reopen from `#/imports`.

An import rechecks the provider account ID, repository ID, default branch,
size and permission before copying and again after Git verification. A change
from write to read requires a fresh preview and explicit confirmation, even
if the client sent `allow_readonly` while it still had write access. Older
queued plans without recorded consent must be resubmitted for read-only
sources. Membership is checked again at enqueue, before transfer and inside
the publication transaction. Revoking an organization role blocks unpublished
items. Remote checks cannot be atomic with the local SQLite transaction.

The single server processes one job at a time, up to 20 repositories per job.
To process two repositories at once, set `parallelism = 2` in `[import]`
or set `JEWEL_IMPORT_PARALLELISM=2`, then restart Jewel. The default is 1;
values outside 1–4 fail startup. Start with 1 on small disks or when the
provider limits requests. Each active repository can use its own Git process
and history cache. Before downgrading, remove the new key and environment
override. Snapshots omit this key at the default; restore snapshots with a
non-default value using a version that supports it.

Repositories can finish out of order. Open the report to see all states in
selection order; the job cursor describes only the most recent step. A
cancel stops unfinished work and keeps committed repositories. If actual
sizes exceed the batch estimate, the first transfer that cannot fit fails
with `import_size_limit`. Which repository finishes first is unspecified.

If GitHub or Gitee limits requests for issues, pull requests or comments,
open the import report to see each affected destination and the earliest
next attempt in local time. A waiting repository keeps its parallel slot.
Other active repositories can continue. Jewel saves the deadline in SQLite
and checks it before contacting that source after a restart. Cached history
pages are reused. A restart rechecks the provider account and source before
continuing. Keep the server clock synchronized. Older binaries ignore the
deadline, so finish or cancel active imports before downgrading.

HTTP 429 or 403 with a valid `Retry-After` or zero remaining quota can
trigger a wait. Jewel reads `Retry-After` in seconds or HTTP date format,
and `X-RateLimit-Reset` in Unix seconds. With zero quota it honors the later
deadline. Without a usable time the delays are 2, 4 and 8 seconds. Stored
deadlines round up to the next second. A delay above one day or exhaustion
of the four request attempts in a page read fails the item. A restart starts
a new read, still subject to the original job timeout. A job can time out
before the indicated retry. Cancelling discards pending retries. Discovery,
preview, account checks and Git transfers do not create history retry records.

`JEWEL_IMPORT_MAX_MIB` (1024) limits the declared and staged Git size;
`JEWEL_IMPORT_BATCH_MIB` (4096) limits both the batch estimate and the sum
of the latest sampled Git file lengths and completed imports. Each transfer
is measured again after Git finishes. Published items are charged at their recorded
import size even after a restart. Skipped items do not count. `JEWEL_IMPORT_TIMEOUT`
(3600 seconds) includes queue time. History pages are capped at 4 MiB each and 32 MiB per repository.

Set `data.reserve_mib` (`JEWEL_DATA_RESERVE_MIB`, default 1024, range
1–4294967295) to leave room on the data volume for SQLite and logs. The
admin page shows the available space and reserve. An import requires room
for the estimated batch above this floor. Unknown or insufficient space
returns HTTP 507 before the credential is queued. Jewel checks again for
each repository, before caching history, during remote Git operations
(250 ms sampling), at Git completion and before publication. A failed item
does not roll back earlier imports. These are admission checks, not a hard
filesystem quota: allow headroom for bursts, concurrent writes and SQLite
growth. Monitor any separate mounts independently.

To cap cumulative imports across users and jobs, set `total_mib` in `[import]`
or `JEWEL_IMPORT_TOTAL_MIB` (0 disables the limit, otherwise 1–1048576 MiB).
Restart Jewel and refresh the data volume card in `#/admin`. It shows the
limit, the sum of successful Git sizes at publication and the estimated size
of queued and running items. Existing successful imports count even if made
while the limit was off. Later pushes, discussions and workspace files are
outside this counter. Keep monitoring free space separately.

Preview does not reserve capacity. Enqueue reserves each selected estimate
except skips. Each publication replaces its own reservation with the actual
Git size, preserving other reservations. Cancellation and failure release
unfinished reservations. A retry needs room again. If the limit is exceeded,
wait for pending work to finish or ask the administrator to review the limit.
If usage is unknown, check the historical import reports and restore from a
verified backup where needed. Never edit receipts to recover capacity.
Restores retain the receipts. Review the inactive `jewel.restored.toml` and
reapply the intended limit before serving traffic. A zero limit is omitted
from snapshots. Older binaries require removing `total_mib` and its overrides;
they cannot enforce the cap, so suspend imports during a downgrade.

On restart, completed repositories and cached pages are reused; an incomplete
Git transfer restarts. Cancellation keeps published repositories.

To retry one failure, open the failed batch under `#/imports`, select the
failed repository, and supply a PAT for the same provider account. Check the
current default branch, size, history choice and private destination. Confirm
copy permission again for a read-only source. Preview and submit just this
item. The API also accepts a fresh one-use authorization from the same account.
The server retains the provider account ID for comparison after discarding
the job credential. It checks the original repository ID, URL, owner, target
name and history choice. Retry previews can reflect a new branch or size.

If the reply is lost, reload the original report. The failed row links to
the new job once accepted, even across a restart. Each failed item can start
one job; if that job fails, retry from its own report. `import.retry` records
the actor, original job and item, and new job. The earlier report keeps its
original counts. Older jobs without an account record, cancelled batches and
changed destinations require a new import. If publication recovery is pending,
resolve it before retrying. Never delete an existing repository to make room.

Keep `imports/` and `repos/` on the same filesystem with hard-link support.
Before fetching, Jewel records the staging intent in `import_installs`.
Before renaming it links a private, random `jewel-import-id` marker into
the bare repository. The repository stays hidden from browsing and Git
transport until publication is confirmed. On startup, or after a cancelled or
failed transfer, Jewel checks the SQLite outcome under a writer lock. A
committed repository is kept. An uncommitted rename can be reversed only
when there is no conflicting repository and the private link still identifies
the same file. Cleanup can resume even after the job left the queue.

If the log reports `import install needs inspection`, preserve the database,
`imports/<job>/<item>/` and the destination together. With Jewel stopped,
check `import_items`, `import_installs` and the exact repository ID and name
before resolving any discrepancy. A copied marker, an older ID-only marker
or a backup restored without its private link cannot prove ownership of
an unpublished repository. Do not delete the destination based on its name.
The offline backup and restore commands reject bare repositories with this
marker: the snapshot cannot preserve hard links into private staging. Resolve
the interruption on the original volume before taking a fresh snapshot.

The report counts commits reachable from the imported default branch by raw
author email. A unique verified alias or supported GitHub noreply alias maps
them to the current account. This is not GitHub's contribution calendar.
PR and Issue authors use stable provider IDs. LFS objects, Wiki, Release and
the other resources listed in the report are excluded. Offline test:
`cargo build --workspace --locked` then `python scripts/test-import.py`
(Python 3.10+, Git with SSH signing, OpenSSL and ssh-keygen). The Compose
demo runs this in a disposable networkless container with its own data.

## Deployment-node containers

Install the matching `jewel-node` on the deployment target and probe it from
the server pool. Access to a standard Docker socket (including membership in
the `docker` group) is equivalent to root on that host. Prefer rootless Docker.
Set `JEWEL_DOCKER_SOCKET` in the node's environment to an absolute socket path,
or use `$XDG_RUNTIME_DIR/docker.sock` or `/var/run/docker.sock`. Probe results
include `docker`, `docker_rootless` and `docker_rpc`. Never share this socket
with Jewel, build workers or Agents. The operator and anyone able to label
resources on that engine must be trusted.

### Review earlier container measurements

On a ready deployment host, open the container and view its live metrics.
Each successful read, including a refresh while following live metrics, adds
one sample. Opening History or using Refresh reads saved measurements from
SQLite. Choose CPU, Memory, Network or Disk. The arrows select earlier and
later samples, with an exact UTC time and a peak for the selected chart.
Network and disk rates use the change in each cumulative byte counter divided
by the time between neighboring measurements. The first reading, readings
in the same second and counters that went backwards show a dash. The raw
measurements below the chart retain all readings, including ties.

For a running container, choose **Start sampling** to contact the deployment
host up to 12 times. Jewel waits 10 seconds after each completed reading and
history refresh. Each request uses the current operator session. Stop the
batch manually or leave the view. Hiding the tab, losing connectivity, an
access change or a failed read also stops the batch. A read that already
reached the host may still be recorded. No background task continues on the
server. To start over, open the history again or refresh it.

Check the UTC timestamps and the full container ID. The latest 24 samples
per container share a 512-sample limit on the host. Recreating a container
under the same name gives it a new ID. Restarting the same container keeps
its history, but network and I/O counters may reset. A gap can mean nobody
read the metrics during that period or that older samples were evicted.

### Check deployment ports

Upgrade each deployment node and confirm `port_audit: 1` before starting a
new plan. In the server pool, select **Containers and images → Port audit**
as a host operator or superadmin. This view reads the Linux node's own network
namespace. It works without Docker; when present, the local Engine adds
published TCP and UDP bindings. Missing PIDs are normal when the SSH account
cannot read another process's file descriptors. Sandbox IDs are hidden.

Jewel samples before the first step and again after local health, before any
proxy check. A new non-loopback listener, a replacement socket at the same
address or a non-loopback TCP binding on a declared proxy port is a finding.
Other existing services such as SSH are excluded from the comparison. A
`deploy.expose` entry permits proxying only. Bind the application to loopback,
for example `127.0.0.1:8080:80` in Compose. The Compose preflight still rejects
unsafe mappings regardless of the runtime policy.

By default findings and incomplete checks are warnings. To block, set
`deploy.block_exposed_ports = true` in the controller configuration or
`JEWEL_DEPLOY_BLOCK_EXPOSED_PORTS=1` and restart. Supply rollback steps even
for manual plans. An incomplete baseline stops the plan before any command;
a finding or incomplete second sample triggers rollback. Verify recovery if
rollback fails. A deployment can be briefly reachable before rollback.

Each sample has three seconds, at most 1024 entries and 4 MiB per `/proc/net`
table. Check permissions and the Engine socket on incomplete results. Compose,
an explicit socket path or a previously detected Engine requires a working
Engine for the check. The inventory does not test external reachability, other
namespaces or listeners that start later. Unrelated concurrent service changes
may appear in the comparison; use a dedicated target for strict enforcement.

### Inspect storage and retain images

On the deployment host overview, **Docker storage usage** is an on-demand
snapshot from the local Engine (`docker_df: 1`). Compare its layer, writable
layer, volume and exclusive cache figures with `docker system df` on the same
socket. The Engine reports its own builder, not every external Buildx builder.
An em dash means unavailable. The overview can still show Engine information
if the storage read times out or the node needs an upgrade. Idle cache and
unreferenced images are diagnostic counts, not a cleanup plan. The mobile
image view supports a dry run; review and confirm on desktop. Shared layers
mean the bytes freed may be less than the sum of the listed image sizes.

Upgrade the deployment node to `image_retention: 1` before listing or pruning
images. The node counts distinct full Git revisions per repository and
environment. Rebuilds do not displace older revisions. The controller also
protects at least two distinct successful revisions per repository on that
target, the latest managed success, pending deployments, domain bindings
(even disabled ones), and their rollback targets. Review the fresh preview
before confirming. A retained version can correspond to several image IDs.

The E2E overlay uses a privileged, networkless, disposable Docker-in-Docker
service. Its named socket volume is shared only with the simulated deployment
node. Run the demo on a Linux Docker host supporting nested cgroups. Production
Compose does not need this service.

Step 14 requires OpenSSL and the pinned Registry 3 image selected before the build.
The Registry listens only on loopback inside that Engine's network namespace.
The inner daemon reads `/etc/docker/daemon.json` inside the disposable
container. Its `dind` launcher mounts a fresh `/tmp` before starting Docker.
If startup fails, the demo reports only a categorized exit code and reason
from the matching project container. `config_missing` indicates that the
daemon could not find its config file. Leave the host daemon unchanged.
The demo disables insecure loopback exceptions on the inner daemon, proves an
unknown CA fails, then trusts a one-run CA for `registry.jewel.test` only.
It uploads a random scratch image, checks anonymous and bad-password denial,
temporarily authorizes the enrolled deployment host and pauses scheduled probes
across a controller restart. The administrator rotates the credential and
checks the manifest reference, local image ID, node receipts and audit events.
The demo removes the test image by its sole digest reference, revokes the
credential, restores the controller configuration and removes the CA and helpers.
No Docker login or host daemon configuration is required. The guest receipt
filter requires the private registry result before accepting step 16.

### Investigate a failed managed deployment

1. Check the live service and target journal. A recorded rollback means the
   previous version passed the rollback check at that time. If rollback failed
   or the target is uncertain, verify the host and restore service first.
2. Sign in as a human superadmin. In deployment history, select failed or
   rolled back. Enter the start of a deployment ID, visible Run ID, failed
   revision or rollback revision and submit the search. Matching records can
   span multiple pages. Clear the filters to include pending releases again.
   Open the deployment and expand the investigation. Compare the target,
   failed revision and rollback revision with the incident. Check the repository
   and task ID before confirming.
3. Open the linked Run. If none exists, confirm creation once. The new Run
   stays in `Created`; no agent starts and the target stays untouched. If the
   response is lost, reopen the panel to recover the first Run for this task.
   Keep the deployment ID and investigation Run ID with the incident report.
4. Review the task and current repository state before any separate dispatch.
   This task requires human approval. The original deployment and original
   Run retain their outcomes.

### Deployment deadline and health stability

Upgrade deployment nodes before sending generated plans. The controller requires `deployment_policy: 1` in `node.info`, even for the default 1800-second budget. Reconciliation of already dispatched plans does not require an upgrade.

New manual executions also require `manual_fence: 1`. Save the plan ID when
submitting a custom plan. If delivery is uncertain, check the node and follow
[manual deployment recovery](API.md#manual-deployment-recovery) before releasing
the target. Closing an inspection never runs the plan or its rollback.

Set `deploy.timeout_seconds` in `.jewel/jewel.yml`. The budget starts on the node after transfer and covers Compose preflight, all forward commands and verification together. Lease renewal does not extend it. A timeout during preflight fails without running hooks. After preflight, a timeout triggers the configured rollback. Each rollback command retains an independent 1800-second limit; rollback verification has its own attempts and timeouts.

For example, the [demo configuration](../scripts/demo-service/.jewel/jewel.yml) requires two consecutive HTTP 200 responses in at most six probes, 200 ms apart, both after deployment and after rollback. Allow enough time for startup and the observation window. See [policy ranges](API.md#managed-releases).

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

### Switch a single Compose service by digest

Use this for a **stateless** service that can tolerate a restart. Plan for a
brief outage during recreation. Keep the project directory and its parents
under administrator control, separate from checkouts and job workspaces.
Do not run other Compose actions or image cleanup on that project during a
release. The node lock serializes Jewel digest operations for the project.

1. Upgrade and probe the Linux deployment node. It needs Docker Engine, the
   Compose plugin and `compose_digest`, `compose_preflight`, `deployment_policy`
   and `port_audit` at version 1. Pre-pull both versions on this target and
   verify their full `RepoDigests` and **different** image configuration IDs.
   Keep both cached throughout verification and rollback. Use two different
   manifest digests of the same fully qualified repository. Replace the example
   digests below everywhere, including the template.
2. Install `/srv/site/compose.yaml` on the deployment host. Start the old
   service under project `site` with exactly this working directory and file,
   for example `docker compose --project-directory /srv/site --project-name site
   -f /srv/site/compose.yaml up -d --no-build --pull never web`. The project
   must contain just this one running container, including stopped containers
   in the inventory check.

```yaml
services:
  web:
    image: registry.example.org/team/site@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
    pull_policy: never
    ports: ["127.0.0.1:8080:80"]
```

3. Review and merge this policy into `.jewel/jewel.yml` on the default branch
   before binding a Run. Adapt the health endpoint to the actual application.

```yaml
deploy:
  strategy: compose_digest
  require_approval: true
  project_dir: /srv/site
  project_name: site
  compose_file: compose.yaml
  service: web
  image: registry.example.org/team/site@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
  rollback_image: registry.example.org/team/site@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
  health: {kind: http, host: 127.0.0.1, port: 8080, path: /readyz, attempts: 10, interval_ms: 1000}
  rollback_health: {kind: http, host: 127.0.0.1, port: 8080, path: /readyz, attempts: 10, interval_ms: 1000}
```

4. As a human superadmin, preview the target in the Run, compare the service
   and both references with the cached versions, and bind. After merge, check
   the target and exact merge revision before approving. Jewel still transfers
   the revision. The switch uses local images only and leaves the template
   unchanged. No credential or pull permission is needed for this step.

The template is a regular file up to 128 KiB. Its only top-level key is
`services`. Alongside the old `image`, the service may specify `pull_policy:
never`, loopback `ports`, `network_mode` (`none` or `bridge`), `command` (string
array), `environment` (string map), `read_only`, `user` and `restart`. Omit
interpolation, includes, build inputs, mounts, profiles and external env files.
Omit `unit`, `commands` and `rollback_commands` from the policy. Review command
health probes as privileged host code; prefer HTTP or TCP.

Missing images, different old identity or an invalid template fail preflight
before recreation. A failed health check after switching triggers recreation
with `rollback_image`, followed by rollback health and container identity checks.
Read the deployment journal after a disconnect. For `rollback_failed` or an
interrupted action, inspect the Engine and service health before intervening.
After success, update the administrator template to the observed new reference
before using Compose manually or preparing the next release. Otherwise a plain
`compose up` could restore the previous version.

## Grant access to a server

In **Admin → Users and organizations**, create a member and deliver the displayed initial password privately.
After the member changes it, they can use their personal namespace. On a server
card open **Permissions**, select the account, choose independent rights and save.
Managers can install the node and delegate rights to non-managers. Operators can
probe and manage Docker on deployment machines. Worker use permits presubmit jobs
and Agent dispatch; a superadmin must first bind the model in repository settings.
Deployment access permits selection in a personal Run before merge. The default branch
must already define the health and rollback plan in `.jewel/jewel.yml`.

Revoking worker use prevents new claims on that host and cancels running delegated
jobs. Active Agents move to `NeedsHuman`. Revoking deployment removes unmerged
bindings, closes held and queued delegated releases, and fails transfers before
plan execution. Restoring the grant does not revive those releases. An executing
release continues through journal reconciliation. Revocation does not undo
effects of already executed commands.

## Registry pull credentials

Open `#/servers/registries` from Servers over HTTPS as a human superadmin.
Use a dedicated pull-only token for one fully qualified repository such as
`ghcr.io/acme/site`. Check the exact path before confirming. Saving records a
credential locally; it does not log in, test permissions, pull an image or
change a deployment. Re-enter both username and token to rotate a credential.
Removing it deletes the current local entry. Revoke the token separately at
the registry, including after rotation or a suspected leak.

Only the path, update time and version are shown for each entry. After a lost
response, check the latest operation and the affected entry before making
another change. If another change intervened, reconcile with the other admin
and inspect `registry.created`, `registry.rotated` or `registry.removed` in the
audit log. Avoid recording request bodies at the proxy.

Back up `JEWEL_MASTER_KEY` separately. The encrypted credentials are included in
offline snapshots. Run `doctor` with the matching key after recovery. Restoring
an older snapshot can bring back a removed or superseded entry: reconcile the
catalog with the provider before using it. For rollback use a pre-upgrade
snapshot and review credentials again when re-enabling this feature.

## Pre-pull an image by digest

This optional operation sends a pull-only credential to one trusted Linux
deployment host. It does not run the image or route traffic to it. Start with
a dedicated account on a server with the `deploy` role, a managed SSH key,
a confirmed host fingerprint, a current Jewel node and a local Docker Engine
supporting API v1.44. Restrict the daemon's outbound
DNS and HTTPS access, including token endpoints and blob storage. Check its CA
trust, mirrors, proxies, logging and disk headroom before granting access. Do
not enable insecure registries or share this host with untrusted jobs.

In the controller's **local** `jewel.toml`, authorize the exact pair. Replace
the example values with the enrolled server UUID, the console-verified OpenSSH
SHA-256 fingerprint and the saved repository path. Restart the controller.

```toml
[[deploy.registry_targets]]
server_id = "<server UUID>"
fingerprint = "SHA256:<unpadded base64 host key fingerprint>"
repository = "registry.example.org/team/site"
```

The list defaults to empty. Up to 32 distinct pairs are allowed. No wildcards,
ports, Docker Hub aliases (`docker.io`, `index.docker.io`, `registry-1.docker.io`)
or environment overrides. Authorization is omitted from generated configuration
snapshots. When restoring on the same machine, also check the existing local
configuration: it remains effective until edited and the controller restarted.

At `#/servers/registries`, choose the target for the saved path. Supply the
manifest digest from a trusted publication record and confirm the destination.
Keep the operation ID. A verified result requires both a successful pull and
an independent inspection of the requested repository digest. The reported
image ID identifies the local configuration, not the manifest. The image can
later be removed by normal retention or administrative actions. Pull and
inspection together must finish within 110 seconds. The node stores receipts
under `registry-pulls/` in its state directory (by default `~/.jewel`).

If interrupted, read the operation again. `jewel_registry_pulls_pending` counts
all unresolved operations. Search the audit log by operation ID for
`registry.pull_admitted`, `registry.pull_verified` or `registry.pull_failed`.
Checking a pending operation still works after credential removal. Use the
explicit check after the host and its original journal are available. Do not
delete node state to unblock it. Verification failure does not guarantee that
the daemon stopped fetching or that its cache is empty. Reconcile pending work
before removing the authorized pair, replacing the node or rolling back. Use a
paired pre-upgrade snapshot and configuration for rollback. Neither controller
restore nor credential removal undoes an issued request or clears the host cache.

## Enroll an SSH server

As a super administrator, open Servers over HTTPS or through a local SSH tunnel.
Use a dedicated account with a writable home directory and Ed25519 public-key
authentication enabled. Enter its address, port and username. Compare the
displayed SHA-256 fingerprint with the one from the host console or operator.
Choose a password or select a key from your personal vault. **New private key**
imports a private key (with its passphrase if encrypted) or generates an
Ed25519 pair. Copy the public key to the target account's `~/.ssh/authorized_keys`
before using a newly generated pair. The same vault is in personal settings;
the separate Git SSH listener is only for cloning and pushing repositories.
If the vault fails to load, retry in place. A lost save or removal receipt
triggers a list refresh, never an automatic second write. Check the name and
full fingerprint before retrying. Switching to password login or closing the
form cancels the browser request but cannot undo a committed change. If the
selected key was removed, select a key again from the refreshed list.
Sign in once. The browser then requests a
capability check. Only ready nodes run work.

An enrollment requires a signed-in human superadmin through commit. If the
session expires, the administrator loses this role or the chosen vault key is
removed, registration is refused. Re-importing a key creates a new ID. Once
remote editing starts, disconnecting the browser leaves the controller to
finish registration or remove just the new public key over the original SSH
connection. Avoid restarting the controller during this step.

For a lost response or 502 `server_registration_unknown`, refresh the pool
and check `server.enrolled` in the audit log before retrying. When database
commit cannot be ruled out, the controller leaves the key in place. If there
is no registration, check the controller warning for the server ID and
inspect the matching account's `authorized_keys` with the host administrator.
Confirm the key is unused before removing it. A 404 `ssh_key_missing` requires
selecting a current vault key.

If the sign-in page appears after adding a server, sign in again and check
the server pool before submitting another registration. A registration can
already be saved when the session expires. The browser stops the automatic
capability check if it detects a session change during the first refresh.
Match the host and fingerprint, then check capabilities on the existing entry.

**Edit server** lets a host manager or superadmin rename a server or adjust
region, scheduling labels and concurrency. Changes apply to subsequent
scheduling decisions. A lower limit must cover running jobs and reserved
agent and evaluation slots. Save compares all four original values and records
`server.edited` in the same transaction. To change the SSH endpoint, account
or role, remove and re-enroll the host under the trust rules below.

In **Server permissions**, select a member and review each right separately.
Changes to a member's permissions by another manager can make your form stale.
After a conflict or unconfirmed save, the panel reloads the roster and clears
the selection. Select the member again to verify their rights before saving or
revoking. A failed roster read can be retried without resending the change.

An initial SSH exit status 127 leaves the server pending. Choose **Install node**;
checking for updates before installation returns 409 `node_not_installed`.
The initial SSH and platform check has a 15-second deadline. Installation
uses keepalives and a separate 21-minute deadline. The receiver allows up to
20 minutes overall and three minutes per 256 KiB block. The controller keeps at
most two unconfirmed blocks in flight and stops after four minutes without a
new acknowledgement or a final result. Only the installer prefers delayed SSH
compression (`zlib@openssh.com`), with uncompressed fallback. The web client
requests [a streamed receipt](API.md#long-running-node-installation-and-updates)
to keep idle reverse proxies connected. An admitted upload keeps its slot and
finishes independently of the HTTP connection, within the same server process.
Avoid restarting the server while an upload is in progress. Managers can refresh
the server pool to see bytes confirmed on the host, even after reconnecting.
The last block counts only after the program is verified and installed. At 100%
the capability check can still fail; check the final status before scheduling.
A 502 `node_upload_incomplete` means the
candidate failed transfer or verification. After `node_transfer_interrupted`
the outcome is uncertain: check capabilities and the installed digest first.
The browser allows 45 seconds for the read-only digest comparison. If the
architecture or either digest is invalid, it hides the update action. Repeat
the comparison rather than entering a digest by hand. If the final receipt
reports lost access after admission, use a manager session to verify the
installed version before retrying.

Enrollment and key rotation require `flock`, `awk`, GNU `find`, `sed` and
coreutils on the SSH host. Jewel locks the `.ssh` directory, checks ownership
and permissions and atomically replaces `authorized_keys` with a mode 0600
file. Both must belong to the SSH user and neither may be a symlink or writable
by group or others. The file must have one link and fit within 4 MiB including
the new line. Avoid concurrent edits: other writers may ignore the lock.

**Details → View dedicated SSH key** shows the current credential fingerprint,
distinct from the pinned SSH host identity. A signed-in superadmin or server
manager can confirm **Rotate dedicated key**. Trusted workers require a
superadmin. Legacy file credentials, personal vault entries and Git SSH keys
are outside this operation. Existing SSH sessions can remain open.

If interrupted, open the same view, compare the fingerprints and select
**Resume rotation**. The encrypted candidate survives restart. During `staging`
the old credential is active; Jewel checks a separate login before switching.
During `retiring` the replacement is active. Jewel refreshes deployment proxy
routes, removes only the exact old line and requires explicit rejection of the
old credential followed by successful login with the new one. A disconnect or
partial authentication leaves the operation pending. If `rotation_inspect`
appears, check ownership, duplicate or modified lines and alternate key sources
such as `AuthorizedKeysFile` and `AuthorizedKeysCommand` on the host console.
Keep independent console access. A database restore cannot revert remote key
changes; reconcile credentials before resuming after a restore.

`POST /api/v1/servers/{id}/key-rotation` with `{"action":"check"}` returns
`phase`, `previous` and `next` (null before staging). To confirm, send
`action: "apply"`, `confirm: true` and both values from the check. A stale
confirmation returns 409. Monitor `jewel_servers_key_rotations_pending` and
inspect `server.rotate_key` transitions and `server.key_edit` authorizations
in the audit log. No automatic retry runs after an interruption.

The browser waits up to 15 seconds for a key preview or local disable, 150 seconds for rotation
and 60 seconds for removal. A preview with invalid fingerprints, an inconsistent
phase or an invalid archive count cannot be confirmed. If the write times out
or the returned fingerprints do not match, refresh the server pool and request
a new preview. A missing response does not establish that the old key still works.

If sign-out, session expiry or an access change interrupts rotation or removal,
sign in again with sufficient rights and repeat the preview. The last committed
phase is retained. A 403 alone cannot tell you whether an earlier remote edit
succeeded. For node updates, check both digests; for Docker operations, refresh
the resource inventory before considering another action.

**Details → Check before disabling or removing** is available to a signed-in human
superadmin for a pinned server with a dedicated key. Finish any key rotation,
revoke member grants, drain work and artifact uploads/copies, and resolve
deployment bindings first. If `revoke_pull` appears, check the outstanding image
pull in Administration while the target can still answer SSH status requests.
A cancelled run with no deployment retains its
historical binding. Delete all domain bindings, including disabled ones, and
let active proxy streams close. Check the host and key fingerprints and the
number of archive receipts, then type the exact server name to confirm.

`POST /api/v1/servers/{id}/revoke` with `{"action":"check"}` returns
`host_key`, `key`, `pending` and `archives`. Choose one of two actions:

- **Disable locally** if the host is unreachable. This starts removal without
  an SSH connection. Send `action: "disable"`, `confirm: true`, the exact
  server `name` and the complete non-pending check as `expected`. The receipt
  `phase: "disabled_local"` means Jewel has stopped scheduling and probing
  this registration. The name stays reserved and Jewel keeps the encrypted
  private key. **The remote public key may still grant access.** If there is
  a security incident, follow your host isolation procedure independently.
  This action has no local undo. Restore connectivity to finish removal.
- **Remove or resume removal** to contact the host now. Send the complete
  current check as `expected` with `action: "apply"` and `confirm: true`.
  Starting removal directly requires a successful login. Jewel pauses the
  registration before editing the exact dedicated public key line.

Both paths use the same blockers above. If the reply is lost, refresh the
server pool and check the original registration ID before doing anything
else. A `revoking` registration requires a fresh check with `pending: true`.
Only explicit rejection of the key by a
new SSH connection to the pinned host permits deletion of its encrypted key.
If interrupted, restore connectivity, check alternate key sources and file
permissions as for rotation, then **Resume server removal** with a fresh
preview. Check `jewel_servers_revocations_pending` and `server.revoke` audit
events. Do not restore an old database to resume scheduling on the host.

After removal completes you can **Add server** with the same name and host,
including for servers removed before this upgrade. While `revoking`, the name
is still in use. Verify the SSH host fingerprint again. Jewel issues a new
registration ID and dedicated key; check capabilities and grant access again.
The original ID retains its name, host fingerprint, deployment history and
archive receipts. Remote programs, services, files and archives remain on the
host; plan their cleanup separately. A formerly
trusted host cannot become an ordinary worker or deployment host, or vice
versa, by removing and re-adding its hostname or SSH host key.

After the first successful check, Jewel automatically checks pinned servers
with a dedicated key every five minutes. Legacy file-key registrations remain
manual. Set `[probes] interval_seconds` in TOML or
`JEWEL__PROBES__INTERVAL_SECONDS` in the service environment to 30–86400 seconds
or 0 to disable. The scheduler checks for due hosts every five seconds, with
up to four automatic checks at once. Checks and installation share eight slots
and exclude one another on the same host. Each check has a 45-second SSH
deadline for login and a valid `node.info`. Within that deadline an automatic
check retries once after 500 ms if the SSH handshake times out or the connection
drops before a host key is observed. Both connections use the same pinned
identity. The check records one final sample. Manual checks, key decisions,
authentication and node commands are never retried.

If both TCP connections succeed but both SSH handshakes drop or time out
before a host key is observed, the check records `probe_handshake_interrupted_twice`
and the host is immediately offline. If the preceding sample was ready, the
next automatic check is due after 30 seconds instead of the normal interval.
This applies once per outage, survives restarts and respects disabled checks.
A new manual sample supersedes this schedule. Busy slots can delay a due check.

Workspace cleanup (8 seconds), link
and cache sampling (5 seconds each), channel close (1 second) and sandbox
diagnostics (5 seconds) share the time left until second 43. Optional work
cannot turn a successful capability check into an offline result. An unconfirmed
cleanup is reported as failed, missing link data as null and unmeasured Docker
cache as unknown. A timed-out RPC channel is not reused for another request.
Connection failures mark it offline; a missing or invalid previously working node marks it degraded.
Successful checks restore readiness. The last successful snapshot is retained.
Managers and operators can expand **Details** for the latest 96 checks, including
manual failures. **Show failures only** filters the list while keeping the full
chart and counts for comparison. The visible pool refreshes every 30 seconds, or every five
seconds during a visible node upload. Audit entries
are retained separately.

For a failed login, use the last completed stage in **Check history**:
`probe_connection` covers address lookup and TCP connection (and older,
unclassified SSH failures). `probe_handshake` means the port responded but SSH
negotiation failed. `probe_login_incomplete` means no conclusive login result
was received; check the host's SSH logs before replacing keys. With
`probe_node_channel`, login succeeded but opening the session or sending the
node command failed. Check SSH session limits and command permissions. Timeouts,
changed host keys and explicit credential failures have separate diagnostics.
These codes do not include remote error messages or credentials.

The server card shows the last successful sample and its time, including
when a later check failed. **Node disk** measures the filesystem containing
the node state directory, before workspace cleanup. The bar represents
space available to the SSH account, relative to total capacity. It warns
below 10% or 2 GiB free and turns red below 1 GiB. These display thresholds
do not change scheduling. Older nodes may report only free space. If Docker
or the jobs directory is on another mount, monitor that mount separately.
Each new history entry also records the workspace cleanup report when
available, including pressure on the jobs filesystem and failed requests.

Open a disk or cleanup alert in **Notifications** to see that server's last
successful reading, recent checks and a manual check button. The page refreshes
every 30 seconds while visible. Reading an alert only marks it read for you.
Managers, operators and superadmins receive at most one current disk alert
and one cleanup alert per ready server. Only superadmins see trusted workers.
Repeated failures keep the same receipt. An offline or degraded server is
hidden from these alerts; check readiness separately. A new successful probe
updates both alerts, retiring any condition it no longer reports. Missing disk
measurements appear in `jewel_servers_disk_unknown`, not as low space.

When the node detects a local Docker Engine, manual and scheduled probes also
sample exclusive build cache via `GET /v1.44/system/df?type=build-cache`.
The node limits this read to three seconds and 2 MiB. It sends only the total
and idle bytes for records marked non-shared. The card and recent history
distinguish an empty cache from an unavailable reading. The sample covers
that Engine, not independent Buildx builders or other Docker contexts.
Idle means the builder reports `InUse=false`; it does not identify the owner
or guarantee reclaimable space. Check active builds and ownership before
cleanup. Jewel never prunes a shared Engine's build cache during a probe.

At 8 GiB or more idle, the same managers and operators get a separate
notification. Use-only and deploy-only grants do not expose the totals.
An unavailable measurement hides the alert but preserves read receipts.
Only a complete reading below the threshold ends the episode.

On Linux workers and trusted workers, a probe also asks updated nodes to
reclaim abandoned Job, agent and evaluation workspaces. Each new attempt
locks its directory in `~/.jewel/jobs/` and a corresponding record in
`~/.jewel/job-leases/` outside the sandbox. Normal channel close removes both.
After a crash, a sweep removes at most 16 directories whose records are at
least one hour old, unlocked and still match the original device and inode.
It leaves unmarked legacy directories alone. Each pass inspects at most 256
lease entries, including malformed records. On 64-bit Linux, concurrent
sweeps skip a busy lease directory. If another entry follows a full page or
deletion batch, the node saves a directory position in `user.jewel.lease_scan_v1`
on that directory. An exact final page clears the cursor. An unusable cursor
or a resume at end of directory restarts the scan in the same pass. This hint
never authorizes a deletion. Concurrent changes can delay a record until the
next traversal.
The same limits apply separately to Git scratch leases. Keep the node state
directory private to the SSH account and use a filesystem with reliable file
locks. If user extended attributes are unsupported, a scan needing a second
page creates a single 24-byte `.jewel-lease-scan-v1` file in the locked lease
directory. The file remains at offset zero at the end of a traversal. A
symlink, extra hard link, wrong owner, mode other than 0600, or invalid header
stops this fallback and reports a cleanup error. Inspect the entry with the
worker drained before moving it aside. This fallback is only for scan
positions; it does not replace the ownership checks for release archives.

Below 2 GiB free on the jobs filesystem, the minimum record age drops to
one minute and opening a new attempt also triggers a sweep. If less than
1 GiB remains after cleanup or free space cannot be measured, the node
refuses to open the workspace.
Check `last_probe.node.workspace_cleanup` and `server.probed` audit events
for cleanup errors or disk pressure. A failed cleanup RPC leaves the node
reachable but skips that connection's link measurement.

On Linux, verify `last_probe.node.workspace_budget == 1` after updating the
worker. During checkout, workflow steps, agent runs and evaluations the node
samples free space every 250 ms and starts a tree scan one second after the
previous scan finishes. It checks the 1 GiB reserve at launch and checks the
tree again on completion, including fast commands. The whole attempt shares
2 GiB by default (or the [configured slot budget](#workspace-budget-per-workflow)),
100,000 entries and 64 directory levels. Each entry counts the greater
of its apparent and allocated bytes; symlinks are not followed. Handoff edits
must fit with the original and temporary file both present.

A failed check stops the process group. A Job records `workspace limit` and
does not retry automatically. Check the worker's free space and the checkout,
dependency and output sizes before retrying manually. Older workers lack this
guard. For a hard limit use filesystem quotas or a dedicated bounded volume:
bursts between samples, open unlinked files and simultaneous attempts can
still exhaust the filesystem.

If the program is missing, choose **Install jewel-node and check capabilities**
on the server card. The authenticated SSH session checks `uname -s` and
`uname -m` and selects `jewel-node-x86_64` or `jewel-node-aarch64` next to the
running forge. For its own architecture only, the forge can use the default
`jewel-node` (included in the Docker image) when the named file is absent.
For a [mixed pool](#mixed-architecture-worker-pools), verify the second architecture's archive from the same
commit and install its `jewel-node` under the matching suffixed name in
`/usr/local/bin/` or mount it there read-only. Keep these files and their
directory writable only by the administrator. The installer rejects symlinks,
wrong ELF architectures and files larger than 64 MiB before transfer.

Installation runs as the SSH user and creates `~/.jewel/bin/jewel-node`.
The host needs compatible runtime libraries, a writable,
executable home, `flock`, `grep`, GNU `find` and GNU coreutils (`id`, `stat`, `head`,
`timeout`, `sha256sum`, `ln -T` and `mv -T`). Under the installation directory
lock, the remote command checks that the upload would leave at least 1 GiB
free before accepting the binary. It checks the byte count, SHA-256, a
successful `node.health` exit and the remaining space before publication.
Unknown space blocks installation. Initial installation uses mode 0700 and
never replaces existing files.

To update, open **Details → Check for node updates** as a manager or super
administrator. Compare both SHA-256 values: the bundled program may be older
if the forge was rolled back. **Install bundled version and check capabilities**
requires confirmation. Jewel checks the current digest again under the lock, keeps
the original inode as `~/.jewel/bin/jewel-node.backup-<old SHA-256>` and renames
the checked upload into place. Existing sessions keep their running binary.
Jewel runs `node.health` again at the final path. If it fails, the installer
checks both digests and the installed inode before restoring the old inode
and testing it. `node_update_rolled_back` means that check succeeded;
`node_update_inspection` requires checking the installed and backup files
before another update. Avoid simultaneous manual file changes.

If the connection drops or the follow-up capability probe fails, check the
digests and capabilities again. This separate probe does not undo a completed
replacement. A dropped browser connection can leave the transfer running.
Check progress and the final audit entry before taking any further action.
If the installed digest already matches, investigate the probe instead of
uploading again. Otherwise check connectivity and free space, verify the SSH
fingerprint and both digests, then confirm the update again.
After a mismatch or a failed update, the open server card keeps **Prepare
worker** disabled. A successful capability probe alone could still be from
the old version. Check for updates first. If the digests match, check
capabilities again. A successful update includes its own probe. Reopening
the page clears this local state; the controller always verifies the installed
digest before preparing a worker.

After an interrupted update, **Check for node updates** can show the number of
matching bytes and the size of the bundled program. Checking reads the installed
program and any eligible saved blocks in one SSH command. It does not start an
upload or remove the candidate. For example, 262161 retained bytes can yield
262144 verified bytes. A busy directory, missing candidate, unsafe file layout
or digest mismatch can leave the count unavailable. Do not infer a zero count
or use an earlier audit event as a substitute. Recheck the connection before
confirming an update; the actual number reused can change.

**First installations and updates can resume.** After an interrupted first
installation, check capabilities. If the program is missing, verify the host
fingerprint and confirm installation again. A file or symlink at the target
blocks the creation. For an existing installation use the update flow above.
No retry starts automatically.

An interrupted transfer can leave one private,
non-executable candidate under the SSH account, smaller than the executable
(64 MiB maximum). On a newly confirmed update, Jewel checks the installed
version under lock. It compares the SHA-256 of the complete 256 KiB blocks
at the start of that candidate with the same bytes of its current bundle.
A match allows Jewel to copy and verify the prefix locally on the worker
using Linux `/proc/self/fd`, then send just the remaining bytes. A mismatch
starts at zero. Allow space for the retained prefix, a full new copy and
the 1 GiB reserve. Progress includes the verified prefix. Every update still
requires the full executable digest and health checks. A partial file may
be unavailable after an interruption, especially with older controllers.

During a transfer, the server card shows the verified bytes reused from the
previous attempt as part of the confirmed total. After an attempt, an
authorized operator can inspect the `server.install_node` or `server.update_node`
result in a read-only audit snapshot. Match the server,
actor, time and both digests to the `started` event. `reused_bytes` counts
the verified prefix after the receiver confirms readiness. `confirmed_bytes`
includes that prefix and subsequent block acknowledgements. It reaches
`total_bytes` only on publication (`installed` or `updated`), before the capability probe.
For example, 262144 reused and 524288 confirmed means one more 256 KiB block
was acknowledged. These counts cannot tell you how much data survived a
disconnect. Missing counts (older records or failures before transfer) mean
unknown. The web audit search exposes metadata only. If the outcome is
unclear, recheck the installed digest before considering another update.

In step 3 of the disposable Compose demo, the worker deliberately stops
receiving after one full block plus 17 bytes during first installation and
again during an update. `SSH first install:` requires an absent executable,
a retained private partial file, 262144 bytes reused on reconfirmation,
successful publication and cleanup. The update test checks the failed
receipt and unchanged executable, checks both digests and the reported byte
counts, and compares the file metadata and contents across the check before
confirming another update. `SSH node resume:` records a 262161-byte partial file and a
262144-byte verified prefix before the next SSH body read. It also requires
successful installation, backup verification and staging cleanup. Never
interrupt a production update to test this path.

On the next confirmed install or update the directory lock also
protects cleanup of an interrupted upload. Before checking free space Jewel
matches `.jewel-node.stage-v1/candidate` to the external hard link
`.jewel-upload-v1` in `~/.jewel/bin`. Unknown entries, unexpected candidate
links or unsafe candidate permissions stop cleanup before removing evidence.
It removes only the known staging names;
an old executable must still be installed or have a verified backup. If the
links are incomplete, replaced or unsafe, inspect them manually before retrying
(`node_update_inspection`). Old random staging directories have no such evidence
and require manual review. Checking a digest alone never starts cleanup.
To recover manually, verify the backup against the previous digest, copy it
to a fresh file in the same directory with mode 0700, rename that file over
`jewel-node`, and check capabilities. Backups are retained until manually removed.

### Rolling worker updates

Use **Servers → Update workers** as a human superadmin. Leave enough spare
capacity for jobs and agents while one worker is unavailable. The controller
needs a bundled executable for each selected architecture.

1. Select up to eight ready Linux workers in the order you want to update
   them. Check the SSH account, host and pinned fingerprint. Include only
   idle workers with a dedicated managed SSH key and a unique host key.
   Finish key rotation and release retained workspaces first. Trusted workers
   need a matching trust registration. Deployment targets are excluded.
2. Choose **Compare versions**. Review the order, architecture and both
   SHA-256 digests for each host. This step does not upload or pause dispatch.
   Already current hosts will be skipped. Start with a single worker when
   introducing a new build.
3. Choose **Update in order** and confirm the names. Keep the tab visible
   and online. Jewel rechecks eligibility and pauses dispatch on just the
   admitted worker. A successful probe allows scheduling again. The browser
   checks the probe for lost capabilities and reads both digests again
   before starting the next update. This includes job isolation and
   deadlines, the environment pipe on trusted workers and agent isolation
   on ordinary workers.
4. **Stop remaining updates**, leaving the view, a hidden tab, session change
   or the first error stops further requests. An admitted upload may still
   finish. There is no automatic retry or rollback of earlier workers.

For an interruption or uncertain outcome, wait for any active upload to
finish. Check the affected worker's fingerprint, installed and bundled
digests, probe history and `server.rollout_node` audit results. Run a new
capability probe when safe. Until a manual or scheduled probe succeeds,
a worker paused by admission can remain `degraded`. A successful probe
can still show missing capabilities. Resolve those before continuing.
Make a new selection and comparison for the remaining workers.

### Update from a staged file

Use this option when SSH can run short commands but cannot deliver the whole
executable. You need an existing node, an independent authorized way to place
a file on the worker, and a human superadmin session in Jewel. If that channel
is unavailable, leave the host unchanged. Never export Jewel's managed SSH key.

1. Check the host, SSH fingerprint, account and role. Finish key rotation and
   drain work. The managed worker must have a successful connection probe and
   be ineligible for **both** job and agent dispatch. Trusted workers need their
   original trust registration. Open **Details → Check for node updates** and
   compare both full digests. Record the architecture and the bundled digest.
2. Obtain the exact node for that architecture from the accepted controller
   image. For example, for the matching linux/amd64 Compose service, in a new
   private directory on the controller host, copy the file without executing it:

   ```sh
   umask 077
   docker compose cp jewel:/usr/local/bin/jewel-node ./jewel-node.offline
   sha256sum ./jewel-node.offline
   ```

   Use the same Compose project and configuration as the running service.
   Stop if the digest differs. Have the host administrator deliver the file
   through the approved channel as `~/.jewel/bin/jewel-node.offline` under the
   SSH account. Keep both directories private. Use a new regular file owned by
   that account with mode 0600 and exactly one link. Do not overwrite an
   existing path. Verify its SHA-256 on the worker. Allow room for a second
   complete copy plus the usual 1 GiB reserve. Keep any interrupted upload intact.
3. Recheck the digests. If different, select **Update from staged file and check
   capabilities**. Verify the host, fingerprint and both hashes in the prompt.
   Jewel checks the source under the directory lock, copies it to private staging,
   then checks the candidate and publishes it with the same backup and rollback
   rules as a regular update. It may reclaim a verified old upload slot. The
   SSH session remains necessary. There is no automatic retry or upload.
4. If the receipt is lost, check `server.update_node_offline`, the installed
   digest and the follow-up probe. `updated` records publication. A sandbox can
   still require preparation. The source stays in place even on success. Once
   the result is known, have the administrator remove just the verified copies
   they created. Keep the backup for recovery. If anything changed unexpectedly,
   stop and inspect it before cleanup.

Step 3 of the disposable Compose demo exercises a blocked worker, records
received network bytes for the replacement and probe, checks the backup and
unchanged source, rejects replay and verifies cleanup and restored readiness.

### Prepare a worker

1. As a human superadmin, open the worker in the server pool. Check its name,
   fingerprint and role. Use a dedicated host and a managed SSH key. Drain
   attempts, finish key rotation, then probe. Install or update the bundled
   node first, checking both digests when replacing an existing executable.
2. On a connected worker that cannot accept jobs or agent attempts, choose
   **Install job environment and recheck**. Confirm the host and changes.
   Package installation is available on Ubuntu 22.04, Ubuntu 24.04 and Debian 12.
   Before confirming, expand **Details** and check the reported system release
   and [Bubblewrap requirement](#bubblewrap-compatibility). If the system line
   is absent, verify the release on the host. Use root SSH
   or an existing non-interactive `sudo -n` authorization for the fixed command.
   Do not grant blanket sudo to a worker. Manual and scheduled probes only read
   capabilities; neither installs software.
3. Jewel uses the configured APT sources to install missing `bubblewrap`,
   `util-linux` and `git` with required new dependencies. Existing packages
   cannot be upgraded, downgraded or removed by this operation. A working
   `flock` is required before APT starts. Check package locks and repository
   health after package errors. The command has a 240-second timeout; a
   timeout can leave partial changes. Check APT and dpkg state on the host,
   then read the latest probe and audit before another attempt.
4. Root stays the SSH login. The bundled node remains in `/root/.jewel/bin`;
   worker state lives in `/var/lib/jewel-worker/.jewel`. Jewel creates a locked
   system user and group `jewel-worker`. An existing account or home without a
   valid `/etc/jewel-worker-v1` marker blocks preparation. After interruption,
   inspect local ownership, UID/GID, account history and contents with the host
   administrator. Never fabricate the marker or delete an unknown account.
   Offboarding or rolling back the controller leaves the packages, account and
   files in place. Drain and reprobe after rollback before allowing new work.
5. Review the automatic capability check. When the details say `--size` is
   missing, see [Bubblewrap compatibility](#bubblewrap-compatibility).
   If isolation still fails with that option available, check user
   namespaces, host security logs and workspace permissions. Jewel leaves
   Python, AppArmor and kernel policy unchanged. The environment pipe is tested
   inside the actual sandbox and has no separate package.

Coding workers need Git,
Python 3.11+ (`python3`), and SSH loopback forwarding. The node includes
the Python agent and Harness profiles. It extracts them outside the checkout
for the SSH channel, runs with `-I -S -B`, and removes them on normal close.
No pip installation is needed. Check **Agent runtime** in server details:
a dash indicates an old probe or node, and a failed check means Python or
temporary storage needs attention. A ready SSH connection alone does not
establish that the worker can run the agent.

**Agents and Harness evaluations** require Linux, `bubblewrap`, `util-linux`,
unprivileged user namespaces and an unprivileged execution account. Drain active attempts,
update the forge, install its bundled node and probe again. Look for **Agent and
evaluation sandbox** in addition to the Python check. The probe runs the embedded
package with system Python in isolation, verifies Git, a workspace write and a
round trip over a private Unix socket to a temporary loopback listener. This
does not test provider access or SSH port forwarding. Without a qualifying
worker, dispatched agents wait and evaluations cannot start. Older controllers
using `workspace.open` require their matching older node on rollback.

Groups with an explicit planner Harness need **two free slots on one worker**
and integer `planner_harness: 1` in its last `node.info` result. The controller
checks this again when it opens the sandbox. Update and probe the worker before
dispatching such groups. Omitting the planner choice uses the effective coder
Harness and does not require this extra capability.

For **workflow jobs**, install `bubblewrap` and `util-linux` on a Linux worker
with unprivileged user namespaces, `/usr/bin/git` and an unprivileged execution account.
Update `jewel-node`, probe the worker and check **Offline job sandbox** and
**Job deadline enforcement** before
dispatching jobs. The basic Bubblewrap badge alone does not qualify. Workers
with old probes or unsupported kernels cannot claim jobs, including required
merge checks. Use a compatible dedicated worker; the demo's outer container
settings for nested namespaces are not a production host configuration.
Steps cannot install dependencies from the network. Only the attempt directory
persists across steps. No Docker socket, home directory or `/proc` is mounted.
On updated nodes `job_env_pipe: 1` means the probe successfully passed a
literal value over a private pipe to Bubblewrap. This keeps the environment
out of the launcher's command line. Job scripts must also avoid passing
credentials to child processes as command-line arguments.

Queue time counts against the [workflow deadline](API.md#job-dispatch).
On first upgrade, unfinished legacy jobs get a six-hour window and running
attempts get at most 30 minutes. A retryable terminal legacy job without a
deadline receives its window only on explicit retry. Keep server time in sync:
SQLite persists Unix seconds; the dispatcher and worker use monotonic clocks
for the remaining execution time. Expiry is enforced on writes even before
the scheduler's next sweep. Check the Run's job details for both limits.

To check the repository before comparing the agent's changes, put
`on: jewel.run` in a default-branch workflow. On a new Run, select **Check
the default branch at dispatch**. Review the commit, paths and expanded job
counts. If the branch moves, refresh the preview. The agent and checks queue
together and can start in either order. Expand **Default branch at dispatch**
jobs to compare their exact checkout with later PR checks. To run without
these checks, clear the checkbox before dispatching.

On an ordinary PR, open **Repository checks**, select a target workflow in
**Automatic checks on updates** and choose a Run for its logs. Select **Enable
automatic checks**. The scheduler checks the latest source and target heads,
even after a restart. A matching manual batch is reused. Check the PR again
after refreshing a stale diff; the displayed jobs refer only to that pair.
If the definition changes, inspect it before stopping and re-enabling the
watch. For missing branches, use the [watch endpoint](API.md#ordinary-pr-watches)
to inspect or stop it. Audit events `pr_watch.enabled`, `pr_watch.scan`,
`pr_watch.stopped` and `pr_watch.removed` record its lifecycle.

To check the merged result, commit a workflow with `on: jewel.merged` to
the default branch **before** the change to test. As a superadmin, enable
post-merge checks when dispatching the agent. Open the Run's workflow jobs
and expand an entry to verify the full merge ID and logs. The PR can use
`pull_request` checks independently. Deployment may start before these
jobs finish; require manual deployment approval to review results first.

#### Post-merge access

For an offline script that needs a stored value, create a `secret` named
`REPORT_KEY` and a `variable` named `ZONE` under **Workflow settings**. Use
the narrowest scope available. Install and probe an independent **Trusted
worker**. Check the sandbox, deadline and job environment pipe badges. Commit
the following definition to the protected default branch before creating the Run:

```yaml
on: jewel.merged
jobs:
  report:
    secrets:
      REPORT_KEY: ${{ secrets.REPORT_KEY }}
      REPORT_ZONE: ${{ vars.ZONE }}
    steps:
      - run: |
          test -n "$REPORT_KEY" && test -n "$REPORT_ZONE" || exit 1
          echo 'Report settings available'
```

Enable post-merge checks, choose the file under **Post-merge access** and
verify the commit, names, source scopes and revisions before confirming.
Leaving the default selection runs the checks without these values. A changed
target or a change under any workflow directory also prevents injection.
Bound jobs wait for a qualified trusted worker; they never move to an ordinary
worker. All script steps and matrix instances of a bound job receive its values.
Keep untrusted build or test code in separate jobs. A checkout can introduce
PR-controlled code, even if the workflow itself is unchanged.

Use **Revoke for this run** in the job history to stop access without
changing other Runs. Replacing or deleting an entry instead revokes every
grant pinned to that revision. A revoked Run cannot be reauthorized. If a
value may already have been disclosed, rotate it at its issuer too. The
log filter matches literal values across polls in each stream; transformed
output, files and intentionally copied data are outside that protection.

#### Manual and scheduled workflows

For a one-off check, add `on: workflow_dispatch` to a default-branch
workflow. In an existing Run, open **Workflow jobs → Run workflow manually**.
Verify the branch, commit and job count, then run the selected file. An
unconfirmed submission can be retried in the same panel with its original
request ID. After leaving the page, inspect the job list before launching
again: a new submission intentionally creates another batch.

For periodic checks, add a single UTC schedule to the default branch, for example:

```yaml
on:
  schedule:
    - cron: '*/15 4 * * *'
jobs:
  check:
    steps:
      - uses: actions/checkout@v7
      - run: git rev-parse HEAD
```

As a human superadmin, open **Workflow jobs → Scheduled workflows** on the
Run that should hold the logs. Verify the commit, path and job count before
enabling. This example runs at 04:00, 04:15, 04:30 and 04:45 UTC every day.
The next time is shown in local time. Each batch uses the latest sampled
default-branch commit without secrets. If a previous batch is active the
slot is skipped. The timer survives restarts and completion of the Run.
Remove it from the same Run to stop future batches. If access is revoked or
the definition changes or becomes unreadable, review the cause and remove
the paused timer before authorizing a new one. See the [API](API.md#scheduled-repository-workflows)
for the supported cron syntax and audit outcomes.

When multiple job categories are present, use **Pre-submit**, **Post-submit**
or **Periodic** to filter the list. Expand a job to see logs and controls.
**Cancel job** leaves dependents waiting. **Retry job** uses the remaining
attempts and time of the same workflow. For a required merge check, use
`/retest` on the pull request. If the page reports a conflict or a missing
receipt, check the current state before acting again.

Server details show the last **successful** measurement and its timestamp,
even when the server is currently offline. CPU parallelism is the estimate
available to the node process. Linux memory is `/proc/meminfo` `MemTotal`,
not a container quota. Disk space is available to the account on the node
state filesystem. The Bubblewrap check runs a minimal isolated command;
user namespace and systemd checks run `unshare` and `systemctl --user`.
A failed check can also mean a missing utility or timeout. These probes do
not enable job isolation. Check capabilities again after changing the host.

**Ready** means the node answered. A warning on a connected worker names the
work it cannot accept. Expand **Details** for the affected checks and next
steps. An ordinary worker can pass just one of the agent and job sandbox
checks. Trusted workers only run trusted jobs and also need a working job
environment pipe. Missing or malformed capability flags do not qualify a
worker. A separate planner Harness is optional except for groups with an
explicit planner override, which also need two free slots on one worker.

On Linux, if a required sandbox check fails, Jewel uses up to five seconds of
the remaining probe deadline for a read-only check on the same pinned SSH
connection. It also works with older installed nodes. Managers and operators
can see which system executable is missing or not executable and whether the
SSH session runs as root. The SSH identity can differ from the execution
account. For a root login, [prepare the worker](#prepare-a-worker) and verify
its sandbox results. Changing a display name does not change the SSH identity.

### Bubblewrap compatibility

The worker uses `--size 67108864 --tmpfs /tmp` to limit private temporary
storage to 64 MiB. Check `/usr/bin/bwrap --help` on the worker. A basic
Bubblewrap badge can pass even when the installed command lacks `--size`.
The [Ubuntu 22.04 package](https://manpages.ubuntu.com/manpages/jammy/en/man1/bwrap.1.html)
at `0.6.1-1ubuntu0.3` lacks this option. Upstream [added it in 0.7.0](https://github.com/containers/bubblewrap/releases/tag/v0.7.0).
Installing the controller on Ubuntu 22.04 does not require a native worker
on the same host. Repeating preparation will not upgrade Bubblewrap.

For a blocked worker, the pinned SSH diagnostic recognizes Ubuntu 22.04,
Ubuntu 24.04 and Debian 12 from `ID` and `VERSION_ID` in `/etc/os-release`.
The latest probe stores only a fixed release label. On Ubuntu 22.04, details
warn about the distribution package when Bubblewrap is missing or its help
confirms that `--size` is missing. This does not identify the installed package
version or the configured repositories. Verify both before changing the host.

Use a dedicated worker with a maintained, non-setuid system package that
supports `--size`, such as Debian 12. Keep the host's security policy in
place. Recheck capabilities and verify the job sandbox and deadline; a
trusted worker also needs the environment pipe. A successful help check
alone never enables jobs. Check the agent sandbox separately for coding.

Check `/usr/bin/bwrap` (Bubblewrap), `/usr/bin/prlimit` (util-linux),
`/usr/bin/git`, and for agents `/usr/bin/python3` (3.11 or later). A Python
environment in the login user's home is not mounted in the sandbox. If the
files are executable but isolation still fails, check the host's namespace
policy, security logs and write access to the node's workspace. Repeat the
capability probe after repairs. If the SSH account only permits the node
command, the separate diagnostic may be unavailable; the original sandbox
test is still authoritative.

Keep `JEWEL_MASTER_KEY` stable across restarts and restores. Servers registered
without a login still need the `JEWEL_SSH_PRIVATE_KEY` file on the forge.

### Verify native Ubuntu workers on disposable runners

The `native-worker` jobs use separate Ubuntu cloud images and the same
verified controller and node archive as the clean installs. Each starts
without Bubblewrap. The controller confirms the SSH fingerprint, enrolls a
trusted host as root, installs the node and prepares the worker. The guest
independently checks the low-privilege identity, sandbox and cleanup.

Read the `Native worker:` result. Only `ready trusted=1` demonstrates a
working job with the environment pipe and a 64 MiB private `/tmp`.
The job fills two temporary files, checks that a further page fails with
`ENOSPC`, then releases space and writes again. The Compose demo separately
checks that a concurrent job can still write to its own empty `/tmp`.
These checks run only in disposable sandboxes after verifying the mount.
`size-missing trusted=0` on 22.04 and `apparmor-denied trusted=0` on 24.04
verify that an incompatible host stays out of scheduling. The latter needs
new kernel denial records and an independent reproduction with the worker's
credentials. A temporary tracefs instance follows just the guest node's
threads and descendants during `sandbox.open` to associate the denial with
the launcher or its child. The independent reproduction uses `--info-fd`
and checks the error stage. Namespace creation failures must match the
launcher. A `net_admin` or `sys_admin` denial must follow the launcher's
transition to `unprivileged_userns` and match its child. Missing records,
including suppressed duplicates, leave the cause unverified.
Other failures fail the job. No guest security policy is changed.
These jobs are separate from the three controller installation timers.

The disposable 24.04 guest uses three virtual CPUs. AppArmor can suppress
repeated capability messages for the same profile on one CPU. The test pins
the SSH listener to CPU 0 for enrollment, preparation and probes, checks that
the node reports one available CPU, then restores the listener's affinity.
If blocked, the verifier waits out one kernel print rate interval before each
check: the RPC on CPU 1 and the independent reproduction on CPU 2. It
checks both against new kernel records. These steps never run on a managed
production host. They do not change AppArmor, sysctls or scheduling eligibility.

If the job fails with `Native worker failed: guest stage=`, `baseline` covers
the guest image and boot identity, `identity` the installed files and worker
credentials, and `sandbox` the Bubblewrap checks and job. `rpc-` refers to
the worker and `reproduce-` to the independent process. `policy` covers kernel
prerequisites, `affinity` CPU placement, `trace-*` the worker process chain,
`reply` the expected RPC rejection, and `exit` and `pid` the reproduction's
status and process IDs. `audit` means no matching evidence was established;
`capability` means a transition was seen but the required denial was missing.
`transition`, `stderr` and `mismatch` indicate inconsistent evidence.
`cleanup` covers worker shutdown and final workspace and boot checks.
Raw guest diagnostics stay inside the VM. On failure, read the separate
supervision, QEMU and directory cleanup results. Forced cleanup, an unconfirmed
exit or a failed command always fails the job.

## Application domains

To check a published application, sign in as a human superadmin, open its successful managed deployment and expand **Published apps**. Compare the revision and full hostname before opening a new tab. Configure public HTTPS on port 443, DNS and a certificate chain trusted by the browser. The listing checks the loaded route without testing public reachability. The application can still require its own sign-in or reject the client's address. Keep application and console cookies host-only.

Refresh the list after a release or certificate change. Links expire within 60 seconds, or sooner at certificate expiry. If the list is empty, check proxy enablement, domain approval, TLS and the loaded generation. If the deployment is unavailable, check the active release and any interrupted execution on that server. Resolve uncertain state through the deployment journal and verify a new managed release before relying on a link.

To let a member see one link, first confirm they own the personal Run and already have `deploy` on the target server. This permission allows deployment: **do not grant it solely to show a link**. `operate` or `manage` alone does not qualify. As a human superadmin, verify the member's ID in `GET /api/v1/servers/{id}/permissions` and the active route's `hostname` and `generation` in `GET /api/v1/proxy`. Put the following entry in the local `jewel.toml`, replacing both placeholders, then restart Jewel and reopen the deployment as that member.

```toml
[[proxy.site_readers]]
user_id = "<member UUID>"
hostname = "api.apps.example.org"
generation = "<approved route generation UUID>"
```

The list defaults to empty. Use lowercase hyphenated nonzero UUIDs and a canonical application hostname under `proxy.suffixes`. The console hostname, wildcards, duplicate user/hostname pairs and more than 128 entries are rejected. Each entry discloses one link in **Published apps**. Application sign-in, network rules and proxy administration are unchanged. A new release that moves the route, a disable/enable cycle or a new approval changes the generation. Review the new application before replacing the entry. A certificate renewal on the same generation does not require a new entry.

To withdraw disclosure, remove the entry and restart. Revoking deploy permission also blocks the next lookup. Previously disclosed hostnames cannot be recalled; use the application or network policy to revoke access. Portable configuration snapshots omit the list. Review any existing local configuration before restoring a database or starting an older version; remove the entries before downgrading.

The application proxy is off by default. It has its own listeners, separate from the forge. Set `JEWEL_PUBLIC_BASE_URL` to the forge URL, provide a stable `JEWEL_MASTER_KEY`, and allow SSH forwarding to the intended loopback port on the pinned deployment node. Example Compose override for the Jewel service:

```yaml
services:
  jewel:
    environment:
      JEWEL_PROXY_ENABLED: '1'
      JEWEL_PROXY_HTTP: 0.0.0.0:8081
      JEWEL_PROXY_HTTPS: 0.0.0.0:8443
      JEWEL_PROXY_SUFFIXES: '*.apps.example.org'
      JEWEL_PROXY_ADDRESSES: '192.0.2.10'
    ports: ['80:8081', '443:8443']
```

Replace the example suffix and address. Use comma-separated lists. A bare suffix also permits its apex. All A/AAAA answers at approval must match configured ingress addresses, or addresses resolved for the forge hostname if `JEWEL_PROXY_ADDRESSES` is omitted. Use ASCII DNS names; IDNs and the forge hostname are reserved. Without explicit listener settings the proxy binds to `127.0.0.1:8081` and `127.0.0.1:8443`.

Add `expose: [{host: api.apps.example.org, port: 8080, tls: true}]` under `deploy` in `.jewel/jewel.yml`. Start the application on `127.0.0.1:8080` on the target. Ports must be 1024–32767 and cannot overlap SSH, 2222, the proxy or forge ports. Complete a managed release, then approve the declaration in **服务器池 → 域名与证书**. The same repository and identical deployment config digest can advance on a successful release. Delete approvals before switching repositories, changing the config or executing a manual plan on that node. Disabling preserves the reservation.

Use a matching PEM chain and private key over HTTPS, or enable ACME after accepting the CA terms (`JEWEL_ACME_AGREE_TOS=1`). The default `JEWEL_ACME_DIRECTORY` is Let's Encrypt **staging**; those certificates are not publicly trusted. Set the production directory explicitly for production issuance. Forward external TCP 443 to the ingress. HTTP-01 also requires public TCP 80. Only the demo uses Pebble and `JEWEL_ACME_ROOT`. Check DNS, the challenge method and CA connectivity on failure. Renewals start 30 days before expiry, with backoff from five minutes to one day on failure. A still-valid certificate remains in use. Back up the database and master key separately.

**Cloudflare DNS-01 (optional).** Create a DNS edit token restricted to the intended zone. Keep its single ASCII line in a private regular file outside the data directory, in a directory controlled by the administrator. Use mode 0600 or 0400 on Unix and restrict ACLs on Windows. Mount it read-only for containers. Configure up to 128 exact lowercase hosts under `proxy.suffixes` and restart:

```toml
[[acme.dns01]]
hostname = "api.apps.example.org"
zone_id = "0123456789abcdef0123456789abcdef"
token_file = "/etc/jewel/zone.token"
```

Select **ACME · DNS-01** on that TLS declaration. A/AAAA ingress checks still apply; ensure the host resolves directly to Jewel. Wildcards and delegated challenge names are unsupported. Jewel reads the file for each operation, connects directly to `https://api.cloudflare.com/client/v4` and adds a 60-second TXT at `_acme-challenge.<host>` with a unique `jewel:<UUID>` comment. It reads back the record and waits 60 seconds before CA validation. DNS caching may take longer. Allow 270 seconds for an order plus up to 60 seconds per cleanup attempt. The CA can reuse an existing authorization without a new TXT.

Jewel stores one pending operation, zone ID, host and public TXT value in SQLite before sending a single create. It verifies the exact type, name, comment and value before deleting by ID, then checks absence. Keep other writers away from Jewel records during this operation. On a timeout or restart, reconciliation waits until at least 60 seconds after reservation. Ambiguous ownership, unavailable credentials or unreadable provider state suspend further DNS orders; HTTP-01 remains eligible. Check for `DNS-01 cleanup pending` in the service log and paired `dns_begin` / `dns_finish` events. Restore the same target and working token, inspect the zone for conflicting or delayed writes and leave unrelated records intact. Cleanup requires the proxy listener to be running; it continues with `agree_tos=false` and after route deletion. Disable routes and confirm cleanup before withdrawing local authorization or downgrading. Older versions cannot renew DNS-01. Remove the `[[acme.dns01]]` sections before downgrade. Portable configuration excludes these targets and files. Restoring SQLite preserves the intent, so authorize only one instance to reconcile it.

For later managed releases, upgrade the deployment node before enabling routes. Use a loopback HTTP health check with the same port as every enabled declaration and an expected 2xx status. After the local check, Jewel sends a GET with the reviewed path to each approved virtual host through the actual proxy listener and SSH backend. This checks Host, SNI and the application certificate, independently of public DNS and any external load balancer. Redirects are rejected. For a private issuer set `proxy.health_root` (`JEWEL_PROXY_HEALTH_ROOT`) to a PEM root certificate readable by Jewel. This trust setting is separate from `acme.root` for the ACME directory.

Allow time and rate-limit capacity for up to 32 hosts, eight requests at a time, six seconds per request and 12 seconds total within the deployment deadline. These requests consume the normal traffic budget. Wait for certificates to be active before releasing. A failed check, changed approval during verification, lost channel before a verdict or expired deadline triggers rollback on the running node. If the executor itself disappears, inspect the target. Reconnection reads the journal without repeating the switch. An approved route still points at the live port during verification, so clients may briefly see the candidate before rollback.

Requests are limited to 2 MiB and 16 concurrent requests per upstream. A 502 indicates an SSH or application connection failure; check the enrolled host key, SSH forwarding policy and application health. A 503 can indicate exhausted capacity; a 504 indicates response headers took over 30 seconds.

To set application-wide defaults, restart with these optional `[proxy]` settings:

```toml
[proxy]
global_rps = 1000
domain_rps = 200
hsts_seconds = 300
```

Merge these keys into the existing section. `global_rps` covers all loaded
hostnames together. Each hostname also gets its own `domain_rps` bucket,
even when several domains share a backend. Each limit defaults to 0 (off).
Capacity is one second of traffic, replenished continuously. HTTP redirects,
HTTPS requests and WebSocket handshakes consume capacity, not subsequent
stream data, unknown hosts, ACME challenges or forge requests. Excess traffic
gets 429 with `Retry-After: 1` before reading the body or contacting SSH.
The counters are per process. Reloading an active host keeps its rate budget.

`hsts_seconds` sets `Strict-Transport-Security` on HTTPS responses for all
loaded TLS domains, replacing the upstream value. Omit the key to preserve
upstream policy. Start with a short duration and confirm certificate renewal
before increasing it (maximum 63,072,000 seconds). Before retiring HTTPS,
set it to 0 and continue serving valid TLS so returning clients can clear
their cached policy. Jewel never adds `includeSubDomains` or `preload`.

### Restrict access to an application hostname

Configure the direct TCP peers permitted to reach each application. Add one
table per exact lowercase hostname in the local `JEWEL_CONFIG` file, after
all `[proxy]` keys. Replace the example networks and restart Jewel:

```toml
[[proxy.access]]
hostname = "api.apps.example.org"
allow = ["127.0.0.1/32", "::1/128", "192.0.2.0/24"]
deny = ["192.0.2.5/32"]
```

In this example the two loopback addresses and the IPv4 subnet can connect,
except for `192.0.2.5`. Deny takes precedence. If `allow` is omitted or empty,
all peers outside `deny` can connect. Hosts without an entry are unrestricted.
The rules apply to every generation of the exact host, including after approval
is deleted and recreated. Review aliases and any other paths to the same app.
The forge and current HTTP-01 challenge responses are separate from these rules.

Use up to 128 unique hostnames within `proxy.suffixes`. Wildcards, trailing dots,
the forge hostname and empty policies are invalid. Each list accepts up to 64
IPv4 or IPv6 networks. Specify the network address with a prefix length; use
`/32` or `/128` for one peer. Duplicate networks, including a network repeated
across both lists, fail validation. Use IPv4 notation for IPv4-mapped peers.

Forwarded headers cannot change the decision. A front proxy or source NAT can
make all its clients appear as one peer. Enforce client restrictions there if
it hides the original address. Allowing a local front proxy through loopback
can admit every external client. Check the actual source used by local release
verification too: a 403 during that check triggers rollback. TLS negotiation
precedes this HTTP policy. Denied requests get 403 before redirects, rate
limiting, WebSocket upgrades or upstream connections.

Run `jewel doctor` with the service configuration before restarting. Check rule
counts under **服务器池 → 域名与证书**, then test an allowed and a denied source.
Backup includes the networks in `jewel.restored.toml`; protect this file. Restore
leaves it inactive. Review and explicitly apply its rules before reopening ingress.
Older releases reject this configuration. Before downgrading, disable ingress or
enforce equivalent rules externally.

## Preview an HTML file during a Run

Open the Run's live view, choose a role if needed, then open an `.html` or
`.htm` file in the file tree. On a phone, open the tree using **Files**.
Select **HTML preview** to pause following the agent and read the document.
Return to code to inspect the exact source. Resume following explicitly to
jump to the latest tool. Refreshing the page returns to the code view.

The file comes from the recorded checkout or a complete edit snapshot for
the selected attempt, role and event. The browser needs Web Crypto to check
the edit digest. Use HTTPS or localhost. Tool fragments and write arguments
are code only. Check the source label before reviewing the content.

Preview shows text and basic structure using Jewel's own styles. It omits
repository styles, scripts, images, form controls and link destinations.
There is no build, application server or public URL. Documents over 128 KiB,
deeply nested input and pages without displayable text can still be reviewed
as source within the usual file limits. If a request fails, retry the read;
if the preview module is unavailable after an upgrade, reload the page.

### Compare published HTML in a Run

Open **Changes** and choose **Combined** if there are separate role patches.
Select **HTML preview**, then choose a changed file. Use **Target** and
**Published by agent** to compare the two commits shown on the buttons.
Added files have only the published version; deleted files have only the
target version. The target is the one in the displayed diff. It may differ
from the original checkout. The code diff stays below the preview.

Jewel offers this control when the PR and source commit match the Run's
latest publication and the diff identifies an eligible regular HTML file.
Opening a file reads its complete contents at that commit. If access changes
or a commit is no longer reachable from a branch or tag, check the PR and
your repository access. Retrying reads the same commit. Reload the page to
obtain a fresh diff. The same static preview limits apply as in the live view.

### Preview a page produced by a pull request check

In **Repository checks**, open a successful ordinary job. Choose **App preview
from this check** and compare the attempt number and both full commits with
the PR. A link to an old job still describes the original pair. To review a
newer change, go back to the PR and choose the corresponding check. The
snapshot is untrusted output from repository code. Verify the diff and test
results separately. Opening the preview starts no service and exposes no port.

To provide a snapshot, have the check run the application logic and write
one line to stdout, starting in column one and ending with LF. For example:

```python
from html import escape
from health import health

result = health()
assert result["status"] == "ok"
version = escape(str(result["version"]))
print(f"JEWEL_PREVIEW_HTML <main><h1>Health</h1><p>Version {version}</p></main>")
```

Use a trusted workflow definition on the target branch. Keep secrets and
personal data out of all output. Anyone with log access can read this text.
Only a human session with log access can request the preview. Jewel joins
the final successful attempt's retained stdout in order, after masking. The
limit is 256 stdout segments and 256 KiB total. The single HTML line after
the marker must be nonblank, at most 128 KiB in UTF-8 and free of CR and NUL.
Missing, repeated or incomplete markers, unknown attribution and expiration
make the preview unavailable. The same static filtering rules apply as in the
live view. Closing or going offline removes the frame. Retry manually after
reconnecting; a retry only reads the snapshot.

### Trace a request for changes through a Run

In **Changes**, select **Combined** if the Run has role patches. Expand
**Agent review history** to see the findings, suggested fixes and verdicts
in event order. Expand a pair of short commit IDs to read the full target
and source IDs. **Current diff** means both commits match the displayed
diff. A target branch update can make a review historical even if the agent
has made no more edits. Check the pull request for human approvals, required
checks and merge eligibility.

Choose **View logs** for a round to focus its completion event. This stops
automatic following and clears the role filter. Reopen **Changes** to read
the diff again. The history is available for a published agent version with
a recorded review. If the review records cannot be matched to this Run and
its pull request, retry the read or reload the Run. Neither action submits
a review or dispatches the agent.

## Interrupted Agent publications

Before publishing a native Agent attempt, Jewel reserves its PR ID, base,
previous checkpoint and prepared commit pair in `publication_intents`.
The Git transaction updates `agent/<run>`, `refs/jewel/runs/<run>` and a
private `refs/jewel/publications/<attempt>` receipt together. Successful
receipts stay in the bare repository. Include all private refs in backups.

`serve` checks pending attempts before listening. The scheduler checks them
after 30 seconds, or on revocation. Recovery never reruns the Agent or
publishes the patch again. It verifies the receipt, both parents and both
histories, then records the original publication and queues any configured
reviewer in one SQLite transaction. A rework keeps the same PR. An unpublished
attempt goes to `NeedsHuman`. Check `agent.publication_resolved` in the audit
log for the attempt, commit IDs, `published` and `recovered` flags.

If startup reports `reconcile interrupted agent publications`, preserve
the data directory and keep the service stopped. Compare the named attempt
with its intent, receipt and both Git histories. Restore a consistent backup
if necessary. Never delete intents, move refs or fabricate receipts to bypass
reconciliation. This protocol cannot reconstruct pre-upgrade interruptions.

### Unreadable Run states

Alert on `jewel_runs_unreadable > 0`. The workspace and Run list report only
the number of unreadable records the viewer could otherwise see. A damaged
state invalidates existing model tokens and blocks a live coding attempt from
renewing or publishing. The worker slot stays reserved until exit or lease
expiry. Once the original `Working` state is restored, the interrupted edit
goes to `NeedsHuman` for inspection.

Pending publications and merges have stronger locks. Startup still verifies
the Git evidence. A log entry containing `awaiting Run repair` means verification
succeeded but the intent and its locks are retained. Other work can proceed.
Preserve the database, WAL and all Git refs together; stop the service and
compare the affected attempt with the last consistent backup and audit trail.
Do not guess a replacement state. After repair, restart and check the original
attempt's audit entry. Recovery verifies Git again without repeating a publish.
Conflicting Git evidence still prevents startup.

For managed deployments, an unreadable Run stops transfer acknowledgements,
plan admission and lease renewals. A transfer interrupted before execution
keeps the target reserved. After repair it fails and creates a follow-up task,
even if deployment access was restored. An execution already submitted to the
node keeps its journal and target lock. After repair the scheduler requests
the original journal, never a second execution. Follow the normal inspection
procedure if the node cannot confirm a safe outcome.

### Review earlier checkpoints

Open the run's **Checkpoints** tab. The first page shows up to 50 commits,
newest first. Use the page controls to find an older entry, select it, then
choose the file to replay. Paging keeps the displayed file on the selected
commit until you choose another. Each page uses the same private Git history
even if the agent appends a new checkpoint while you are reviewing it.
Reopen the tab to load the latest history. A link from a pull request still
opens the checkpoint referenced by that publication.

### Save an encrypted checkpoint

On main, open a Run's **Checkpoints** tab over HTTPS or localhost. Select the
exact checkpoint, then choose **Save encrypted copy**. Check its full ID and
enter a long, unique passphrase twice. Use 12–256 characters without control
characters. Keep it in a separate password manager. Jewel cannot recover it.
Never use your sign-in password, a model credential or the master key here.

The browser encrypts the validated files locally. Immediately before download
it reads the same checkpoint again and compares the Run, commit and all five
files. An expired session, changed response, hidden tab or cancellation stops
a pending export. Check your browser's download list for
`jewel-checkpoint.jcp`. Keep the file private. Anyone with it and its passphrase
can read this snapshot even after access in Jewel is revoked.

Use the [offline reader](../scripts/read_checkpoint.py) with Python 3.11+ and
the Python `cryptography` package. Prepare the dependency on a trusted machine
before disconnecting. No Jewel server, API token or network is required to read
the copy. The prompt takes the exact passphrase, including any spaces.

```sh
python3 -I scripts/read_checkpoint.py jewel-checkpoint.jcp
```

The default prints the Run ID, checkpoint commit, business commit and SHA-256
of each file. Compare them with a trusted Run record. To require known IDs
and write plaintext, use a **new** directory under a private parent. Protect
the parent's access permissions, including its inherited ACLs on Windows.

```sh
python3 -I scripts/read_checkpoint.py jewel-checkpoint.jcp \
  --run "$RUN_ID" --commit "$CHECKPOINT_COMMIT" --output ./private-checkpoint
```

The reader verifies the encrypted envelope, identifiers, manifest, transcript,
tool records and final usage before writing `plan.md`, `manifest.json`,
`usage.json`, `tools.ndjson` and `transcript.ndjson`. Read these as untrusted
text. A write error can leave a partial directory. A copy carries no server
signature and grants no permission to submit, execute or approve a change.
It covers one replay only. Keep regular [volume backups](#backup-and-restore)
for repositories, databases and recovery. No server history is pruned.

The v1 file starts with the UTF-8 bytes of `Jewel checkpoint v1` and a line
feed, a random 16-byte salt and a random 12-byte IV. The entire header is
authenticated. PBKDF2-HMAC-SHA-256 with 600,000 iterations over the exact
UTF-8 passphrase derives a 256-bit key. The remaining bytes are AES-GCM
ciphertext and a 16-byte tag. The payload is a UTF-8 checkpoint replay JSON
object with a 32 MiB limit and at most 4 MiB per file.

### Interrupted direct checkpoint appends

Direct API appends reserve `checkpoint_intents` while Git holds the business
and checkpoint ref locks. The private ref is the publication evidence. A pending
intent prevents another direct or native publication on the same Run. Jewel
checks all intents on startup, then scans every 30 seconds for intents at least
30 seconds old. It compares the locked ref to the old and prepared heads without
holding a database transaction. The old head clears an abandoned intent. The prepared head with the exact
parent records `checkpoint.appended` and its audit entry in one transaction with
intent removal. Recovery never moves either ref or resubmits the request.

If `checkpoint reconciliation pending` persists, preserve the data directory,
check free space and compare the intent, private head and parent before restoring
a consistent backup. An unexpected head or lock conflict retains the intent;
unrelated Runs can continue. Earlier versions did not journal direct appends.

## Issues and linked work

Open **Issues** as the personal repository owner or a superadmin. Search by title and switch between open and closed results. Open an issue to share its URL, comment, or link existing tasks and pull requests in the same repository. Removing a link keeps the target and its history. Imported issues retain their original author, text and state.

**Create task for issue** shows the selected issue and its revision. Write the task instructions yourself. Changing repositories clears the selection. Creating a task also creates its first Run; dispatch is separate. After a lost response, use **Retry** in the same dialog to retrieve the existing Run.

An edit, close, reopen or link change invalidates older previews. Compare the latest version and copy any draft text you need before cancelling an edit. Drafts do not survive reload. Comments do not invalidate edits. The audit events `issue.created`, `issue.updated`, `issue.commented`, `issue.linked` and `issue.unlinked` record the actor and revision without copying discussion text.

## Save an overall review while checking a job

Sign in with a human account and open a local pull request. Under **Reviews**,
enter a comment and choose **Save draft**. The text box clears. You can now
inspect a job, return in the same tab and reload. Each open request has one
encrypted overall comment per login, separate from its inline draft. Saving
or replacing a draft stores it in browser session storage for up to 24 hours.
It sends no comment to the server. Use HTTPS or localhost. Closing the tab,
changing login or clearing site data can make the draft unavailable.

With the text box empty, choose **Restore draft**. Jewel reads the request
and diff again and checks the edit revision and both Git commits. A mismatch
blocks recovery. If verification fails due to connectivity, reconnect and
choose **Restore draft** again. Restoring does not replace text you have typed.
**Replace draft** overwrites the saved copy. **Discard draft** also clears
the restored text, including any changes made since restoring it.

Review the text and choose **Comment**. A restored draft cannot approve,
request changes, merge or run `/hold`, `/unhold` or `/retest`. The limit is
100,000 UTF-8 bytes. Before sending, Jewel marks the draft as pending. It
clears the draft after the response and the review history agree. If delivery
is unconfirmed, check the review history for the author, text and revision
before discarding the local record. Refreshing the page cannot resend it.

## Resume an inline review

On an open pull request, use the plus button on an added or removed line.
Type a comment, optionally select a severity and enter a suggestion, then
choose **Save draft**. This closes the editor without posting a review.
Each pull request has one slot in the current tab. **Replace draft** overwrites
that slot. The overall review, approval and merge controls are separate.

Return in the same tab and login within 24 hours of saving. **Resume** above
the changed files checks the request and both commits again, then opens the
original line, including on later pages of a large diff. **Cancel** leaves the
last saved copy intact. Choose **Discard draft** to remove it. A changed
revision, a missing line or an unreadable draft prevents resuming. A network
error during verification leaves the draft available for another check.

Use **Send** to publish. If a resumed draft has an uncertain outcome, check
the review history for your comment on the correct version and line before
discarding the local record. Jewel cannot resend a pending draft. Storage
requires HTTPS or localhost and browser session storage. Closing the tab,
changing login or clearing site data can make drafts unavailable.

## Ordinary pull request changes

Open an ordinary local pull request as the personal repository owner or a
superadmin. Choose **Edit pull request** to replace the title and description.
Saving requires fresh reviews, including all required path signatures. If
someone else saved first, copy your draft before cancelling and comparing
with the new version. A page reload discards the draft.

**Close pull request** keeps both branches, review history and queued jobs.
It stops the automatic check subscription. After **Reopen pull request**,
subscribe again if needed. Check results still refer to the Git commits they
tested. A new review is required even if both branches are unchanged.
Imported, Agent-managed, merged and currently merging requests cannot be
changed this way. Audit events `pull_request.edited`, `pull_request.closed`
and `pull_request.reopened` identify the actor and revision; they do not
contain the replaced title or body.

Use **Comment** to discuss the displayed changes without approving, requesting
changes or merging. For queue commands use the dedicated controls. During a
conflict, **Merge checks** lists up to 64 paths. Select an underlined path to
focus its file in the diff. An ordinary request cannot be approved and merged
from this panel while the preview reports conflicts. Resolve them on the source
branch, push and select **Refresh diff**. Check both commit IDs before approving.

When you can approve and merge an ordinary request, choose **Merge method**
above the approval buttons. **Merge commit** preserves both histories.
**Squash and merge** uses the PR title for one new commit. **Rebase and merge**
keeps the individual authors and messages on a linear history. Check the
[replay limits](API.md#merge-methods) if an intermediate commit conflicts or
changes paths outside the final diff. Review and merge are separate requests:
an approval can succeed even when the merge fails. Refresh before retrying.

## Interrupted PR merges

Before publication, Jewel saves a `merge_intents` row in SQLite. Each attempt
has a private `refs/jewel/merges/<attempt>` receipt. The publishing Git
transaction verifies the source and advances both the target and the receipt
from the old target to the prepared merge. Successful receipts remain in the
bare repository. Squash and rebase also create a private
`refs/jewel/reviewed/<method>/<attempt>` pointing at the reviewed source in
that transaction. Keep this ref even after deleting the source branch; the
new history may not otherwise retain the original commits. Back up the
database and repositories together. Resolve pending attempts before downgrading.

`serve` reconciles pending attempts before accepting traffic or starting
schedulers. The merge scheduler also checks attempts at least 30 seconds old.
Recovery never repeats a branch update. It verifies the receipt, ordered
parents, tree and reachability from the target. For linear methods it also
checks the reviewed source pin; for rebase it compares both chains, including
the original authors and messages. It then commits the PR, Run
events, audit and any bound deployment together. An unpublished attempt is
retired with `pull_request.merge_aborted`; the PR stays open. A temporary
error during merge can therefore precede a successful recorded merge. Check
the PR and its reviewed revisions before retrying.

If startup reports `reconcile interrupted PR merges`, keep the service stopped
and preserve the whole data directory. Match the logged attempt ID against
`merge_intents`, the private receipt and the target history. A conflicting
receipt, missing target or unverifiable history needs operator review. Restore
a consistent snapshot if necessary. Do not fabricate a receipt or delete the
intent to force startup. This protocol applies to new PR merges only.

## Repository trash

As a human superadmin, open repository settings, select **Move to trash**,
type the full case-sensitive `owner/name` and confirm. To undo this, open
**Repositories → Repository trash**, check the original address and confirm
restoration. A conflict requires a fresh check. If a receipt is missing, use
**Check repository status** before taking another action.

Only idle code-only repositories qualify. Even closed tasks, issues or pull
requests, team grants, model bindings or repository-scoped profiles, path
policies, webhooks, workflow settings, imports and pending operations can
block removal. Finish active Git or web transfers first. No linked data is
deleted to make a repository eligible.

The original address stays reserved and the bare repository remains in the
data directory, including in backups. This does not free disk space. The
repository disappears from normal listings, and web, HTTP Git and SSH Git
access stop. Restoration preserves the ID, refs, visibility and individual
grants. Review who will regain access. Reissue any needed personal or agent
Git tokens: revoked credentials are never reactivated by this operation.

Take a **pre-upgrade snapshot** before enabling this feature. Before committing
the first removal, Jewel seals the volume for v4, even if the final database
commit then fails. The seal remains after restoration. Older versions reject
the volume and v4 backups. To downgrade, use the matching pre-upgrade snapshot
on a fresh volume; reconcile any intervening changes and credentials separately.
Never remove or edit `.restore-in-progress`: the exact v4 receipt at this path
protects against older binaries serving hidden repositories. An empty or invalid
receipt still indicates interrupted activation. Keep the volume for diagnosis
if the receipt is missing or invalid, or a recycled repository fails its HEAD
or directory checks. Recover from a verified snapshot on a fresh volume.

## Backup and restore

Use a maintenance window. Stop the server and any external writers before
backup, migration or restore. These commands and `serve` take an exclusive
data-directory lock. v3 and v4 backups contain a consistent SQLite snapshot (including
committed WAL records and configuration stored in the database), all bare Git
repositories including internal refs, the effective non-secret server settings
of the **backup process** and a SHA-256 manifest. Supply the same configuration
as for `serve`. Comments, original files and secret inputs are excluded. Keep the master
key, SSH keys, Compose overrides and environment separately. Worker-side
artifacts and deployment journals are on the nodes and need their own backups.
Protect the snapshot as private data; checksums detect damage, not forgery.

```sh
docker compose stop jewel
docker compose run --rm --no-deps jewel backup --output /data/backups/pre-upgrade
docker compose cp jewel:/data/backups/pre-upgrade ./pre-upgrade
# Preserve a copy off-host; retain the previous image tag and the old volume.
docker compose build jewel
# On main, rehearse with the candidate image before touching the live database.
docker compose run --rm --no-deps jewel verify-backup --input /data/backups/pre-upgrade --check-key
docker compose run --rm --no-deps jewel migrate
docker compose up -d --no-build jewel
docker compose exec jewel jewel doctor
```

The explicit `migrate` command tests migrations on a snapshot before applying
them to the source. Allow space for an extra database. To roll back, stop the
new instance and use the previous image with the pre-upgrade snapshot. Restore
requires an empty target volume and verifies files, SQLite integrity and Git
connectivity before activation. v1 backups lack checksums; v1 and v2 have no
separate settings snapshot. A [sealed volume](#repository-trash) produces a v4
backup, which requires a trash-aware binary to restore. Other backups remain v3.
For a local Docker
installation with a fresh named volume and a readable snapshot:

```sh
docker volume create jewel-restored
docker run --rm -v jewel-restored:/data -v "$PWD/pre-upgrade:/backup:ro" \
  jewel:local restore --input /backup
```

Older images populated new volumes with shell startup files. If restore rejects
a seemingly fresh directory, use a current image and a **new** empty volume;
keep the original volume intact. The backup directory must be readable by UID
10001 inside the container. For a local snapshot kept on the original Docker
volume, mount that volume read-only at `/original` instead of binding the host
directory, and use `--input /original/backups/pre-upgrade`.

Review `jewel.restored.toml` in the restored data directory. Adjust paths, host
keys, public URLs, listeners and proxy policy for the new machine before copying
it to your trusted config location. Restore never loads it automatically.
Point the Compose `jewel-data` volume at the restored external volume and supply
the original master key before starting. If activation was interrupted the
`.restore-in-progress` marker blocks startup; keep that volume for diagnosis
and repeat the restore on a fresh one. Run `python scripts/test-backup.py`
with Python 3.11+ after a local debug build to exercise crash recovery and a full restore.

### Verify a backup before upgrading

Use the candidate binary on **main**. The command accepts snapshots from
`v0.1.0-beta.1`, whose binary predates this command. You can check a completed
snapshot while the original instance runs. Creating a snapshot still requires
the [offline procedure](#backup-and-restore). Use only your own trusted backups.

```sh
jewel verify-backup --input ./pre-upgrade
# Supply the original JEWEL_MASTER_KEY through the environment.
mkdir -m 700 ./rehearsal
jewel verify-backup --input ./pre-upgrade --scratch-dir ./rehearsal --check-key --json
```

The command copies the snapshot into a private temporary directory. It checks
the manifest and available digests, validates saved settings, runs SQLite
integrity and foreign-key checks, checks Git connectivity and tests the same
migrations and webhook pause as restore. It does not load the live configuration,
take the service lock, activate a volume or start a listener. Keep the input
unchanged throughout. A read-only mount works. The temporary copy is removed
before a success report. After a forced interruption, inspect the scratch
directory for private `.jewel-verify-*` directories.

Allow room for a full copy plus SQLite migration space. The default is the
system temporary directory. For larger backups the stock Compose service's
64 MiB `/tmp` can be too small. Mount an existing private directory writable
by UID 10001 as `/scratch` and pass `--scratch-dir /scratch`. Keep it outside
the backup and separate from live repositories.

Stop on any nonzero exit. On success, `--json` returns the backup format,
repository count (including recycled repositories), `checksums` (v2+),
`settings` (v3+) and `master_key_samples`. That last value is `null` when
`--check-key` was omitted. With the flag, the key must be well formed.
Zero means the snapshot had no credential samples to authenticate it.
A positive number counts the samples authenticated by the same checks as
`doctor`, including every registry credential. A mismatch fails the command.
Keep a tested off-host copy and perform a fresh-volume restore before retiring
the original. This rehearsal stops before publishing files and cannot establish
whether the target host will boot or external services will work.

## Diagnostics

`jewel serve` emits one JSON object per tracing event on stdout. Match an HTTP
response's `X-Request-ID` to the `request_id` in `docker compose logs --no-log-prefix jewel`.
Jewel generates the ID itself, including on authentication failures. Access
records include the method, route template (or `fallback`), status and time to
response headers in `elapsed_us`. They exclude request headers, concrete paths,
query strings, bodies and raw error chains. Successful health, readiness,
metrics and hashed asset requests are omitted. The built-in application proxy
logs response status and `elapsed_ms` separately. Set log rotation in the host
or container runtime. Keep query strings out of external proxy logs too.

The scheduler checks for abandoned jobs with a 120-second grace period.
Jobs with an expired heartbeat and saved commands follow the normal retry budget.
Older running records without a heartbeat are failed after the grace period,
measured from the recorded start or creation time. Verify any external effects
before a manual retry. Legacy queued jobs with no saved commands are cancelled
even if their dependencies are blocked. Recreate these from the original workflow.
The scheduler keeps the rows and logs, records `job.legacy_recovered` in the audit
log, and invalidates checkout grants when leaving the running state.

Use `docker compose ps`, `docker compose logs jewel`, `/healthz`, `/readyz`, and
`/metrics`. Run `jewel doctor` as the service user with the same environment.
It checks Git 2.38+, directory writes, interrupted restores, SQLite, the master
key, the configured HTTP listener (free or serving `/readyz`) and embedded UI.
For a new data directory it tests migrations on a temporary database. For an
existing database it reads the Run schema and authenticates one encrypted
record per populated credential type without applying migrations. With no
encrypted records, only key format can be checked. A missing `JEWEL_MASTER_KEY`
fails `doctor` and the example systemd pre-start check, even though `serve`
can run with encryption-dependent features disabled. If validation fails
after restore, check the original key and snapshot together. Do not generate
a replacement key to recover previously encrypted data.

`/metrics` exposes instance-wide Prometheus aggregates without resource IDs.
Except for the gateway histogram, proxy counters and data volume, samples come from a single SQLite read snapshot.

- `jewel_runs_total`, `jewel_jobs_total`, `jewel_deployments_total` count
  records, not attempts. `jewel_runs_queued`, `jewel_jobs_queued` and
  `jewel_jobs_running` count records currently in each state, including
  queued jobs waiting for dependencies or workers. `jewel_runs_unreadable`
  counts records with an invalid stored state, included in `jewel_runs_total`.
- `jewel_artifact_copies` counts acknowledged worker/digest pairs including
  partial uploads. `jewel_artifact_copies_expired` counts those past retention.
  `jewel_artifact_uploads_pending` includes in-flight chunks and uncertain
  outcomes. `jewel_artifact_uploads_overdue` counts intents aged 24 hours,
  including those deferred by shared retention. If the backlog grows, check
  worker reachability, node version, clock skew and cleanup errors.
- `jewel_release_archive_receipts` counts non-retired deployment archive
  receipts, including in-flight transfers, protected versions and lost replies.
  Several deployments may share one tar. This is neither a file count nor a
  count of files eligible for deletion.
- `jewel_pushes_pending` counts outstanding push workflow receipts, including
  `jewel_pushes_unconfirmed` awaiting publication evidence and
  `jewel_pushes_retrying` after read failures. `jewel_pushes_unresolved`
  counts retained receipts skipped for missing evidence. Investigate increases
  using the audit log; all four samples are gauges without branch or user labels.
- `jewel_deployment_success_ratio` divides `jewel_deployments_succeeded` by
  `jewel_deployments_finished` (succeeded, failed or rolled back).
  `jewel_server_ready_ratio` divides `jewel_servers_ready` by `jewel_servers`
  using the last recorded status, not a network probe at scrape time. Both
  report `NaN` without a denominator.
- `jewel_import_installs_unresolved` counts outstanding installation intents
  for expired jobs or jobs no longer in the queue. Investigate a persistent
  nonzero value using the [import recovery procedure](#one-time-repository-imports).
- `jewel_repository_creations_pending` includes active creations and interrupted
  installations. See [repository creation recovery](#repository-creation-recovery)
  if the gauge stays nonzero after the next idle recovery cycle.
- `jewel_data_disk_unknown`, `jewel_data_disk_low` and
  `jewel_data_disk_below_reserve` are 0/1 gauges sampled from `data.dir` at
  scrape time. Low means below 2 GiB, 10% or the configured reserve. Alert
  immediately on unknown or below reserve. Only a human superadmin can view
  exact byte counts in Jewel. Readiness is independent of this threshold.
- `jewel_servers_disk_low` counts ready nodes with less than 2 GiB or less
  than 10% free on the node state filesystem. It includes all nodes counted
  by `jewel_servers_disk_critical` (less than 1 GiB). Alert immediately on
  `jewel_servers_disk_critical > 0`. `jewel_servers_disk_unknown` counts ready
  nodes without a free-space measurement; missing total size only disables
  the percentage check. `jewel_servers_workspace_cleanup_errors` counts nodes
  reporting a failed cleanup request or one or more lease errors. These four
  gauges use only the latest probe record for each ready node. Check readiness
  separately and inspect probe times in the server pool if polling is disabled.
- `jewel_servers_artifact_quota_low` counts ready nodes at or above 90% of
  their artifact budget, including `jewel_servers_artifact_quota_full` (100%
  or more). Investigate full nodes immediately. Check persistent
  `jewel_servers_artifact_quota_unknown` for old nodes, invalid configuration,
  busy transfers or incomplete directory scans. These gauges count nodes;
  they do not expose byte totals or host labels.
- `jewel_servers_build_cache_high` counts ready nodes reporting at least
  8 GiB of idle exclusive Docker build cache. `jewel_servers_build_cache_unknown`
  counts ready nodes that detected Docker but could not measure the cache,
  including outdated nodes and incomplete, oversized or timed-out responses.
  Neither includes nodes without detected Docker. Check the latest probe time
  and the node's socket access if an expected measurement disappears.
- `jewel_releases_retrying` counts managed deployments awaiting recovery.
  `jewel_releases_stalled` counts those with an active five-minute alert,
  including alerts read by an operator. Both are gauges persisted across restarts.
  `jewel_releases_interrupted` counts separate inspection holds. Alert on any
  nonzero value: these targets will not resume without a human decision.
- `jewel_gateway_requests_total` counts authorized gateway reservations.
  `jewel_gateway_input_tokens` and `jewel_gateway_output_tokens` are gauges:
  they include outstanding reservations and can decrease at settlement.
- `jewel_gateway_response_headers_seconds` measures time to provider response
  headers, transport failure or timeout, excluding local authorization, model
  probes and body streaming. The histogram resets on process restart. Example
  p95: `histogram_quantile(0.95, sum by (le) (rate(jewel_gateway_response_headers_seconds_bucket[5m])))`.
- `jewel_proxy_requests_total` and `jewel_proxy_5xx_total` count responses for
  matched routes since process start. These include redirects, application
  responses and proxy errors. Unknown hosts, ACME challenges and TLS handshake
  failures are excluded. No domain labels are exposed. Administrators can see
  per-domain counters and P95 on **Domains and certificates**. Duration starts
  at route selection and includes request body ingestion through response
  headers, excluding subsequent downloads and WebSocket traffic.

## SSH archive delivery

Select a ready deployment host on the Run to preview the current default branch.
Review the commit, strategy, forward timeout, rollback step count and approval
policy before binding. If the branch moves, refresh and review the new preview.
The estimate uses the last recorded SSH sample, the configured rate ceiling and
each compressed or raw frame including base64 and one round trip. It excludes
build, switch and verification time. Run a fresh server probe if the sample is
missing or old. A missing estimate does not prevent binding. The preview sends
nothing to the host. Delivery measures the actual link and checks the merged
archive and remote cache again, so the transfer can be smaller or larger.

For a small source tree, a human superadmin may select **Git** before binding.
Upgrade and probe the Linux deployment node first (`node.git_build=1`), install
Git in `/usr/bin` or `/bin` and allow SSH remote forwarding on loopback only.
Use a trusted deployment account: Git sends the complete commit snapshot,
**including files marked `export-ignore`**. Keep SSH relay for tar-only hosts.
The snapshot limit is 10 MiB of uncompressed objects and 32,768 objects; the
resulting tar must still fit 64 MiB. Both transports supply the same verified
tar to the configured commands. The commands are responsible for local builds.

**Auto** lets a human superadmin compare both encodings before binding. The
preview selects Git only if its cold-cache transfer estimate is strictly lower.
Without a usable sample, node support or a small enough Git snapshot it uses
relay. Check the selected method and its file scope before binding. Refresh to
compare again after a new probe. The choice stays fixed through merge and retry.

The node keeps one shallow bundle and checksum per repository under
`~/.jewel/git-build/cache`. Don't remove these or `git-build/incoming` during
transfers. A damaged cache is ignored on the next new deployment. If a pinned
base goes missing during an incremental transfer, or Git versions/attributes
produce different tar bytes, the plan stops before execution. Check node Git
and use a fresh Run to select relay. `git-build.manifest` records the actual
base (null on a cold start), revision and byte counts. `git-build.sending` and
`git-build.confirmed` report raw bundle bytes, four estimated round trips per
chunk and actual elapsed time. SSH and control overhead are excluded.

On upgraded Linux nodes, Git transfers share a 256 MiB `incoming` budget and
a 512 MiB `cache` budget, measured by file length. A full cache skips the new
cache entry but still delivers the verified tar. A full staging area or less
than 1 GiB free after the estimated write stops delivery before execution.
Allow another 192 MiB plus the tar size when materializing a snapshot.
Check `df -h ~/.jewel` and `du -ah --apparent-size ~/.jewel/git-build`.
Keep any disconnected deployments in mind before removing a pinned base.

Preparing a transfer reclaims up to 16 other marked, unlocked transfers whose
files have all been idle for 24 hours. Success retires the incoming bundle.
Temporary bare repositories in `git-build/scratch` have separate directory
and lease locks. Preparation and materialization reclaim abandoned ones after
one hour (one minute with less than 2 GiB free). Unmarked legacy directories
need manual review.

`~/.jewel/artifacts` has a default 8 GiB budget per upgraded node. Job uploads,
relay partials, verified archives from both transports and sidecars all count
by logical size. Linux nodes also check the 1 GiB free-space reserve. A new
transfer can reclaim up to 16 other marked, unlocked partials idle for at least
24 hours. It never removes a published archive to free space. A verified tar
can still be reused when the budget is full. Check `du -ah --apparent-size
~/.jewel/artifacts` and reconcile active, interrupted and rollback revisions
before archiving old deployment data. Job retention operates separately.
Build commands and package managers need their own output and cache limits.

To override the budget, atomically replace `~/.jewel/artifact-quota-mib`
as the node account. Use a regular file containing one positive decimal MiB
count (1–4294967295, optional LF or CRLF). For example, for a 4 GiB budget:

```sh
set -eu
cd "$HOME/.jewel"
tmp=$(mktemp .quota.XXXXXXXX)
trap 'rm -f "$tmp"' EXIT
printf '%s\n' 4096 > "$tmp"
mv -T "$tmp" artifact-quota-mib
```

The next admission reads the new value. Removing the file restores the
default. A malformed or unreadable file blocks new uploads and publication
of new archives. Lowering a limit does not evict existing files. A verified
archive remains reusable. Check the node again to refresh the UI. The probe
tries a shared lock without waiting, and checks a 16,384-entry and 250 ms
budget between entries. An incomplete or unsafe inventory is reported as
unknown; write admission always checks the full inventory for growth.

### Deployment archive retention

`relay.archive_retention_days` (`JEWEL_RELAY_ARCHIVE_RETENTION_DAYS`) applies
to the final tar for both relay and Git delivery. The default is 30 days from
deployment completion. Set 1–3650 days or 0 to pause collection. Receipts
continue to be recorded while paused. Reducing the interval applies to
existing receipts on the next pass after restart.

The controller records the final SHA-256 before transfer to a node advertising
`archive_retention:1`. A pass starts after a 60-second delay, checks up to 16
receipts and has a 45-second SSH budget. Only ready, confirmed deployment
targets qualify. All references on that target to the same tar must expire.
The last two distinct successful managed revisions per repository, the latest
success and latest managed success with their rollback targets, pending or
active deployments, inspection holds, unresolved execution failures and
approved proxy targets (including disabled routes) are protected. Retention
does not remove deployment history, Git bases, extracted releases or images.

On 64-bit Linux, new tar files use `user.jewel.archive_v1` to bind the receipt
to the device and inode. A matching digest alone is insufficient. A copied
marker, corrupt tar or invalid marker defers collection; check node logs and
the original deployment before manual intervention. Files without user xattr
support and unmarked legacy archives need manual review. Do not share a node
state directory across controllers. Audit event `release.archive_retired`
reports `removed`, `absent`, `superseded` (another receipt owns the file) or
`unowned` (no marker). Only `removed` records an actual unlink by this pass.

Set `require_approval: true` under `deploy` in `.jewel/jewel.yml` on the default
branch to require approval for managed releases. Check the spelling of all
`deploy` fields before upgrading: unknown keys now prevent binding and transfer.
If an older automatic binding ignored a required gate, create a new Run and bind
again. Otherwise you can opt in for just one Run by selecting **Require superadmin
approval after merge** before binding the target. Both settings default to false.
Open the resulting deployment from the inbox, check the target and full merge
commit against the reviewed change, then approve or reject and confirm. A hold
survives restarts without reserving the host. Reject an obsolete hold if a newer
deployment has already queued or executed. Rejection preserves the Git merge.

Use consistent `region` names when registering workers and deployment hosts.
Bind the release target on the Run before dispatch to prefer workers in that
region. If no local worker qualifies, automatic selection can use another
region immediately. The Run page compares current labels on visible assigned
workers and the target. A mismatch is a placement hint, not a measurement of
the relay: the SSH archive still travels from Jewel to the deployment host.

Upgrade `jewel-node` with the server. `JEWEL_RELAY_BYTES_PER_SECOND` limits each
managed release's outgoing data stream in bytes per second (0 for unlimited,
otherwise at least 4096). This includes base64 and RPC framing, excluding SSH
overhead and control messages. The `relay.sending` Run events contain the
measured round-trip time, throughput, encoded size, estimate and deadline for
each missing chunk. Acknowledgements include measured elapsed milliseconds.

The deployment detail compares the estimate for the current pass with the
sum of acknowledged upload times. Each missing chunk contributes one round
trip plus its framed, optionally compressed size divided by measured throughput.
The remaining estimate changes on receipts, not on a timer. On reconnect the
target verifies its copy and a new estimate covers only missing data. Full
reuse has no timing sample. These figures exclude retries and execution.

On connection failure Jewel schedules a retry after 2, 4, 8, 16, then 30
seconds, capped at 30 seconds. Allow for the two-second scheduler tick and
individual request timeouts. The deployment detail shows the next scheduled
attempt. On the first failure at or beyond five minutes without progress,
check the inbox for the affected target and verify the SSH connection and
node health. A manifest or chunk acknowledgement clears the retry episode
only when the confirmed byte count exceeds the previous maximum for this
deployment. An empty manifest or replaying a lost prefix does not reset the
timer, even after a restart. The progress bar reflects the current copy on
the target. At the first failure after 30 minutes **before execution**, Jewel stops
the transfer and creates a follow-up task. Once execution may have started,
the target stays reserved until the matching journal can be reconciled.
Restore connectivity to the original node and preserve its journal. Jewel
does not resend the plan or infer a rollback from a timeout.

If an executor disappears or its journal is missing, open the **Deployment**
notification. The server remains reserved across restarts. For a managed
deployment, `POST /api/v1/deployments/{id}/status` returns the node journal
without releasing the queue. Preserve `~/.jewel/deploys/<id>.json`. Check the
last confirmed forward and rollback steps, the pending action if present, the
running service revision, remaining processes and health. Missing receipts do
not prove a command had no effect. Reconcile the service manually if needed;
do not replay the plan or reconstruct Compose input from mutable files.

Once the server is safe for the next deployment, a signed-in superadmin can
record findings in the detail page and choose **Mark failed and resume queue**.
The note is visible to repository readers of the Run and follow-up task. The
action does not change the running service or promote it to a healthy release.
The node keeps its interrupted receipt to reject late plan delivery. If the
target is still unsafe, leave the hold in place. Reading the notification
does not release it. This procedure applies to managed post-merge releases.

After an automatic rollback, sign in as a human superadmin, open the rolled-back
deployment and expand **Changed files**. Check the restored and failed commit IDs
and open **Previous deployment** to verify the successful release. Renames show
both paths. This view compares repository trees; verify the actual service on
the host separately. Opening the list leaves the investigation task untouched.
If the comparison fails, check repository history and release records before
retrying. The server withholds the entire list if either commit is unavailable
or the changes exceed the [API limits](API.md).

`sh scripts/e2e-demo.sh` uses a disposable `NET_ADMIN` helper in the demo
deployment container's network namespace to apply Linux `netem` during both
releases. For kernels without netem use `JEWEL_E2E_NETEM=0` to skip that part.
