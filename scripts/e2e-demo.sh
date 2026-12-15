#!/usr/bin/env sh
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
BASE_URL=${JEWEL_E2E_URL:-http://127.0.0.1:3000}
export COMPOSE_PROJECT_NAME="jewel-e2e-$$"
export COMPOSE_FILE="docker-compose.yml:scripts/compose-demo.yml"
demo_dir=$(mktemp -d)
export JEWEL_IMAGE="${JEWEL_E2E_IMAGE:-jewel:e2e}"
export JEWEL_RELAY_BYTES_PER_SECOND=131072
export JEWEL_MASTER_KEY="$(python3 -c 'import base64,secrets; print(base64.b64encode(secrets.token_bytes(32)).decode())')"
export JEWEL_API_TOKEN="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"

api_curl() {
  if [ -n "${JEWEL_API_TOKEN:-}" ]; then
    curl -H "Authorization: Bearer ${JEWEL_API_TOKEN}" "$@"
  else
    curl "$@"
  fi
}

json_field() {
  field=$1
  python3 -c "import json,sys; value=json.load(sys.stdin); print(value${field})"
}

workflow() {
  workflow_run_id=$1
  workflow_action=$2
  workflow_extra=${3:-}
  workflow_body="{\"action\":\"$workflow_action\"${workflow_extra}}"
  if ! result=$(api_curl --fail-with-body --silent --show-error -X POST -H 'content-type: application/json' \
    -d "$workflow_body" "$BASE_URL/api/v1/runs/$workflow_run_id/workflow"); then
    echo "Run $workflow_run_id action $workflow_action failed: $result" >&2
    exit 1
  fi
  printf '%s\n' "$result"
}

advance_to_reviewing() {
  review_run_id=$1
  workflow "$review_run_id" advance >/dev/null
  workflow "$review_run_id" advance >/dev/null
  workflow "$review_run_id" advance >/dev/null
  workflow "$review_run_id" advance >/dev/null
  workflow "$review_run_id" advance >/dev/null
}

cleanup() {
  rm -rf -- "$demo_dir"
  if [ "${KEEP_JEWEL_E2E:-0}" != 1 ]; then
    docker compose down --volumes --remove-orphans >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT INT TERM

echo "[1/11] start Jewel and wait for readiness"
docker compose up -d --build jewel >/dev/null
i=0
until api_curl --fail --silent "$BASE_URL/healthz" >/dev/null; do
  i=$((i + 1))
  [ "$i" -lt 90 ] || { echo "Jewel did not become healthy" >&2; exit 1; }
  sleep 1
done
api_curl --fail --silent "$BASE_URL/readyz" | grep -q 'ready'
api_curl --fail --silent "$BASE_URL/manifest.webmanifest" | grep -q 'Jewel'
docker compose exec -T jewel jewel doctor

echo "[2/11] initialize administrator, organization, and repository"
login=$(docker compose exec -T jewel cat /data/bootstrap-admin.txt | python3 -c 'import json,sys; print(json.dumps(dict(line.strip().split("=",1) for line in sys.stdin)))')
session=$(api_curl -fsS -H 'content-type: application/json' -d "$login" "$BASE_URL/api/v1/auth/login" | json_field '["token"]')
unset login
admin=$(curl -fsS -H "Authorization: Bearer $session" -H 'content-type: application/json' \
  -d "$(python3 -c 'import json,secrets; print(json.dumps(dict(username="admin",password=secrets.token_hex(24))))')" \
  "$BASE_URL/api/v1/auth/change-password")
org=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"name":"Acme","slug":"acme"}' "$BASE_URL/api/v1/organizations")
repo=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","name":"e2e-api","default_branch":"main","visibility":"private"}' \
  "$BASE_URL/api/v1/repositories")
printf '%s' "$admin" | grep -q 'admin'
printf '%s' "$org" | grep -q 'acme'
printf '%s' "$repo" | grep -q 'e2e-api'
cp scripts/demo-service/Dockerfile scripts/demo-service/health.py "$demo_dir/"
cp -R scripts/demo-service/.jewel "$demo_dir/"
# Exercise bandwidth pacing on incompressible bytes and compression on the tail.
python3 -c 'import pathlib,sys,hashlib; pathlib.Path(sys.argv[1]).write_bytes(hashlib.shake_256(b"relay").digest(256*1024) + b"relay fixture\n" * 30000)' "$demo_dir/relay.txt"
git -C "$demo_dir" init -q -b main
git -C "$demo_dir" add -- Dockerfile health.py .jewel/jewel.yml relay.txt
git -C "$demo_dir" -c user.name=Demo -c user.email=demo@localhost commit -qm 'Initial health service'
git_url="$BASE_URL/git/acme/e2e-api.git"
demo_git() {
  GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.extraHeader GIT_CONFIG_VALUE_0="Authorization: Bearer $JEWEL_API_TOKEN" \
    GIT_TERMINAL_PROMPT=0 git -C "$demo_dir" "$@"
}
demo_git push -q "$git_url" main
test "$(demo_git ls-remote "$git_url" refs/heads/main | cut -f1)" = "$(git -C "$demo_dir" rev-parse HEAD)"

echo "[3/11] pin both SSH hosts and verify node RPC"
DEMO_AUTHORIZED_KEY=$(docker compose exec -T jewel cat /data/demo_ed25519.pub)
export DEMO_AUTHORIZED_KEY
docker compose build sshd-worker >/dev/null
docker compose up -d --no-build --pull never --wait sshd-worker sshd-deploy >/dev/null
register_node() {
  fingerprint=$(docker compose exec -T "sshd-$1" ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub | awk '{print $2}')
  test -n "$fingerprint"
  server=$(api_curl -fsS -H 'content-type: application/json' \
    -d '{"name":"'"$2"'","host":"sshd-'"$1"'","port":22,"user":"jewel","role":"'"$1"'","labels":["linux"],"region":"local","host_key_confirmed":true,"host_key_fingerprint":"'"$fingerprint"'"}' \
    "$BASE_URL/api/v1/servers")
  id=$(printf '%s' "$server" | json_field '["id"]')
  if ! probe=$(api_curl --fail-with-body -sS -X POST "$BASE_URL/api/v1/servers/$id/probe"); then
    echo "SSH probe $2 failed: $probe" >&2
    exit 1
  fi
  test "$(printf '%s' "$probe" | json_field '["server"]["status"]')" = ready
  test "$(printf '%s' "$probe" | json_field '["node"]["git"]')" = True
  printf '%s' "$probe" | python3 -c 'import json,sys; link=json.load(sys.stdin)["link"]; assert link["rtt_us"]>0 and link["bytes_per_second"]>0,link'
  printf '%s\n' "$id"
}
worker_id=$(register_node worker worker-a)
deploy_id=$(register_node deploy deploy-b)
test "$worker_id" != "$deploy_id"

echo "[4/11] register and bind a repository-scoped model profile"
model=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"name":"mock-model","base_url":"http://mock-llm:8080","model":"mock-agent","scope":"repository:acme/e2e-api","api_key":"demo-secret","harness":"minimal@1","adaptation_status":"unadapted"}' \
  "$BASE_URL/api/v1/models")
model_id=$(printf '%s' "$model" | json_field '["id"]')
printf '%s' "$model" | grep -q '"api_key_last4":"cret"'
if printf '%s' "$model" | grep -q 'demo-secret'; then
  echo 'model secret leaked' >&2
  exit 1
fi

repo_api="$BASE_URL/api/v1/repositories/acme/e2e-api"
curl -fsS -H "Authorization: Bearer $session" -H 'content-type: application/json' -X PUT \
  -d '{"coder":"'"$model_id"'"}' "$repo_api/models" | grep -q '"role":"coder"'
test "$(api_curl -fsS "$repo_api/models" | json_field '["items"][0]["model_id"]')" = "$model_id"

echo "[5/11] create a Task and start a persisted Run"
task=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Add health version","description":"Add a version field and tests","mode":"single","merge_policy":"human_required","max_rework":2}' \
  "$BASE_URL/api/v1/tasks")
task_id=$(printf '%s' "$task" | json_field '["id"]')
run=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/tasks/$task_id/runs")
run_id=$(printf '%s' "$run" | json_field '["id"]')
test "$(api_curl -fsS "$BASE_URL/api/v1/runs/$run_id/models" | json_field '["items"][0]["model_id"]')" = "$model_id"
bind_release() {
  curl -fsS -H "Authorization: Bearer $session" -H 'content-type: application/json' \
    -d '{"server_id":"'"$deploy_id"'"}' "$BASE_URL/api/v1/runs/$1/release" | grep -q '"phase":"bound"'
}
wait_release() {
  i=0
  while :; do
    result=$(api_curl -fsS "$BASE_URL/api/v1/runs/$1/release")
    phase=$(printf '%s' "$result" | json_field '["phase"]')
    [ "$phase" != finished ] || break
    i=$((i+1))
    if [ "$i" -ge 150 ]; then
      echo "Release stalled: $result" >&2
      api_curl -fsS "$BASE_URL/api/v1/runs/$1/events" >&2
      exit 1
    fi
    sleep 1
  done
  actual=$(api_curl -fsS "$BASE_URL/api/v1/runs/$1" | json_field '["state"]')
  if [ "$actual" != "$2" ]; then
    echo "Expected $2, got $actual" >&2
    api_curl -fsS "$BASE_URL/api/v1/runs/$1/events" >&2
    docker compose exec -T sshd-deploy cat /home/jewel/.jewel/health.log >&2 || true
    exit 1
  fi
  printf '%s\n' "$result"
}
bind_release "$run_id"
advance_to_reviewing "$run_id"

echo "[6/11] force one review rejection, rework, then approve and merge"
branch=$(api_curl -fsS -H 'content-type: application/json' -d '{"name":"agent/'"$run_id"'"}' "$repo_api/branches")
base=$(printf '%s' "$branch" | json_field '["object_id"]')
edit=$(python3 - "$run_id" "$base" <<'PY'
import json, pathlib, sys
original = pathlib.Path('scripts/demo-service/health.py').read_text()
content = original.replace('{"status": "ok"}', '{"status": "ok", "version": 1}')
assert content != original
print(json.dumps(dict(branch='agent/' + sys.argv[1], expected_head=sys.argv[2], message='Add version',
                      author_email='demo@localhost', changes=[dict(path='health.py', content=content)])))
PY
)
commit=$(api_curl -fsS -H 'content-type: application/json' -d "$edit" "$repo_api/commit")
source=$(printf '%s' "$commit" | json_field '["commit_id"]')
pr=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Add health version","source_branch":"agent/'"$run_id"'","target_branch":"main"}' \
  "$BASE_URL/api/v1/pull-requests")
pr_id=$(printf '%s' "$pr" | json_field '["id"]')
pr_api="$BASE_URL/api/v1/pull-requests/$pr_id"
review() {
  curl -fsS -H "Authorization: Bearer $session" -H 'content-type: application/json' \
    -d '{"source_oid":"'"$source"'","target_oid":"'"$base"'","decision":"'"$1"'","body":"'"$2"'"}' "$pr_api/reviews" >/dev/null
}
review request_changes 'add a version test'
code=$(api_curl -sS -o /dev/null -w '%{http_code}' -X POST "$pr_api/merge")
test "$code" = 409 || { echo "Unapproved merge: expected HTTP 409, got $code" >&2; exit 1; }
head=$(docker compose exec -T jewel git -C /data/repos/acme/e2e-api.git rev-parse refs/heads/main)
test "$head" = "$base" || { echo "Unapproved merge: expected main=$base, got $head" >&2; exit 1; }
api_curl -fsS "$BASE_URL/api/v1/runs/$run_id" | python3 -c 'import json,sys; r=json.load(sys.stdin); assert r["state"]=="Rework" and r["rework_count"]==1, r'
workflow "$run_id" advance >/dev/null
commit=$(api_curl -fsS -H 'content-type: application/json' \
  -d '{"branch":"agent/'"$run_id"'","expected_head":"'"$source"'","message":"Test version","author_email":"demo@localhost","changes":[{"path":"test_health.py","content":"from health import health\nassert health() == dict(status=\"ok\", version=1)\nprint(\"health version OK\")\n"}]}' "$repo_api/commit")
source=$(printf '%s' "$commit" | json_field '["commit_id"]')
echo 'Verify the exact PR commit on the SSH worker'
jobs=$(api_curl -fsS -H 'content-type: application/json' \
  -d '{"workflow":"name: Presubmit\njobs:\n  health:\n    steps:\n      - uses: actions/checkout@v7\n        with:\n          ref: agent/'"$run_id"'\n      - run: test $(git rev-parse HEAD) = '"$source"' && python3 test_health.py\n"}' \
  "$BASE_URL/api/v1/runs/$run_id/jobs")
wait_job() {
  job_id=$(printf '%s' "$jobs" | json_field '["items"][0]["id"]')
  job_api="$BASE_URL/api/v1/jobs/$job_id"
  i=0
  while :; do
    job=$(api_curl -fsS "$job_api")
    status=$(printf '%s' "$job" | json_field '["state"]')
    case "$status" in
      succeeded) break ;;
      queued|running) i=$((i + 1)); [ "$i" -lt 60 ] && { sleep 1; continue; } ;;
    esac
    echo "Job failed: $job" >&2
    api_curl -fsS "$job_api/logs" >&2
    exit 1
  done
  test "$(printf '%s' "$job" | json_field '["runner_server_id"]')" = "$worker_id"
}
wait_job
api_curl -fsS "$job_api/logs" | grep -q 'health version OK'
workflow "$run_id" advance >/dev/null
workflow "$run_id" advance >/dev/null
review approve 'tests now included'
# Give only a short-lived test helper NET_ADMIN, in B's private network namespace.
netem() {
  target=$(docker compose ps -q sshd-deploy)
  test -n "$target"
  docker run --rm --network "container:$target" --cap-drop ALL --cap-add NET_ADMIN \
    --entrypoint /usr/sbin/tc jewel:demo-node "$@"
}
if [ "${JEWEL_E2E_NETEM:-1}" = 1 ]; then
  netem qdisc add dev eth0 root netem delay 200ms loss 2% rate 2mbit
  netem qdisc show dev eth0
fi
# Drop the first partial and final acknowledgements on the isolated deployment node.
docker compose exec -T sshd-deploy sh -ec '
  cd /home/jewel/.jewel/bin
  mv jewel-node jewel-node.real
  cat > fault.py
  printf "%s\n" "#!/bin/sh" "exec python3 -I /home/jewel/.jewel/bin/fault.py" > jewel-node
  chmod 755 jewel-node
' < scripts/demo-relay-fault.py
merged=$(api_curl -fsS -X POST "$pr_api/merge")
printf '%s' "$merged" | grep -q 'merged'
parents=$(docker compose exec -T jewel git -C /data/repos/acme/e2e-api.git log -1 --format=%P main)
test "$parents" = "$base $source" || { echo "Expected parents $base $source, got $parents" >&2; exit 1; }
revision=$(docker compose exec -T jewel git -C /data/repos/acme/e2e-api.git rev-parse refs/heads/main)
echo "[7/11] verify post-merge SSH delivery and live HTTP health"
release=$(wait_release "$run_id" Succeeded)
docker compose exec -T sshd-deploy sh -ec 'cd /home/jewel/.jewel/bin && mv jewel-node.real jewel-node && rm fault.py'
api_curl -fsS "$BASE_URL/api/v1/runs/$run_id/events" | python3 -c 'import json,re,sys
messages = [e["message"] for e in json.load(sys.stdin)["items"]]
events = [m for m in messages if m.startswith("SSH archive ")]
sent = [json.loads(m) for m in messages if "\"relay.sending\"" in m]
assert [s["offset"] for s in sent]==[0,524288], sent
assert all(s["link"]["bytes_per_second"]<=131072 for s in sent), sent
if sys.argv[1]=="1": assert all(s["link"]["rtt_us"]>=180000 for s in sent),sent
print("Paced SSH relay:", sent)
verified = [tuple(map(int, m.groups())) for line in events if (m := re.search(r"verified (\d+)/(\d+)", line))]
total = verified[0][1]
assert verified == [(0,total),(524288,total),(total,total)] and len(events)==3, events
print("SSH relay resumed at 524288 and reused the complete archive after two lost replies OK")' "${JEWEL_E2E_NETEM:-1}"
deployment_id=$(printf '%s' "$release" | json_field '["deployment_id"]')
check_service() {
  test "$(docker compose exec -T sshd-deploy cat /home/jewel/.jewel/current)" = "$revision"
  docker compose exec -T sshd-deploy curl -fsS http://127.0.0.1:8080/healthz | python3 -c 'import json,sys; assert json.load(sys.stdin)==dict(status="ok",version=1)'
}
check_service

postsubmit=$(python3 - "$revision" "$worker_id" <<'PY'
import json, sys
workflow = '''name: Postsubmit
jobs:
  verify-merged:
    runs-on: linux
    steps:
      - uses: actions/checkout@v7
        with:
          ref: main
      - run: |
          set -eu
          test "$(git rev-parse HEAD)" = REVISION
          test -z "${GIT_CONFIG_VALUE_0:-}${JEWEL_API_TOKEN:-}"
          test ! -e dirty
          case "$PWD" in
            *-1-*/repo) touch dirty; echo retrying; exit 1 ;;
          esac
          printf 'mask-'; sleep 1; printf 'example'
          python3 test_health.py
        env:
          MASK: mask-example
'''.replace('REVISION',sys.argv[1])
print(json.dumps(dict(workflow=workflow,trust_level='postsubmit',runner_server_id=sys.argv[2])))
PY
)
jobs=$(api_curl -fsS -H 'content-type: application/json' -d "$postsubmit" "$BASE_URL/api/v1/runs/$run_id/jobs")
wait_job
test "$(printf '%s' "$job" | json_field '["attempts"]')" = 2
api_curl -fsS "$job_api/logs" | python3 -c 'import json,sys; out="".join(x["content"] for x in json.load(sys.stdin)["items"]); assert "retrying" in out and "[REDACTED]health version OK" in out and "mask-example" not in out'
docker compose exec -T sshd-worker sh -ec 'test -z "$(ls -A /home/jewel/.jewel/jobs)"'
echo 'Postsubmit private checkout, clean retry, split log masking and workspace cleanup OK'

echo "[8/11] detect a divergent Git change and send it back for rework"
conflict_task=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Conflict task","description":"conflict","max_rework":2}' \
  "$BASE_URL/api/v1/tasks")
conflict_run=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/tasks/$(printf '%s' "$conflict_task" | json_field '["id"]')/runs")
conflict_run_id=$(printf '%s' "$conflict_run" | json_field '["id"]')
advance_to_reviewing "$conflict_run_id"
# The local clone still points at the original base, before the version PR landed.
test "$(demo_git rev-parse HEAD)" = "$base"
demo_git checkout -qb "agent/$conflict_run_id"
sed -i 's/"status": "ok"/"status": "ready"/' "$demo_dir/health.py"
demo_git -c user.name=Demo -c user.email=demo@localhost commit -qm 'Parallel status change' -- health.py
demo_git push -q "$git_url" "agent/$conflict_run_id"
source=$(demo_git rev-parse HEAD)
base=$revision
pr_id=$(api_curl -fsS -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Parallel change","source_branch":"agent/'"$conflict_run_id"'","target_branch":"main"}' \
  "$BASE_URL/api/v1/pull-requests" | json_field '["id"]')
pr_api="$BASE_URL/api/v1/pull-requests/$pr_id"
review approve 'verify conflict handling on the updated base'
code=$(api_curl -sS -o "$demo_dir/conflict.json" -w '%{http_code}' -X POST "$pr_api/merge")
test "$code" = 409
python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["paths"]==["health.py"], d' < "$demo_dir/conflict.json"
test "$(api_curl -fsS "$pr_api" | json_field '["state"]')" = open
test "$(demo_git ls-remote "$git_url" refs/heads/main | cut -f1)" = "$revision"
test "$(demo_git ls-remote "$git_url" "refs/heads/agent/$conflict_run_id" | cut -f1)" = "$source"
api_curl -fsS "$BASE_URL/api/v1/runs/$conflict_run_id/events" | python3 -c '
import json,sys
events=json.load(sys.stdin)["items"]
assert [e["state"] for e in events[-2:]]==["MergeConflict","Rework"], events
d=json.loads(events[-2]["message"])
assert (d["source_oid"],d["target_oid"],d["paths"])==(sys.argv[1],sys.argv[2],["health.py"]),d
print("Git conflict on health.py: PR open, both refs unchanged, Run in Rework")' "$source" "$revision"

echo "[9/11] fail health, roll back, and create a follow-up Task"
failure_task=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Failure task","description":"rollback","max_rework":2}' \
  "$BASE_URL/api/v1/tasks")
failure_task_id=$(printf '%s' "$failure_task" | json_field '["id"]')
failure_run=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/tasks/$failure_task_id/runs")
failure_run_id=$(printf '%s' "$failure_run" | json_field '["id"]')
bind_release "$failure_run_id"
advance_to_reviewing "$failure_run_id"
base=$revision
api_curl -fsS -H 'content-type: application/json' -d '{"name":"agent/'"$failure_run_id"'"}' "$repo_api/branches" >/dev/null
broken=$(python3 - "$failure_run_id" "$base" <<'PY'
import json, pathlib, sys
content = pathlib.Path('scripts/demo-service/health.py').read_text().replace('send_response(200)', 'send_response(503)')
print(json.dumps(dict(branch='agent/' + sys.argv[1], expected_head=sys.argv[2], message='Exercise health failure',
                      author_email='demo@localhost', changes=[dict(path='health.py', content=content)])))
PY
)
source=$(api_curl -fsS -H 'content-type: application/json' -d "$broken" "$repo_api/commit" | json_field '["commit_id"]')
pr_id=$(api_curl -fsS -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Exercise rollback","source_branch":"agent/'"$failure_run_id"'","target_branch":"main"}' \
  "$BASE_URL/api/v1/pull-requests" | json_field '["id"]')
pr_api="$BASE_URL/api/v1/pull-requests/$pr_id"
review approve 'exercise rollback on the isolated target'
api_curl -fsS -X POST "$pr_api/merge" >/dev/null
failure=$(wait_release "$failure_run_id" RolledBack)
api_curl -fsS "$BASE_URL/api/v1/runs/$failure_run_id/events" | python3 -c 'import json,re,sys
messages=[e["message"] for e in json.load(sys.stdin)["items"]]
sent=[json.loads(m) for m in messages if "\"relay.sending\"" in m]
elapsed=[int(match[1]) for m in messages if (match:=re.search(r"zstd, .*?, (\d+) ms",m))]
assert len(elapsed)==len(sent)==2 and sent[0]["wire_bytes"]>300000, messages
for chunk,ms in zip(sent,elapsed):
    assert ms+1 >= chunk["wire_bytes"]*1000/131072 and ms<chunk["deadline_ms"], (chunk,ms)
    print("relay bytes, estimated ms, observed ms:",chunk["wire_bytes"], chunk["estimate_ms"],ms)'
if [ "${JEWEL_E2E_NETEM:-1}" = 1 ]; then
  netem -s qdisc show dev eth0
  netem qdisc del dev eth0 root
fi
follow_up=$(printf '%s' "$failure" | json_field '["follow_up_task_id"]')
api_curl -fsS "$BASE_URL/api/v1/tasks/$follow_up" | python3 -c 'import json,sys; d=json.loads(json.load(sys.stdin)["description"]); assert d["rollback_revision"]==sys.argv[1] and "503" in d["reason"] and d["result"]=="RolledBack", d' "$revision"
check_service
echo "HTTP 503 triggered rollback to $revision; follow-up task $follow_up"

echo "[10/11] run group mode and verify two child Runs"
group_task=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Parallel task","description":"two independent changes","mode":"group","max_rework":2}' \
  "$BASE_URL/api/v1/tasks")
group_run=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/tasks/$(printf '%s' "$group_task" | json_field '["id"]')/runs")
group_run_id=$(printf '%s' "$group_run" | json_field '["id"]')
children=$(api_curl --fail --silent "$BASE_URL/api/v1/runs/$group_run_id/children")
printf '%s' "$children" | grep -q 'planner'
printf '%s' "$children" | grep -q 'coder'

echo "[11/11] replay events, SSE, metrics, and persisted records"
api_curl --fail --silent "$BASE_URL/api/v1/runs/$run_id/events" | grep -q 'Succeeded'
api_curl --fail --silent --no-buffer --max-time 5 -H 'accept: text/event-stream' "$BASE_URL/api/v1/runs/$run_id/events/stream" | grep -q 'Succeeded'
api_curl -fsS "$BASE_URL/metrics" | python3 -c 'import sys
values=dict(s.split() for s in sys.stdin if not s.startswith("#"))
assert values["jewel_up"]=="1" and values["jewel_runs_total"]=="4", values
assert values["jewel_jobs_total"]=="2" and values["jewel_deployments_total"]=="2", values
print("Persisted activity totals:",values)'
api_curl --fail --silent "$BASE_URL/api/v1/repositories" | grep -q 'e2e-api'
api_curl --fail --silent "$BASE_URL/api/v1/deployments" | grep -q "$deployment_id"
echo "[12/16] run offline Harness pre-adaptation and persist the report"
adaptation=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/models/$model_id/adapt")
printf '%s' "$adaptation" | grep -q '"selected_harness":"jewel-native@1"'
printf '%s' "$adaptation" | grep -q '"status":"adapted"'
api_curl --fail --silent "$BASE_URL/api/v1/models/$model_id/adaptation-reports" | grep -q 'jewel-native@1'
next_run=$(api_curl -fsS -H 'content-type: application/json' -d '{}' "$BASE_URL/api/v1/tasks/$task_id/runs" | json_field '["id"]')
test "$(api_curl -fsS "$BASE_URL/api/v1/runs/$next_run/models" | json_field '["items"][0]["harness"]')" = 'jewel-native@1'
test "$(api_curl -fsS "$BASE_URL/api/v1/runs/$run_id/models" | json_field '["items"][0]["harness"]')" = 'minimal@1'
echo 'Repository binding and per-Run Harness snapshots OK'
echo "[13/16] exercise command failure, SSH disconnect, lease expiry and journal replay"
broken_revision=$(demo_git ls-remote "$git_url" refs/heads/main | cut -f1)
test "$broken_revision" != "$revision"
python3 scripts/test-deploy-recovery.py "$revision" "$broken_revision"
check_service
echo "E2E demo passed (implemented scenarios only)"
