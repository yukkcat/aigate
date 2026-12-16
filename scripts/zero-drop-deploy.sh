#!/usr/bin/env bash
# Zero-drop overlapping SO_REUSEPORT hot-deploy for AIGate (network_mode: host).
# Rule: NEVER stop the old container before the new container is up and verified listening.
#
# Usage:
#   CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.16.7 EXPECTED_VERSION=0.16.7 ./scripts/zero-drop-deploy.sh

set -euo pipefail

CONTAINER_NAME="${CONTAINER_NAME:-aigate}"
SERVICE_NAME="${SERVICE_NAME:-aigate}"
HEALTH_PORT="${HEALTH_PORT:-18787}"
DRAIN_TIMEOUT="${DRAIN_TIMEOUT:-300}"
EXPECTED_VERSION="${EXPECTED_VERSION:-}"
export AIGATE_IMAGE_TAG="${AIGATE_IMAGE_TAG:-latest}"
TS="$(date +%s)"
OLD_NAME="${CONTAINER_NAME}-old-${TS}"
NEW_PROJECT="${COMPOSE_HANDOVER_PROJECT:-${SERVICE_NAME}-slot-${TS}}"

extract_json_field() {
  local json="$1"
  local field="$2"
  printf '%s' "${json}" | sed -n "s/.*\"${field}\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" | head -n 1
}

OLD_INSTANCE_ID=""
had_old=0
if docker ps -a --format '{{.Names}}' | grep -Fxq "${CONTAINER_NAME}"; then
  net_mode="$(docker inspect -f '{{.HostConfig.NetworkMode}}' "${CONTAINER_NAME}" 2>/dev/null || true)"
  if [ "${net_mode}" != "host" ]; then
    echo "ERROR: ${CONTAINER_NAME} uses NetworkMode='${net_mode}' (requires 'host' for SO_REUSEPORT zero-drop handoff)." >&2
    exit 1
  fi
  old_health_json="$(curl -fsS --max-time 2 "http://127.0.0.1:${HEALTH_PORT}/healthz" 2>/dev/null || true)"
  OLD_INSTANCE_ID="$(extract_json_field "${old_health_json}" "instanceId")"
  had_old=1
  echo "[1/4] Renaming live container ${CONTAINER_NAME} -> ${OLD_NAME} (zero interruption)..."
  docker rename "${CONTAINER_NAME}" "${OLD_NAME}"
fi

rollback() {
  echo "ERROR: New container failed health verification; rolling back to ${OLD_NAME}..." >&2
  docker rm -f "${CONTAINER_NAME}" >/dev/null 2>&1 || true
  if [ "${had_old}" -eq 1 ]; then
    docker rename "${OLD_NAME}" "${CONTAINER_NAME}" || true
  fi
  exit 1
}

# CRITICAL: Use a fresh Compose project name (-p) so docker compose does NOT
# match the renamed old container's com.docker.compose.project label and stop it first!
echo "[2/4] Starting new ${SERVICE_NAME} container (${NEW_PROJECT}, tag=${AIGATE_IMAGE_TAG}) alongside ${OLD_NAME} (SO_REUSEPORT)..."
if ! docker compose -p "${NEW_PROJECT}" up -d --no-deps --no-recreate "${SERVICE_NAME}"; then
  rollback
fi

echo "[3/4] Verifying new container ${CONTAINER_NAME} is running and listening on :${HEALTH_PORT}..."
ready=0
for _ in $(seq 1 30); do
  running="$(docker inspect -f '{{.State.Running}}' "${CONTAINER_NAME}" 2>/dev/null || echo false)"
  if [ "${running}" = "true" ] && docker logs "${CONTAINER_NAME}" 2>&1 | grep -q "reuseport=true"; then
    # Probe multiple times because SO_REUSEPORT temporarily shares traffic across old & new until old drains
    for _p in $(seq 1 16); do
      hz="$(curl -fsS --max-time 2 "http://127.0.0.1:${HEALTH_PORT}/healthz" 2>/dev/null || true)"
      if ! printf '%s' "${hz}" | grep -q '"ok"[[:space:]]*:[[:space:]]*true'; then
        continue
      fi
      hv="$(extract_json_field "${hz}" "version")"
      hid="$(extract_json_field "${hz}" "instanceId")"
      if [ -n "${OLD_INSTANCE_ID}" ] && [ -n "${hid}" ] && [ "${hid}" = "${OLD_INSTANCE_ID}" ]; then
        continue
      fi
      if [ -n "${EXPECTED_VERSION}" ] && [ "${hv}" != "${EXPECTED_VERSION}" ]; then
        continue
      fi
      if [ -n "${hv}" ]; then
        ready=1
        break 2
      fi
    done
  fi
  sleep 1
done

if [ "${ready}" -ne 1 ]; then
  docker logs --tail 40 "${CONTAINER_NAME}" || true
  rollback
fi

if [ "${had_old}" -eq 1 ]; then
  old_still_running="$(docker inspect -f '{{.State.Running}}' "${OLD_NAME}" 2>/dev/null || echo false)"
  if [ "${old_still_running}" != "true" ]; then
    echo "WARNING: Old container ${OLD_NAME} was already not running before drain (old_running=${old_still_running})." >&2
  fi
  echo "[4/4] Overlap verified (old_running=${old_still_running}, new_running=true). Draining ${OLD_NAME} (up to ${DRAIN_TIMEOUT}s)..."
  docker stop -t "${DRAIN_TIMEOUT}" "${OLD_NAME}" || true
  docker rm -f "${OLD_NAME}" >/dev/null 2>&1 || true
else
  echo "[4/4] Fresh start complete."
fi

echo "ZERO_DROP_DEPLOY_OK"
curl -fsS "http://127.0.0.1:${HEALTH_PORT}/healthz"
echo ""
