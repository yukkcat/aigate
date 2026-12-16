# AIGate Operations & Deployment Rules

## Mandatory Zero-Drop Hot-Deploy Rule (`SO_REUSEPORT`)

- **NEVER** stop the running container (`docker stop`) before the new container is started and verified listening.
  - Stopping first causes `axum::serve(...).with_graceful_shutdown(...)` to close the listening socket immediately while draining in-flight image/video requests for up to 300 seconds, creating a multi-minute `ECONNREFUSED` (`0.0s HTTP 500`) blackout for all incoming requests.
- **ALWAYS** perform overlapping blue-green `SO_REUSEPORT` handoff (`network_mode: host`), using `scripts/zero-drop-deploy.sh` or its exact 4-step order:
  1. `docker rename <container> <container>-old` (zero interruption)
  2. `docker compose -p "<service>-slot-$(date +%s)" up -d --no-deps --no-recreate <service>` (start NEW container FIRST under a fresh Compose project name so Compose does NOT match the renamed container's project label and stop it first!)
  3. Verify the NEW container is `Running`, logged `reuseport=true`, responds on `/healthz` with the target version, and `old_running=true` (auto-rollback if not)
  4. **Only then** gracefully drain and remove the old container: `docker stop -t 300 <container>-old && docker rm -f <container>-old`

## Privacy & Release Hygiene

- Never commit private domains, IPs, tokens, or staging URLs into this repository.
- Keep all UI strings and responses clean and consistent; verify tests (`cargo test`) before pushing.
