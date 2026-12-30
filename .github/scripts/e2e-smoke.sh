#!/usr/bin/env bash
set -euo pipefail

IMAGE="${1:-enterprise-coin-flip:ci}"
PG_IMAGE="${POSTGRES_IMAGE:-public.ecr.aws/docker/library/postgres:16}"
NET_NAME="ecf-e2e-net-$$"
PG_NAME="ecf-e2e-pg-$$"
APP_NAME="ecf-e2e-app-$$"
HOST_PORT="${E2E_HOST_PORT:-18080}"
BASE_URL="http://127.0.0.1:${HOST_PORT}"

cleanup() {
  local rc=$?
  if [[ $rc -ne 0 ]]; then
    echo "--- App container logs ---" >&2
    docker logs "${APP_NAME}" 2>&1 || true
  fi
  docker rm -f "${APP_NAME}" "${PG_NAME}" >/dev/null 2>&1 || true
  docker network rm "${NET_NAME}" >/dev/null 2>&1 || true
}
trap cleanup EXIT

echo "==> Starting isolated E2E stack (${IMAGE} + ${PG_IMAGE})"
docker network create "${NET_NAME}" >/dev/null

docker run -d \
  --name "${PG_NAME}" \
  --network "${NET_NAME}" \
  --network-alias postgres \
  -e POSTGRES_USER=admin \
  -e POSTGRES_PASSWORD=password \
  -e POSTGRES_DB=coinflip \
  "${PG_IMAGE}" >/dev/null

echo "==> Waiting for PostgreSQL..."
for i in $(seq 1 30); do
  if docker exec "${PG_NAME}" pg_isready -U admin -d coinflip >/dev/null 2>&1; then
    break
  fi
  if [[ "$i" -eq 30 ]]; then
    echo "FAIL: Postgres did not become ready in time" >&2
    exit 1
  fi
  sleep 1
done

docker run -d \
  --name "${APP_NAME}" \
  --network "${NET_NAME}" \
  -p "127.0.0.1:${HOST_PORT}:8080" \
  -e DATABASE_URL="postgresql://admin:password@postgres:5432/coinflip?sslmode=disable" \
  "${IMAGE}" >/dev/null

echo "==> Waiting for app /readyz at ${BASE_URL}/readyz..."
for i in $(seq 1 30); do
  if curl -fsS "${BASE_URL}/readyz" >/dev/null 2>&1; then
    break
  fi
  if [[ "$i" -eq 30 ]]; then
    echo "FAIL: App did not become ready in time" >&2
    exit 1
  fi
  sleep 1
done

echo "==> Checking /healthz, /readyz, /.well-known/jwks.json"
curl -fsS "${BASE_URL}/healthz" >/dev/null
curl -fsS "${BASE_URL}/readyz" >/dev/null
curl -fsS "${BASE_URL}/.well-known/jwks.json" | python3 -c "
import json, sys
data = json.load(sys.stdin)
assert len(data.get('keys', [])) >= 2, f'expected >=2 JWKs, got {data}'
"

echo "==> Checking /meta/compliance-matrix & X-Memory-Safety header"
HEADERS_FILE="$(mktemp)"
MATRIX_BODY="$(curl -fsS -D "${HEADERS_FILE}" "${BASE_URL}/meta/compliance-matrix")"
grep -qi "^x-memory-safety:.*forbid(unsafe_code)" "${HEADERS_FILE}"
rm -f "${HEADERS_FILE}"
echo "${MATRIX_BODY}" | python3 -c "
import json, sys
data = json.load(sys.stdin)
assert data['memory_safety'] == '#![forbid(unsafe_code)]', data
assert data['total_audited_endpoints'] >= 5, data
"

echo "==> Minting OIDC token at /oauth2/token"
TOKEN="$(curl -fsS -X POST "${BASE_URL}/oauth2/token" \
  -H "Content-Type: application/json" \
  -d '{"persona":"executive"}' | python3 -c "
import json, sys
data = json.load(sys.stdin)
assert data['alg'] == 'EdDSA', data
print(data['access_token'])
")"

echo "==> Executing authenticated /flip with commit-reveal nonce"
FLIP_JSON="$(curl -fsS -X POST "${BASE_URL}/flip" \
  -H "Authorization: Bearer ${TOKEN}" \
  -H "X-Client-Nonce: ci-e2e-nonce-42")"

RECEIPT="$(echo "${FLIP_JSON}" | python3 -c "
import json, sys
data = json.load(sys.stdin)
assert data['result'] in ('HEADS', 'TAILS'), data
receipt = data.get('receipt')
token = receipt['token'] if isinstance(receipt, dict) else receipt
assert token, f'missing receipt token: {data}'
print(token)
")"

echo "==> Verifying signed JWS receipt against ledger at /verify-receipt"
VERIFY_PAYLOAD="$(python3 -c "import json, sys; print(json.dumps({'receipt': sys.argv[1], 'check_ledger': True}))" "${RECEIPT}")"
curl -fsS -X POST "${BASE_URL}/verify-receipt" \
  -H "Content-Type: application/json" \
  -d "${VERIFY_PAYLOAD}" | python3 -c "
import json, sys
data = json.load(sys.stdin)
assert data['valid'] is True, data
assert data['signature_verified'] is True, data
assert data['ledger_anchored'] is True, data
"

echo "==> Verifying SHA-256 hash-chained ledger at /ledger/verify"
curl -fsS "${BASE_URL}/ledger/verify" | python3 -c "
import json, sys
data = json.load(sys.stdin)
assert data['status'] == 'VERIFIED', data
assert data['ledger']['valid'] is True, data
assert data['iam_audit_log']['valid'] is True, data
"

echo "==> Verifying unauthenticated /flip is rejected with 401"
UNAUTH_STATUS="$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/flip")"
if [[ "${UNAUTH_STATUS}" != "401" ]]; then
  echo "FAIL: expected 401 for unauthenticated /flip, got ${UNAUTH_STATUS}" >&2
  exit 1
fi

echo "==> Verifying tampered JWS receipt is rejected at /verify-receipt"
TAMPERED_STATUS="$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/verify-receipt" \
  -H "Content-Type: application/json" \
  -d '{"receipt":"eyJhbGciOiJFZERTQSJ9.e30.AAAA","check_ledger":false}')"
if [[ "${TAMPERED_STATUS}" != "400" ]]; then
  echo "FAIL: expected 400 for tampered receipt, got ${TAMPERED_STATUS}" >&2
  exit 1
fi

echo "==> Verifying RS256 token issuance & /flip/batch acceptance"
RS256_TOKEN="$(curl -fsS -X POST "${BASE_URL}/oauth2/token" \
  -H "Content-Type: application/json" \
  -d '{"persona":"executive","alg":"RS256"}' | python3 -c "
import json, sys
data = json.load(sys.stdin)
assert data['alg'] == 'RS256', data
print(data['access_token'])
")"
BATCH_STATUS="$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/flip/batch" \
  -H "Authorization: Bearer ${RS256_TOKEN}" \
  -H "Content-Type: application/json" \
  -d '{"count":3}')"
if [[ "${BATCH_STATUS}" != "202" ]]; then
  echo "FAIL: expected 202 for /flip/batch, got ${BATCH_STATUS}" >&2
  exit 1
fi

echo "==> Verifying SCIM 2.0 CRUD lifecycle & /governance/access-review"
SCIM_TOKEN="${SCIM_BEARER_TOKEN:-okta-scim-secret-token-2026}"
SCIM_USER_ID="$(curl -fsS -X POST "${BASE_URL}/scim/v2/Users" \
  -H "Authorization: Bearer ${SCIM_TOKEN}" \
  -H "Content-Type: application/json" \
  -d '{"schemas":["urn:ietf:params:scim:schemas:core:2.0:User"],"userName":"e2e.scim.user","active":true}' | python3 -c "
import json, sys
data = json.load(sys.stdin)
assert data['id'], data
print(data['id'])
")"
curl -fsS "${BASE_URL}/scim/v2/Users/${SCIM_USER_ID}" \
  -H "Authorization: Bearer ${SCIM_TOKEN}" >/dev/null
curl -fsS -X PATCH "${BASE_URL}/scim/v2/Users/${SCIM_USER_ID}" \
  -H "Authorization: Bearer ${SCIM_TOKEN}" \
  -H "Content-Type: application/json" \
  -d '{"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"replace","path":"department","value":"E2E QA"}]}' >/dev/null
DEL_STATUS="$(curl -sS -o /dev/null -w "%{http_code}" -X DELETE "${BASE_URL}/scim/v2/Users/${SCIM_USER_ID}" \
  -H "Authorization: Bearer ${SCIM_TOKEN}")"
if [[ "${DEL_STATUS}" != "204" ]]; then
  echo "FAIL: expected 204 for SCIM DELETE, got ${DEL_STATUS}" >&2
  exit 1
fi
curl -fsS "${BASE_URL}/governance/access-review" \
  -H "Authorization: Bearer ${SCIM_TOKEN}" >/dev/null

echo "==> Verifying Prometheus /metrics telemetry counters"
METRICS_BODY="$(curl -fsS "${BASE_URL}/metrics")"
echo "${METRICS_BODY}" | grep -q "flip_requests_total"
echo "${METRICS_BODY}" | grep -q "quantum_receipts_issued_total"
echo "${METRICS_BODY}" | grep -q "ledger_integrity_checks_total"

echo "PASS: Full-stack containerized E2E smoke test succeeded!"
