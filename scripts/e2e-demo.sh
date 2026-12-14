#!/usr/bin/env sh
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
BASE_URL=${JEWEL_E2E_URL:-http://127.0.0.1:3000}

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
  api_curl --fail --silent -X POST -H 'content-type: application/json' \
    -d "$workflow_body" "$BASE_URL/api/v1/runs/$workflow_run_id/workflow"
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

echo "[2/11] create administrator, organization, and repository"
admin=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"username":"admin","display_name":"Jewel Admin","kind":"human"}' \
  "$BASE_URL/api/v1/users")
org=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"name":"Acme","slug":"acme"}' "$BASE_URL/api/v1/organizations")
repo=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","name":"e2e-api","default_branch":"main","visibility":"private"}' \
  "$BASE_URL/api/v1/repositories")
printf '%s' "$admin" | grep -q 'admin'
printf '%s' "$org" | grep -q 'acme'
printf '%s' "$repo" | grep -q 'e2e-api'

echo "[3/11] register worker and deployment servers"
worker=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"name":"worker-a","host":"sshd-worker","port":22,"user":"jewel","role":"worker","region":"local","host_key_confirmed":true}' \
  "$BASE_URL/api/v1/servers")
deploy=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"name":"deploy-b","host":"sshd-deploy","port":22,"user":"jewel","role":"deploy","region":"local","host_key_confirmed":true}' \
  "$BASE_URL/api/v1/servers")
worker_id=$(printf '%s' "$worker" | json_field '["id"]')
deploy_id=$(printf '%s' "$deploy" | json_field '["id"]')
printf '%s' "$worker" | grep -q 'ready'
printf '%s' "$deploy" | grep -q 'ready'

echo "[4/11] bind a model profile without persisting its secret"
model=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"name":"mock-model","base_url":"http://mock-llm:8080","model":"mock-agent","api_key":"demo-secret","harness":"jewel-native@1","adaptation_status":"unadapted"}' \
  "$BASE_URL/api/v1/models")
model_id=$(printf '%s' "$model" | json_field '["id"]')
printf '%s' "$model" | grep -q '"api_key_last4":"cret"'
if printf '%s' "$model" | grep -q 'demo-secret'; then
  echo 'model secret leaked' >&2
  exit 1
fi

echo "[5/11] create a Task and start a persisted Run"
task=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Add health version","description":"Add a version field and tests","mode":"single","merge_policy":"human_required","max_rework":2}' \
  "$BASE_URL/api/v1/tasks")
task_id=$(printf '%s' "$task" | json_field '["id"]')
run=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/tasks/$task_id/runs")
run_id=$(printf '%s' "$run" | json_field '["id"]')
advance_to_reviewing "$run_id"

echo "[6/11] force one review rejection, rework, then approve and merge"
pr=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Add health version","source_branch":"agent/'"$run_id"'","target_branch":"main"}' \
  "$BASE_URL/api/v1/pull-requests")
pr_id=$(printf '%s' "$pr" | json_field '["id"]')
workflow "$run_id" request-changes >/dev/null
workflow "$run_id" advance >/dev/null
workflow "$run_id" advance >/dev/null
workflow "$run_id" advance >/dev/null
api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"reviewer":"reviewer","decision":"approve","body":"tests now included"}' \
  "$BASE_URL/api/v1/pull-requests/$pr_id/reviews" >/dev/null
workflow "$run_id" approve >/dev/null
workflow "$run_id" advance ',"human_approved":true' >/dev/null
workflow "$run_id" advance >/dev/null
merged=$(api_curl --fail --silent -X POST "$BASE_URL/api/v1/pull-requests/$pr_id/merge")
printf '%s' "$merged" | grep -q 'merged'

echo "[7/11] deploy the merged revision and verify health"
deployment=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"run_id":"'"$run_id"'","server_id":"'"$deploy_id"'","revision":"'"$run_id"'","health":"healthy","rollback_revision":"previous"}' \
  "$BASE_URL/api/v1/deployments")
deployment_id=$(printf '%s' "$deployment" | json_field '["id"]')
workflow "$run_id" advance >/dev/null
workflow "$run_id" advance >/dev/null
workflow "$run_id" advance ',"healthy":true' | grep -q 'Succeeded'
api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"state":"succeeded"}' "$BASE_URL/api/v1/deployments/$deployment_id/state" | grep -q 'succeeded'

echo "[8/11] detect and resolve a merge conflict"
conflict_task=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Conflict task","description":"conflict","max_rework":2}' \
  "$BASE_URL/api/v1/tasks")
conflict_run=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/tasks/$(printf '%s' "$conflict_task" | json_field '["id"]')/runs")
conflict_run_id=$(printf '%s' "$conflict_run" | json_field '["id"]')
advance_to_reviewing "$conflict_run_id"
workflow "$conflict_run_id" conflict | grep -q 'MergeConflict'
workflow "$conflict_run_id" resolve-conflict | grep -q 'Rework'

echo "[9/11] fail health, roll back, and create a follow-up Task"
failure_task=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"Failure task","description":"rollback","max_rework":2}' \
  "$BASE_URL/api/v1/tasks")
failure_task_id=$(printf '%s' "$failure_task" | json_field '["id"]')
failure_run=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/tasks/$failure_task_id/runs")
failure_run_id=$(printf '%s' "$failure_run" | json_field '["id"]')
advance_to_reviewing "$failure_run_id"
workflow "$failure_run_id" approve >/dev/null
workflow "$failure_run_id" advance ',"human_approved":true' >/dev/null
workflow "$failure_run_id" advance >/dev/null
workflow "$failure_run_id" advance >/dev/null
workflow "$failure_run_id" advance >/dev/null
workflow "$failure_run_id" advance >/dev/null
workflow "$failure_run_id" advance >/dev/null
workflow "$failure_run_id" advance | grep -q 'follow_up_task'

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
api_curl --fail --silent -H 'accept: text/event-stream' "$BASE_URL/api/v1/runs/$run_id/events/stream" | grep -q 'Succeeded'
api_curl --fail --silent "$BASE_URL/metrics" | grep -q '^jewel_up 1$'
api_curl --fail --silent "$BASE_URL/api/v1/repositories" | grep -q 'e2e-api'
api_curl --fail --silent "$BASE_URL/api/v1/deployments" | grep -q "$deployment_id"
echo "[12/16] run offline Harness pre-adaptation and persist the report"
adaptation=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/models/$model_id/adapt")
printf '%s' "$adaptation" | grep -q '"selected_harness":"jewel-native@1"'
printf '%s' "$adaptation" | grep -q '"status":"adapted"'
api_curl --fail --silent "$BASE_URL/api/v1/models/$model_id/adaptation-reports" | grep -q 'jewel-native@1'
echo "E2E demo passed"
