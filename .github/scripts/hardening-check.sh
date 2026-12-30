#!/usr/bin/env bash
set -euo pipefail

IMAGE="${1:-enterprise-coin-flip:ci}"
MAX_SIZE_MB="${MAX_IMAGE_SIZE_MB:-200}"

echo "==> Inspecting container hardening for ${IMAGE}"

# 1. Verify non-root runtime user (UID 10001)
UID_OUT="$(docker run --rm --entrypoint /usr/bin/id "${IMAGE}" -u)"
if [[ "${UID_OUT}" != "10001" ]]; then
  echo "FAIL: expected container UID 10001, got '${UID_OUT}'" >&2
  exit 1
fi
echo "PASS: container runs as non-root UID ${UID_OUT}"

# 2. Verify zero OpenSSL / libssl / libcrypto dynamic linkage
LDD_OUT="$(docker run --rm --entrypoint /usr/bin/ldd "${IMAGE}" /usr/local/bin/enterprise-coin-flip)"
echo "${LDD_OUT}"
if echo "${LDD_OUT}" | grep -Eqi 'libssl|libcrypto'; then
  echo "FAIL: OpenSSL linkage detected in binary!" >&2
  exit 1
fi
echo "PASS: zero libssl/libcrypto dynamic linkage (pure-Rust crypto & rustls)"

# 3. Verify image size budget
SIZE_BYTES="$(docker image inspect "${IMAGE}" --format='{{.Size}}')"
SIZE_MB="$(( SIZE_BYTES / 1024 / 1024 ))"
echo "INFO: image size is ${SIZE_MB} MB (budget: <= ${MAX_SIZE_MB} MB)"
if (( SIZE_MB > MAX_SIZE_MB )); then
  echo "FAIL: image size ${SIZE_MB} MB exceeds budget of ${MAX_SIZE_MB} MB" >&2
  exit 1
fi
echo "PASS: image size within budget (${SIZE_MB} MB <= ${MAX_SIZE_MB} MB)"
