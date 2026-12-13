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

cleanup() {
  if [ "${KEEP_JEWEL_E2E:-0}" != 1 ]; then
    docker compose down --volumes --remove-orphans >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT INT TERM

echo "[1/17] starting Jewel"
docker compose up -d --build jewel >/dev/null
echo "[2/17] waiting for health"
i=0
until api_curl --fail --silent "$BASE_URL/healthz" >/dev/null; do
  i=$((i + 1))
  [ "$i" -lt 60 ] || { echo "Jewel did not become healthy" >&2; exit 1; }
  sleep 1
done
echo "[3/17] checking readiness"
api_curl --fail --silent "$BASE_URL/readyz"
echo "[4/17] checking status API"
api_curl --fail --silent "$BASE_URL/api/v1/status"
echo "[5/17] checking metrics"
api_curl --fail --silent "$BASE_URL/metrics" | grep -q '^jewel_up 1$'
echo "[6/17] writing an audit event"
api_curl --fail --silent -X POST -H 'content-type: application/json' -d '{"event":"e2e.smoke","source":"scripts/e2e-demo.sh"}' "$BASE_URL/api/v1/audit" | grep -q 'accepted'
echo "[7/17] creating a persistent repository"
repo_response=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","name":"e2e-api","default_branch":"main","visibility":"private"}' \
  "$BASE_URL/api/v1/repositories")
printf '%s' "$repo_response" | python3 -c 'import json,sys; assert json.load(sys.stdin)["repository"]["name"] == "e2e-api"'
echo "[8/17] creating a persistent Task and Run"
task_response=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"owner":"acme","repository":"e2e-api","title":"E2E health task","description":"Exercise persistence and event replay"}' \
  "$BASE_URL/api/v1/tasks")
task_id=$(printf '%s' "$task_response" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
run_response=$(api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{}' "$BASE_URL/api/v1/tasks/$task_id/runs")
run_id=$(printf '%s' "$run_response" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
echo "[9/17] applying a validated Run transition"
api_curl --fail --silent -X POST -H 'content-type: application/json' \
  -d '{"state":"Queued","message":"e2e queued"}' "$BASE_URL/api/v1/runs/$run_id/transition" | grep -q 'Queued'
echo "[10/17] replaying Run events and checking SSE"
api_curl --fail --silent "$BASE_URL/api/v1/runs/$run_id/events" | grep -q 'e2e queued'
api_curl --fail --silent -H 'accept: text/event-stream' "$BASE_URL/api/v1/runs/$run_id/events/stream" | grep -q 'Queued'
echo "[11/17] checking Git Smart HTTP discovery"
api_curl --fail --silent "$BASE_URL/git/acme/e2e-api.git/info/refs?service=git-upload-pack" | grep -q 'service=git-upload-pack'
echo "[12/17] checking embedded dashboard"
api_curl --fail --silent "$BASE_URL/" | grep -q 'Jewel'
echo "[13/17] checking embedded assets"
api_curl --fail --silent "$BASE_URL/assets/app.css" | grep -q -- '--brand'
echo "[14/17] checking container health"
docker compose ps --status running jewel | grep -q jewel
echo "[15/17] checking service logs"
docker compose logs --no-color jewel | grep -q 'Jewel HTTP server started'
echo "[16/17] checking persisted records"
api_curl --fail --silent "$BASE_URL/api/v1/repositories" | grep -q 'e2e-api'
api_curl --fail --silent "$BASE_URL/api/v1/runs" | grep -q "$run_id"
echo "[17/17] smoke E2E passed"
