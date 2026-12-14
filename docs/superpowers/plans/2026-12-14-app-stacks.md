# App Stacks 2.0 Implementation Plan

**Spec:** [2026-12-14-app-stacks-design.md](../specs/2026-12-14-app-stacks-design.md)  
**Target Release:** v2.0.0

## Tasks

1. **Migration & Protocol (`migrations/0011_project_stacks.sql`, `crates/rustops-protocol`)**
   - Add `0011_project_stacks.sql` (`project_stacks`, `stack_secrets`, `projects.{stack_id, deploy_order, active_env_fingerprint}`).
   - Add `STACK_NETWORK_PREFIX`, `validate_stack_slug`, `stack_network_name`, `validate_stack_network_name` in `manifest.rs` with unit tests.
   - Extend `AgentOperation::StageRelease` (`stack_network`, `stack_alias`, `shared_network_expose_alias`) and add `AgentOperation::ProjectLifecycle` and `AgentOperation::RemoveStackNetwork` in `rpc.rs`.

2. **Privileged Agent (`crates/rustops-agent`)**
   - Generalize bridge creation in `infra/mod.rs` (`ensure_stack_network`, `remove_stack_network`).
   - Extend `deploy/mod.rs` Compose generators & runtime override for dual-network attachment (`rustops-stack-<slug>` + optional aliasless `rustops-shared` DB leg), ensure stack network in `activate_release`, and add `execute_project_lifecycle`.
   - Wire new RPC operations in `server.rs` and `crates/rustops-server/src/agent_client.rs` (including `FakeAgentClient` support for tests).
   - Add unit tests for Compose dual-network generation & lifecycle argument safety.

3. **Server DB & Reference Variable Engine (TDD) (`crates/rustops-server`)**
   - Implement `db/stacks.rs` (`StackRepo`) and update `db/services.rs` (`ProjectRecord`, `NewProject`, `UpdateProject`, `find_shared_alias_conflict`, `set_active_env_fingerprint`).
   - Write TDD unit tests first, then implement `deploy/env_resolver.rs`: precedence merge, `${{shared.*}}`, `${{alias.INTERNAL_URL|HOST|PORT|HOSTPORT|PUBLIC_URL|SECRET}}`, same-stack boundary, blocked `GIT_TOKEN`/`WEBHOOK_SECRET`, cycle/depth-1 safety, topology edge extraction, and SHA-256 `env_fingerprint`.
   - Add `remote_head_sha` in `deploy/git.rs` reusing secure `GIT_CONFIG_*` auth.

4. **Deploy Pipeline, Stack Orchestrator & HTTP API (`crates/rustops-server`)**
   - Integrate `env_resolver`, dual-network attachment, stack/global alias conflict checks, and `active_env_fingerprint` persistence into `jobs/deploy.rs`.
   - Implement `jobs/stack_deploy.rs` sequential smart/force orchestrator with fail-fast healthcheck gating & live SSE step updates; wire `"stack_deploy"` in `jobs/mod.rs`.
   - Implement `api/stacks.rs` (CRUD, member assignment/reordering, stack secrets, stack deploy/start/stop/restart) and project lifecycle + env-references endpoints; wire in `api/mod.rs`.
   - Add end-to-end integration tests in `crates/rustops-server/tests/stacks_tests.rs`.

5. **Frontend UI (`web/src/`)**
   - Add Stack & Project Lifecycle API types/clients in `web/src/lib/api.ts`.
   - Build `web/src/lib/StackCard.svelte` and `web/src/lib/StackModals.svelte` with `emil-design-eng` craft and worst-case layout safety.
   - Integrate `Grouped / All` view, `+ New Stack`, project Start/Stop/Restart controls, `Database & Services` tab rename, inherited stack vars, 1-click `${{...}}` reference chips, and `stale_env` drift banners in `web/src/routes/Projects.svelte`.

6. **Verification & Local Commit**
   - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm run check`, `npm run build`.
   - Verify compile-time privilege boundary (`cargo tree`).
   - Run live UI verification (boot local server, test full create stack → assign projects → shared env & `${{...}}` ref chips → start/stop/restart → deploy stack → worst-case long names/empty states via `browser` subagent).
   - Commit locally on `main` (without pushing).
