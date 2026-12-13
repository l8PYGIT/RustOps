use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{TimeDelta, Utc};
use rustops_protocol::{
    AgentResponse, HostInfoSnapshot, JobState, RpcError, RpcErrorCode, RpcRequestEnvelope,
};
use rustops_server::agent_client::{AgentClient, FakeAgentClient};
use rustops_server::db::{AuditRepo, DbPools, HostRepo, JobRepo, NewJob, format_utc};
use rustops_server::events::{
    EVENT_AUDIT_CREATED, EVENT_HOST_METRICS, EVENT_JOB_UPDATED, EventBus, ServerEvent,
};
use rustops_server::jobs::JobRunner;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

async fn setup_db() -> (TempDir, DbPools) {
    let dir = TempDir::new().expect("create tempdir");
    let db_path = dir.path().join("jobs-test.db");
    let pools = DbPools::connect(&db_path).await.expect("connect DbPools");
    (dir, pools)
}

async fn collect_events(rx: &mut broadcast::Receiver<ServerEvent>) -> Vec<ServerEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

#[tokio::test]
async fn startup_reconciliation_recovers_expired_leased_and_running_jobs() {
    let (_dir, pools) = setup_db().await;
    let fake_agent = Arc::new(FakeAgentClient::new());
    let events = EventBus::new();
    let mut rx = events.subscribe();

    let runner = JobRunner::new(pools.clone(), fake_agent, events).with_lease_owner("boot-current");

    let past = format_utc(Utc::now() - TimeDelta::seconds(60));
    let future = format_utc(Utc::now() + TimeDelta::seconds(120));

    // 1. Expired `running` system.check (attempts=1 < max_attempts=3) -> re-queued.
    let expired_check = JobRepo::enqueue(&pools.writer, NewJob::new("system.check", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "boot-current", 30)
        .await
        .unwrap()
        .unwrap();
    JobRepo::mark_running(&pools.writer, &expired_check.id, "boot-current", 30)
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET lease_expires_at = ? WHERE id = ?")
        .bind(&past)
        .bind(&expired_check.id)
        .execute(&pools.writer)
        .await
        .unwrap();

    // 2. Dead-owner non-expired `leased` system.check -> re-queued immediately.
    let dead_owner_check = JobRepo::enqueue(&pools.writer, NewJob::new("system.check", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "boot-dead", 120)
        .await
        .unwrap()
        .unwrap();

    // 3. Expired `running` unknown/mutating job -> failed.
    let expired_mutating = JobRepo::enqueue(&pools.writer, NewJob::new("deploy.apply", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "boot-dead", 30)
        .await
        .unwrap()
        .unwrap();
    JobRepo::mark_running(&pools.writer, &expired_mutating.id, "boot-dead", 30)
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET lease_expires_at = ? WHERE id = ?")
        .bind(&past)
        .bind(&expired_mutating.id)
        .execute(&pools.writer)
        .await
        .unwrap();

    // 4. `system.check` at attempts == max_attempts -> failed.
    let mut max_attempt_job = NewJob::new("system.check", "admin");
    max_attempt_job.max_attempts = 1;
    let exhausted_check = JobRepo::enqueue(&pools.writer, max_attempt_job)
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "boot-dead", 30)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE jobs SET lease_expires_at = ? WHERE id = ?")
        .bind(&past)
        .bind(&exhausted_check.id)
        .execute(&pools.writer)
        .await
        .unwrap();

    // 5. Live job owned by `boot-current` with unexpired lease -> untouched.
    let live_job = JobRepo::enqueue(&pools.writer, NewJob::new("system.check", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "boot-current", 120)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE jobs SET lease_expires_at = ? WHERE id = ?")
        .bind(&future)
        .bind(&live_job.id)
        .execute(&pools.writer)
        .await
        .unwrap();

    let report = runner
        .reconcile_on_startup()
        .await
        .expect("reconcile_on_startup");
    assert_eq!(report.requeued, 2);
    assert_eq!(report.failed, 2);

    let r1 = JobRepo::get_by_id(&pools.reader, &expired_check.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r1.state, JobState::Queued);
    assert!(r1.lease_owner.is_none());
    assert!(r1.lease_expires_at.is_none());

    let r2 = JobRepo::get_by_id(&pools.reader, &dead_owner_check.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r2.state, JobState::Queued);
    assert!(r2.lease_owner.is_none());

    let r3 = JobRepo::get_by_id(&pools.reader, &expired_mutating.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r3.state, JobState::Failed);
    assert_eq!(
        r3.error_message.as_deref(),
        Some("Server restarted while job was in progress; requires manual inspection")
    );

    let r4 = JobRepo::get_by_id(&pools.reader, &exhausted_check.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r4.state, JobState::Failed);
    assert_eq!(
        r4.error_message.as_deref(),
        Some("Server restarted while job was in progress; requires manual inspection")
    );

    let r5 = JobRepo::get_by_id(&pools.reader, &live_job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r5.state, JobState::Leased);
    assert_eq!(r5.lease_owner.as_deref(), Some("boot-current"));

    let (audits, total) = AuditRepo::list(&pools.reader, 20, 0).await.unwrap();
    assert_eq!(total, 4);
    assert!(audits.iter().all(|a| a.action == "job.reconcile"));

    let emitted = collect_events(&mut rx).await;
    assert!(emitted.iter().any(|e| e.kind == EVENT_JOB_UPDATED));
    assert_eq!(
        emitted
            .iter()
            .filter(|e| e.kind == EVENT_AUDIT_CREATED)
            .count(),
        4
    );
}

#[tokio::test]
async fn system_check_job_executes_end_to_end_and_emits_sse_events() {
    let (_dir, pools) = setup_db().await;
    let fake_agent = Arc::new(FakeAgentClient::new());
    fake_agent.set_host_info(HostInfoSnapshot {
        hostname: "node-alpha".to_owned(),
        os_pretty: "Ubuntu 24.04.1 LTS".to_owned(),
        kernel: "6.8.0-45-generic".to_owned(),
        arch: "x86_64".to_owned(),
        cpu_count: 4,
        mem_total_bytes: 8_000_000_000,
        mem_available_bytes: 5_500_000_000,
        swap_total_bytes: 1_000_000_000,
        swap_used_bytes: 0,
        disk_root_total_bytes: 50_000_000_000,
        disk_root_used_bytes: 10_000_000_000,
    });

    let events = EventBus::new();
    let mut rx = events.subscribe();

    let runner = JobRunner::new(pools.clone(), fake_agent.clone(), events.clone());
    let shutdown = CancellationToken::new();
    let handle = runner.clone().spawn(shutdown.clone());

    let mut new_job = NewJob::new("system.check", "admin");
    new_job.payload_json = json!({ "request_id": "req-e2e-1" });
    let job = runner
        .enqueue_and_wake(new_job)
        .await
        .expect("enqueue_and_wake");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let completed = loop {
        let current = JobRepo::get_by_id(&pools.reader, &job.id)
            .await
            .unwrap()
            .expect("job exists");
        if current.state == JobState::Succeeded {
            break current;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job completion, last state={:?}",
            current.state
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    shutdown.cancel();
    handle.await.expect("runner shutdown");

    let result = completed.result_json.expect("result_json present");
    assert!(result.get("agent_version").is_some());
    assert!(result.get("uptime_secs").is_some());
    assert_eq!(result["host"]["hostname"], "node-alpha");
    assert_eq!(result["policy"]["strict_deny_mode"], true);

    let host = HostRepo::get_primary_host(&pools.reader)
        .await
        .unwrap()
        .expect("host snapshot upserted");
    assert_eq!(host.hostname, "node-alpha");
    assert_eq!(host.snapshot.cpu_count, 4);

    let (audits, total) = AuditRepo::list(&pools.reader, 10, 0).await.unwrap();
    assert_eq!(total, 1);
    assert_eq!(audits[0].action, "system.check");
    assert_eq!(audits[0].actor, "admin");
    assert_eq!(audits[0].request_id, "req-e2e-1");
    assert_eq!(audits[0].result, "ok");

    assert_eq!(fake_agent.call_count(), 3);
    let calls = fake_agent.calls();
    assert!(
        calls
            .iter()
            .all(|c| c.request_id == "req-e2e-1" && c.actor == "admin")
    );

    let emitted = collect_events(&mut rx).await;
    assert!(emitted.windows(2).all(|w| w[1].id == w[0].id + 1));
    let host_metrics_ev = emitted
        .iter()
        .find(|e| e.kind == EVENT_HOST_METRICS)
        .expect("host.metrics SSE event emitted");
    assert_eq!(host_metrics_ev.payload["host"]["hostname"], "node-alpha");
    assert_eq!(host_metrics_ev.payload["host"]["cpu_count"], 4);
    assert_eq!(
        host_metrics_ev.payload["host"]["mem_total_bytes"],
        8_000_000_000u64
    );
    assert!(
        host_metrics_ev.payload["last_seen_at"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(emitted.iter().any(|e| e.kind == EVENT_AUDIT_CREATED));
    let job_states: Vec<&str> = emitted
        .iter()
        .filter(|e| e.kind == EVENT_JOB_UPDATED)
        .filter_map(|e| e.payload.get("state").and_then(|v| v.as_str()))
        .collect();
    assert!(job_states.contains(&"leased"));
    assert!(job_states.contains(&"running"));
    assert!(job_states.contains(&"succeeded"));
}

#[tokio::test]
async fn cancelling_queued_job_prevents_execution() {
    let (_dir, pools) = setup_db().await;
    let fake_agent = Arc::new(FakeAgentClient::new());
    let events = EventBus::new();
    let mut rx = events.subscribe();

    let runner = JobRunner::new(pools.clone(), fake_agent.clone(), events);
    let job = JobRepo::enqueue(&pools.writer, NewJob::new("system.check", "admin"))
        .await
        .unwrap();

    let cancelled = runner.cancel_job(&job.id).await.expect("cancel_job");
    assert!(cancelled);

    // Second cancel returns false.
    assert!(!runner.cancel_job(&job.id).await.expect("second cancel"));

    let shutdown = CancellationToken::new();
    let handle = runner.clone().spawn(shutdown.clone());
    runner.wake();
    tokio::time::sleep(Duration::from_millis(80)).await;
    shutdown.cancel();
    handle.await.expect("runner shutdown");

    let final_job = JobRepo::get_by_id(&pools.reader, &job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_job.state, JobState::Cancelled);
    assert_eq!(fake_agent.call_count(), 0);

    let emitted = collect_events(&mut rx).await;
    assert!(emitted.iter().any(|e| {
        e.kind == EVENT_JOB_UPDATED
            && e.payload.get("id").and_then(|v| v.as_str()) == Some(job.id.as_str())
            && e.payload.get("state").and_then(|v| v.as_str()) == Some("cancelled")
    }));
}

#[tokio::test]
async fn system_check_job_failure_marks_job_failed_and_emits_sse_event() {
    let (_dir, pools) = setup_db().await;
    let fake_agent = Arc::new(FakeAgentClient::new());
    fake_agent.push_scripted_result(Err(RpcError {
        code: RpcErrorCode::RuntimeError,
        message: "agent socket unreachable".to_owned(),
    }));

    let events = EventBus::new();
    let mut rx = events.subscribe();

    let runner = JobRunner::new(pools.clone(), fake_agent, events);
    let shutdown = CancellationToken::new();
    let handle = runner.clone().spawn(shutdown.clone());

    let job = runner
        .enqueue_and_wake(NewJob::new("system.check", "cli:uid:1000"))
        .await
        .expect("enqueue");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let failed = loop {
        let current = JobRepo::get_by_id(&pools.reader, &job.id)
            .await
            .unwrap()
            .expect("job exists");
        if current.state == JobState::Failed {
            break current;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job failure, last state={:?}",
            current.state
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    shutdown.cancel();
    handle.await.expect("runner shutdown");

    assert!(
        failed
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("agent socket unreachable")
    );

    let (audits, _) = AuditRepo::list(&pools.reader, 10, 0).await.unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].action, "system.check");
    assert_eq!(audits[0].actor_type, "cli");
    assert_eq!(audits[0].result, "error");

    let emitted = collect_events(&mut rx).await;
    assert!(emitted.iter().any(|e| {
        e.kind == EVENT_JOB_UPDATED
            && e.payload.get("id").and_then(|v| v.as_str()) == Some(job.id.as_str())
            && e.payload.get("state").and_then(|v| v.as_str()) == Some("failed")
    }));
    assert!(emitted.iter().any(|e| e.kind == EVENT_AUDIT_CREATED));
}

struct BlockingAgentClient {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl AgentClient for BlockingAgentClient {
    async fn call(&self, _req: RpcRequestEnvelope) -> Result<AgentResponse, RpcError> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(AgentResponse::Pong {
            agent_version: "0.1.0".to_owned(),
            protocol_version: 1,
            uptime_secs: 1,
        })
    }
}

#[tokio::test]
async fn cancelling_running_job_cancels_active_token_and_marks_cancelled() {
    let (_dir, pools) = setup_db().await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let agent = Arc::new(BlockingAgentClient {
        entered: entered.clone(),
        release: release.clone(),
    });

    let events = EventBus::new();
    let mut rx = events.subscribe();

    let runner = JobRunner::new(pools.clone(), agent, events);
    let shutdown = CancellationToken::new();
    let handle = runner.clone().spawn(shutdown.clone());

    let job = runner
        .enqueue_and_wake(NewJob::new("system.check", "admin"))
        .await
        .expect("enqueue");

    // Wait until the job is actively inside AgentClient::call (state = running).
    entered.notified().await;

    let cancelled = runner.cancel_job(&job.id).await.expect("cancel_job");
    assert!(cancelled);

    // Even if underlying RPC resolves later, job state must stay Cancelled.
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(50)).await;

    shutdown.cancel();
    handle.await.expect("runner shutdown");

    let final_job = JobRepo::get_by_id(&pools.reader, &job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_job.state, JobState::Cancelled);

    let emitted = collect_events(&mut rx).await;
    assert!(emitted.iter().any(|e| {
        e.kind == EVENT_JOB_UPDATED
            && e.payload.get("id").and_then(|v| v.as_str()) == Some(job.id.as_str())
            && e.payload.get("state").and_then(|v| v.as_str()) == Some("cancelled")
    }));
}

#[test]
fn event_bus_assigns_monotonic_ids_and_handles_lagged_subscribers() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();

    for i in 1..=260u64 {
        let id = bus.publish(EVENT_JOB_UPDATED, json!({ "seq": i }));
        assert_eq!(id, i);
    }

    match rx.try_recv() {
        Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
            assert_eq!(skipped, 4);
        }
        other => panic!("expected Lagged(4), got {other:?}"),
    }

    let next = rx.try_recv().expect("remaining buffered event");
    assert_eq!(next.id, 5);
}
