#!/usr/bin/env sh
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
BASE_URL=${JEWEL_E2E_URL:-http://127.0.0.1:${JEWEL_HTTP_BIND:-3000}}

cleanup() {
  if [ "${KEEP_JEWEL_E2E:-0}" != 1 ]; then
    docker compose down --volumes --remove-orphans >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT INT TERM

echo "[1/11] starting Jewel"
docker compose up -d --build jewel >/dev/null
echo "[2/11] waiting for health"
i=0
until curl --fail --silent "$BASE_URL/healthz" >/dev/null; do
  i=$((i + 1))
  [ "$i" -lt 60 ] || { echo "Jewel did not become healthy" >&2; exit 1; }
  sleep 1
done
echo "[3/11] checking readiness"
curl --fail --silent "$BASE_URL/readyz"
echo "[4/11] checking status API"
curl --fail --silent "$BASE_URL/api/v1/status"
echo "[5/11] checking metrics"
curl --fail --silent "$BASE_URL/metrics" | grep -q '^jewel_up 1$'
echo "[6/11] writing an audit event"
curl --fail --silent -X POST -H 'content-type: application/json' -d '{"event":"e2e.smoke","source":"scripts/e2e-demo.sh"}' "$BASE_URL/api/v1/audit" | grep -q 'accepted'
echo "[7/11] checking embedded dashboard"
curl --fail --silent "$BASE_URL/" | grep -q 'Jewel'
echo "[8/11] checking embedded assets"
curl --fail --silent "$BASE_URL/assets/app.css" | grep -q -- '--brand'
echo "[9/11] checking container health"
docker compose ps --status running jewel | grep -q jewel
echo "[10/11] checking service logs"
docker compose logs --no-color jewel | grep -q 'Jewel HTTP server started'
echo "[11/11] smoke E2E passed"
