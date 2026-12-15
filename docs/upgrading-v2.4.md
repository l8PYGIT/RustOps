# Upgrading to RustOps v2.4

RustOps v2.4 is designed as an **in-place, zero-breaking-change upgrade** from v2.1–v2.3. All existing projects, encrypted secrets, App Stacks, Compose files, Cron Jobs, and PostgreSQL/SQLite volumes continue operating without modification.

---

## Pre-Upgrade Checklist

1. **Create an online SQLite backup first:**
   ```bash
   rustops backup create --label pre-v2.4
   rustops backup verify <backup_id>
   ```
2. **Verify no deployments are actively running:**
   ```bash
   rustops jobs list
   ```
3. **Inspect `/etc/rustops/policy.toml`:** No policy breaking changes are required; existing allow-lists remain valid.

---

## Database Migrations (`0015`–`0017`)

When `rustops-server` starts, SQLx automatically applies three additive, backwards-compatible WAL migrations inside transactions:

| Migration | Tables Added | Impact on Existing Data |
| :--- | :--- | :--- |
| `0015_redis_and_storage.sql` | `project_redis_configs` | Additive only (`ON DELETE CASCADE` on `projects`). |
| `0016_ci_deploy_reliability.sql` | `project_deploy_policies`, `deployment_metadata`, `ci_webhook_runs` | Additive only; existing `deployments` rows remain untouched. |
| `0017_health_metrics_alerts.sql` | `service_health_policies`, `recovery_history`, `metrics_samples`, `notification_channels`, `alert_events`, `topology_links` | Additive only; bounded retention pruning keeps `metrics_samples` compact on small VPS disks. |

> No existing columns in `projects`, `deployments`, `stacks`, or `services` are dropped or altered.

---

## Upgrade Steps (Source Build / Binary Replacement)

```bash
# 1. Build frontend & release binaries
pnpm --dir web install --frozen-lockfile
pnpm --dir web check && pnpm --dir web build
cargo build --release --workspace

# 2. Restart agent first (protocol v1 is strictly additive and backwards-compatible)
sudo install -m 0755 target/release/rustops-agent /usr/local/bin/rustops-agent
sudo install -m 0755 target/release/rustops-server /usr/local/bin/rustops-server
sudo install -m 0755 target/release/rustops /usr/local/bin/rustops
sudo systemctl restart rustops-agent.service
sudo systemctl restart rustops.service

# 3. Verify health & RPC compatibility
rustops status
rustops doctor
```

---

## Upgrading Existing Compose Projects (e.g. `selfl8py-userbot`)

No repository edits or extra environment variables are required:
- Open **Project → Runtime Services** to immediately view all Compose services (e.g. `selfl8-server` and private Unix-socket Redis `cache`) and restart any service independently (`--no-deps`).
- Existing repository Redis services are automatically recognized; RustOps will **not** provision a duplicate Redis container.
- Sidecars such as `cache` are no longer attached to `rustops-shared` or `rustops-stack-*` during redeployment—only the primary service (and explicitly linked consumers) join stack/shared networks.
- If you run a Telegram polling bot, enable **Single-Instance Polling Guard** under **Project → Git & Webhook → CI/CD Policy** to prevent overlapping polling instances during deployments.

---

## Rollback Procedure

Because migrations `0015`–`0017` are strictly additive, reverting to the v2.3.1 binaries only requires reinstalling the v2.3.1 binaries and restarting `rustops-agent` and `rustops` (or restoring the pre-v2.4 SQLite snapshot if desired). Persistent PostgreSQL, SQLite, Redis, and application Docker volumes are never deleted during upgrade or rollback.
