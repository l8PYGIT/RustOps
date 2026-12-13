use std::collections::HashSet;

use chrono::{TimeDelta, Utc};
use rustops_protocol::{HostInfoSnapshot, JobState};
use rustops_server::db::{
    AuditRepo, DbPools, HostRepo, JobRepo, NewAuditEntry, NewJob, NewSession, ReconcileOutcome,
    UserRepo, format_utc, parse_utc,
};
use serde_json::json;
use tempfile::TempDir;

async fn setup_db() -> (TempDir, DbPools) {
    let dir = TempDir::new().expect("create tempdir");
    let db_path = dir.path().join("rustops-test.db");
    let pools = DbPools::connect(&db_path).await.expect("connect DbPools");
    (dir, pools)
}

#[tokio::test]
async fn sqlite_enables_wal_and_foreign_keys_and_handles_concurrent_rw() {
    let (_dir, pools) = setup_db().await;

    let writer_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pools.writer)
        .await
        .expect("writer journal_mode");
    assert_eq!(writer_mode.to_lowercase(), "wal");

    let reader_fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&pools.reader)
        .await
        .expect("reader foreign_keys");
    assert_eq!(reader_fk, 1);

    let writer_fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&pools.writer)
        .await
        .expect("writer foreign_keys");
    assert_eq!(writer_fk, 1);

    // Foreign key enforcement check: session referencing missing user_id must fail.
    let fk_err = UserRepo::create_session(
        &pools.writer,
        NewSession {
            user_id: "nonexistent-user-id".to_owned(),
            token_hash: "hash-missing-user".to_owned(),
            csrf_token: "csrf".to_owned(),
            expires_at: Utc::now() + TimeDelta::hours(1),
            ip_address: None,
            user_agent: None,
        },
    )
    .await;
    assert!(fk_err.is_err(), "expected FK violation");

    // 8 concurrent writers + 8 concurrent readers with zero SQLITE_BUSY errors.
    let mut handles = Vec::new();
    for i in 0..8 {
        let writer = pools.writer.clone();
        handles.push(tokio::spawn(async move {
            for j in 0..5 {
                AuditRepo::record(
                    &writer,
                    NewAuditEntry {
                        actor: format!("worker-{i}"),
                        actor_type: "system".to_owned(),
                        action: "concurrent.test".to_owned(),
                        target_type: Some("job".to_owned()),
                        target_id: Some(format!("{i}-{j}")),
                        result: "ok".to_owned(),
                        request_id: format!("req-{i}-{j}"),
                        details_json: json!({ "i": i, "j": j }),
                    },
                )
                .await
                .expect("concurrent audit write");

                let mut job = NewJob::new("system.check", format!("worker-{i}"));
                job.payload_json = json!({ "n": i * 10 + j });
                JobRepo::enqueue(&writer, job)
                    .await
                    .expect("concurrent job enqueue");
            }
        }));
    }

    for _ in 0..8 {
        let reader = pools.reader.clone();
        handles.push(tokio::spawn(async move {
            for _ in 0..10 {
                let (_audits, _) = AuditRepo::list(&reader, 20, 0)
                    .await
                    .expect("concurrent audit read");
                let (_jobs, _) = JobRepo::list_with_total(&reader, 20, 0)
                    .await
                    .expect("concurrent job read");
            }
        }));
    }

    for h in handles {
        h.await.expect("task panicked");
    }

    let (_, audit_total) = AuditRepo::list(&pools.reader, 10, 0)
        .await
        .expect("final audit count");
    let (_, job_total) = JobRepo::list_with_total(&pools.reader, 10, 0)
        .await
        .expect("final job count");
    assert_eq!(audit_total, 40);
    assert_eq!(job_total, 40);
}

#[tokio::test]
async fn job_idempotency_key_returns_existing_job_without_duplicate() {
    let (_dir, pools) = setup_db().await;

    let mut job1 = NewJob::new("system.check", "admin");
    job1.idempotency_key = Some("idem-123".to_owned());
    let first = JobRepo::enqueue(&pools.writer, job1)
        .await
        .expect("first enqueue");

    let mut job2 = NewJob::new("system.check", "admin");
    job2.idempotency_key = Some("idem-123".to_owned());
    let second = JobRepo::enqueue(&pools.writer, job2)
        .await
        .expect("second enqueue");

    assert_eq!(first.id, second.id);

    // Also verify concurrent duplicate enqueues with the same idempotency_key.
    let mut concurrent = Vec::new();
    for _ in 0..6 {
        let writer = pools.writer.clone();
        concurrent.push(tokio::spawn(async move {
            let mut job = NewJob::new("system.check", "admin");
            job.idempotency_key = Some("idem-123".to_owned());
            JobRepo::enqueue(&writer, job)
                .await
                .expect("concurrent idem enqueue")
                .id
        }));
    }
    for h in concurrent {
        assert_eq!(h.await.unwrap(), first.id);
    }

    let (jobs, total) = JobRepo::list_with_total(&pools.reader, 50, 0)
        .await
        .expect("list jobs");
    assert_eq!(total, 1);
    assert_eq!(jobs.len(), 1);
}

#[tokio::test]
async fn claim_next_is_atomic_and_respects_fifo_order() {
    let (_dir, pools) = setup_db().await;

    let mut j1 = NewJob::new("system.check", "admin");
    j1.payload_json = json!({ "seq": 1 });
    let job1 = JobRepo::enqueue(&pools.writer, j1)
        .await
        .expect("enqueue 1");

    tokio::time::sleep(std::time::Duration::from_millis(2)).await;

    let mut j2 = NewJob::new("system.check", "admin");
    j2.payload_json = json!({ "seq": 2 });
    let job2 = JobRepo::enqueue(&pools.writer, j2)
        .await
        .expect("enqueue 2");

    // Verify sequential FIFO ordering.
    let first_claimed = JobRepo::claim_next(&pools.writer, "boot-1", 30)
        .await
        .expect("claim 1")
        .expect("some job 1");
    assert_eq!(first_claimed.id, job1.id);
    assert_eq!(first_claimed.state, JobState::Leased);
    assert_eq!(first_claimed.attempts, 1);
    assert_eq!(first_claimed.lease_owner.as_deref(), Some("boot-1"));
    assert!(first_claimed.started_at.is_some());

    let second_claimed = JobRepo::claim_next(&pools.writer, "boot-1", 30)
        .await
        .expect("claim 2")
        .expect("some job 2");
    assert_eq!(second_claimed.id, job2.id);

    assert!(
        JobRepo::claim_next(&pools.writer, "boot-1", 30)
            .await
            .expect("claim empty")
            .is_none()
    );

    // Enqueue 4 more jobs and race 6 concurrent claim_next calls.
    let mut expected_ids = HashSet::new();
    for i in 0..4 {
        let mut j = NewJob::new("system.check", "admin");
        j.payload_json = json!({ "batch": i });
        let rec = JobRepo::enqueue(&pools.writer, j)
            .await
            .expect("batch enqueue");
        expected_ids.insert(rec.id);
    }

    let mut claim_handles = Vec::new();
    for c in 0..6 {
        let writer = pools.writer.clone();
        claim_handles.push(tokio::spawn(async move {
            JobRepo::claim_next(&writer, &format!("worker-{c}"), 30)
                .await
                .expect("concurrent claim")
        }));
    }

    let mut claimed_ids = HashSet::new();
    for h in claim_handles {
        if let Some(job) = h.await.unwrap() {
            assert!(
                claimed_ids.insert(job.id.clone()),
                "duplicate job claimed: {}",
                job.id
            );
        }
    }
    assert_eq!(claimed_ids, expected_ids);
}

#[tokio::test]
async fn session_touch_clamping_active_lookup_and_revoke() {
    let (_dir, pools) = setup_db().await;

    assert_eq!(UserRepo::count_users(&pools.reader).await.unwrap(), 0);
    let user = UserRepo::create_user(&pools.writer, "alice", "$argon2id$hash", "admin")
        .await
        .expect("create user");
    assert_eq!(UserRepo::count_users(&pools.reader).await.unwrap(), 1);
    assert_eq!(
        UserRepo::find_by_username(&pools.reader, "alice")
            .await
            .unwrap()
            .unwrap()
            .id,
        user.id
    );
    assert_eq!(
        UserRepo::find_by_id(&pools.reader, &user.id)
            .await
            .unwrap()
            .unwrap()
            .username,
        "alice"
    );

    let initial_exp = Utc::now() + TimeDelta::hours(24);
    let session = UserRepo::create_session(
        &pools.writer,
        NewSession {
            user_id: user.id.clone(),
            token_hash: "sha256-token-1".to_owned(),
            csrf_token: "csrf-1".to_owned(),
            expires_at: initial_exp,
            ip_address: Some("127.0.0.1".to_owned()),
            user_agent: Some("test-agent".to_owned()),
        },
    )
    .await
    .expect("create session");

    let created_at = parse_utc(&session.created_at).unwrap();

    // Active before expiry.
    assert!(
        UserRepo::find_active_session_by_hash(&pools.reader, "sha256-token-1", created_at)
            .await
            .unwrap()
            .is_some()
    );
    // Expired if now > expires_at.
    assert!(
        UserRepo::find_active_session_by_hash(
            &pools.reader,
            "sha256-token-1",
            initial_exp + TimeDelta::seconds(1)
        )
        .await
        .unwrap()
        .is_none()
    );

    // Touch at created_at + 12h with idle=24h, max=7d -> expires_at = created_at + 36h.
    let t1 = created_at + TimeDelta::hours(12);
    let touched1 = UserRepo::touch_session(&pools.writer, &session.id, t1, 24, 7)
        .await
        .unwrap()
        .expect("touch 1");
    assert_eq!(touched1.last_seen_at, format_utc(t1));
    assert_eq!(touched1.expires_at, format_utc(t1 + TimeDelta::hours(24)));

    // Touching an already-expired session returns None.
    assert!(
        UserRepo::touch_session(
            &pools.writer,
            &session.id,
            created_at + TimeDelta::days(6),
            24,
            7,
        )
        .await
        .unwrap()
        .is_none()
    );

    // Step forward in 18h increments within the 24h idle window until day 6 + 20h,
    // where idle (7d 20h) must clamp to created_at + 7d.
    let mut hours = 24;
    while hours <= 6 * 24 {
        let t_step = created_at + TimeDelta::hours(hours);
        let touched = UserRepo::touch_session(&pools.writer, &session.id, t_step, 24, 7)
            .await
            .unwrap()
            .expect("touch step");
        assert_eq!(
            touched.expires_at,
            format_utc(t_step + TimeDelta::hours(24))
        );
        hours += 18;
    }
    let t_day6 = created_at + TimeDelta::days(6);
    UserRepo::touch_session(&pools.writer, &session.id, t_day6, 24, 7)
        .await
        .unwrap()
        .expect("touch day 6");

    let t2 = created_at + TimeDelta::days(6) + TimeDelta::hours(20);
    let touched2 = UserRepo::touch_session(&pools.writer, &session.id, t2, 24, 7)
        .await
        .unwrap()
        .expect("touch clamped");
    assert_eq!(
        touched2.expires_at,
        format_utc(created_at + TimeDelta::days(7))
    );

    // Revoke session.
    let revoke_time = t2 + TimeDelta::minutes(1);
    assert!(
        UserRepo::revoke_session(&pools.writer, &session.id, revoke_time)
            .await
            .unwrap()
    );
    assert!(
        !UserRepo::revoke_session(&pools.writer, &session.id, revoke_time)
            .await
            .unwrap()
    );
    assert!(
        UserRepo::find_active_session_by_hash(&pools.reader, "sha256-token-1", revoke_time)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        UserRepo::touch_session(&pools.writer, &session.id, revoke_time, 24, 7)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn host_repo_upsert_and_primary_host_roundtrip() {
    let (_dir, pools) = setup_db().await;

    assert!(
        HostRepo::get_primary_host(&pools.reader)
            .await
            .unwrap()
            .is_none()
    );

    let snap1 = HostInfoSnapshot {
        hostname: "prod-01".to_owned(),
        os_pretty: "Ubuntu 24.04 LTS".to_owned(),
        kernel: "6.8.0-generic".to_owned(),
        arch: "x86_64".to_owned(),
        cpu_count: 2,
        mem_total_bytes: 4_000_000_000,
        mem_available_bytes: 2_500_000_000,
        swap_total_bytes: 1_000_000_000,
        swap_used_bytes: 100_000_000,
        disk_root_total_bytes: 50_000_000_000,
        disk_root_used_bytes: 15_000_000_000,
    };

    let rec1 = HostRepo::upsert_host_snapshot(&pools.writer, &snap1)
        .await
        .expect("upsert 1");
    assert_eq!(rec1.snapshot, snap1);

    let mut snap2 = snap1.clone();
    snap2.mem_available_bytes = 2_000_000_000;
    let rec2 = HostRepo::upsert_host_snapshot(&pools.writer, &snap2)
        .await
        .expect("upsert 2");
    assert_eq!(rec2.id, rec1.id);
    assert_eq!(rec2.created_at, rec1.created_at);
    assert_eq!(rec2.snapshot, snap2);

    let primary = HostRepo::get_primary_host(&pools.reader)
        .await
        .unwrap()
        .expect("primary host");
    assert_eq!(primary.snapshot, snap2);
}

#[tokio::test]
async fn audit_repo_record_and_pagination() {
    let (_dir, pools) = setup_db().await;

    for i in 1..=5 {
        AuditRepo::record(
            &pools.writer,
            NewAuditEntry {
                actor: "admin".to_owned(),
                actor_type: "web".to_owned(),
                action: format!("action.{i}"),
                target_type: None,
                target_id: None,
                result: "ok".to_owned(),
                request_id: format!("req-{i}"),
                details_json: json!({ "seq": i }),
            },
        )
        .await
        .expect("record audit");
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }

    let (page1, total1) = AuditRepo::list(&pools.reader, 2, 0).await.unwrap();
    assert_eq!(total1, 5);
    assert_eq!(page1.len(), 2);
    assert_eq!(page1[0].action, "action.5");
    assert_eq!(page1[1].action, "action.4");

    let (page2, total2) = AuditRepo::list(&pools.reader, 2, 2).await.unwrap();
    assert_eq!(total2, 5);
    assert_eq!(page2.len(), 2);
    assert_eq!(page2[0].action, "action.3");
    assert_eq!(page2[1].action, "action.2");
}

#[tokio::test]
async fn job_repo_lifecycle_cancel_orphans_and_reconcile() {
    let (_dir, pools) = setup_db().await;

    // 1. Happy path: enqueue -> claim -> mark_running -> heartbeat -> complete
    let job_a = JobRepo::enqueue(&pools.writer, NewJob::new("system.check", "admin"))
        .await
        .unwrap();
    let claimed = JobRepo::claim_next(&pools.writer, "boot-a", 30)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, job_a.id);

    assert!(
        JobRepo::mark_running(&pools.writer, &job_a.id, "boot-a", 30)
            .await
            .unwrap()
    );
    assert!(
        !JobRepo::mark_running(&pools.writer, &job_a.id, "wrong-owner", 30)
            .await
            .unwrap()
    );
    assert!(
        JobRepo::heartbeat(&pools.writer, &job_a.id, "boot-a", 30)
            .await
            .unwrap()
    );
    assert!(
        JobRepo::complete(&pools.writer, &job_a.id, json!({ "ok": true }))
            .await
            .unwrap()
    );
    // Double complete or cancel after terminal state must return false.
    assert!(
        !JobRepo::complete(&pools.writer, &job_a.id, json!({ "ok": false }))
            .await
            .unwrap()
    );
    assert!(!JobRepo::cancel(&pools.writer, &job_a.id).await.unwrap());

    let done_a = JobRepo::get_by_id(&pools.reader, &job_a.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done_a.state, JobState::Succeeded);
    assert_eq!(done_a.result_json, Some(json!({ "ok": true })));

    // 2. Cancel race guard: cancelled job cannot be overwritten by complete() or fail().
    let job_b = JobRepo::enqueue(&pools.writer, NewJob::new("system.check", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "boot-a", 30)
        .await
        .unwrap()
        .unwrap();
    assert!(JobRepo::cancel(&pools.writer, &job_b.id).await.unwrap());
    assert!(
        !JobRepo::complete(&pools.writer, &job_b.id, json!({ "late": true }))
            .await
            .unwrap()
    );
    assert!(
        !JobRepo::fail(&pools.writer, &job_b.id, "late err")
            .await
            .unwrap()
    );
    assert_eq!(
        JobRepo::get_by_id(&pools.reader, &job_b.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        JobState::Cancelled
    );

    // 3. Orphan detection + reconciling transitions (Queued, Failed, Succeeded).
    let orphan_requeue = JobRepo::enqueue(&pools.writer, NewJob::new("system.check", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "dead-boot", 30)
        .await
        .unwrap()
        .unwrap();

    let orphan_fail = JobRepo::enqueue(&pools.writer, NewJob::new("deploy.apply", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "dead-boot", 30)
        .await
        .unwrap()
        .unwrap();

    let orphan_succeed = JobRepo::enqueue(&pools.writer, NewJob::new("deploy.apply", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "new-boot", 1)
        .await
        .unwrap()
        .unwrap();

    let live_owned = JobRepo::enqueue(&pools.writer, NewJob::new("system.check", "admin"))
        .await
        .unwrap();
    JobRepo::claim_next(&pools.writer, "new-boot", 300)
        .await
        .unwrap()
        .unwrap();

    // Check orphans at now + 5s for current_lease_owner = "new-boot":
    // - orphan_requeue (dead-boot) -> orphaned
    // - orphan_fail (dead-boot) -> orphaned
    // - orphan_succeed (new-boot, lease_secs=1 <= now+5s) -> orphaned (expired)
    // - live_owned (new-boot, lease_secs=300 > now+5s) -> NOT orphaned
    let check_now = Utc::now() + TimeDelta::seconds(5);
    let orphans = JobRepo::find_orphaned_active(&pools.reader, check_now, "new-boot")
        .await
        .unwrap();
    let orphan_ids: Vec<&str> = orphans.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(
        orphan_ids,
        vec![
            orphan_requeue.id.as_str(),
            orphan_fail.id.as_str(),
            orphan_succeed.id.as_str()
        ]
    );
    assert!(!orphan_ids.contains(&live_owned.id.as_str()));

    for id in [&orphan_requeue.id, &orphan_fail.id, &orphan_succeed.id] {
        assert!(JobRepo::mark_reconciling(&pools.writer, id).await.unwrap());
    }

    assert!(
        JobRepo::transition_reconcile(&pools.writer, &orphan_requeue.id, ReconcileOutcome::Queued)
            .await
            .unwrap()
    );
    assert!(
        JobRepo::transition_reconcile(
            &pools.writer,
            &orphan_fail.id,
            ReconcileOutcome::Failed {
                error_message: "crashed".to_owned(),
            }
        )
        .await
        .unwrap()
    );
    assert!(
        JobRepo::transition_reconcile(
            &pools.writer,
            &orphan_succeed.id,
            ReconcileOutcome::Succeeded {
                result_json: Some(json!({ "converged": true })),
            }
        )
        .await
        .unwrap()
    );

    assert_eq!(
        JobRepo::get_by_id(&pools.reader, &orphan_requeue.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        JobState::Queued
    );
    assert_eq!(
        JobRepo::get_by_id(&pools.reader, &orphan_fail.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        JobState::Failed
    );
    let rec_succ = JobRepo::get_by_id(&pools.reader, &orphan_succeed.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rec_succ.state, JobState::Succeeded);
    assert_eq!(rec_succ.result_json, Some(json!({ "converged": true })));
}
