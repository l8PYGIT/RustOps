pub mod audit;
pub mod backup;
pub mod credentials;
pub mod cron;
pub mod deploy;
pub mod deploy_ci;
pub mod discovery;
pub mod hosts;
pub mod jobs;
pub mod observability;
pub mod paas;
pub mod redis;
pub mod services;
pub mod stacks;
pub mod supervisor;
pub mod users;

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use thiserror::Error;
use uuid::Uuid;

pub use audit::{AuditRecord, AuditRepo, NewAuditEntry};
pub use backup::{
    BackupRecord, BackupRepo, CleanupItem, CleanupPlanRecord, CleanupPlanRepo, NewBackup,
};
pub use credentials::{
    CredentialMetadata, CredentialRepo, NewCredential, NewRegistryCredential,
    RegistryCredentialMetadata, RegistryCredentialRepo, UpdateCredential, UpdateRegistryCredential,
};
pub use cron::{CronJobRecord, CronRepo, CronRunRecord, NewCronJob, UpdateCronJob};
pub use deploy::{
    DeploymentProgress, DeploymentRecord, DeploymentRepo, NewDeployment, SecretMetadata, SecretRepo,
};
pub use deploy_ci::{
    CiWebhookRunRecord, CiWebhookRunRepo, DeploymentMetadataRecord, DeploymentMetadataRepo,
    ProjectDeployPolicyRecord, ProjectDeployPolicyRepo,
};
pub use discovery::{
    DependencyRecord, DiscoveryItemRecord, DiscoveryRepo, UpsertDependency, UpsertDiscoveryItem,
};
pub use hosts::{HostRecord, HostRepo};
pub use jobs::{JobRecord, JobRepo, NewJob, ReconcileOutcome};
pub use observability::{
    AlertEventRecord, HealthPolicyRepo, MetricSampleRecord, MetricsRepo,
    NotificationChannelMetadata, NotificationRepo, RecoveryHistoryRecord,
    ServiceHealthPolicyRecord, TopologyLinkRecord, TopologyLinkRepo,
};
pub use paas::{
    DomainRecord, DomainRepo, NginxSettingsRecord, NginxSettingsRepo, UpsertDomain,
    WebhookDeliveryRepo,
};
pub use redis::{ProjectRedisConfigRecord, ProjectRedisRepo, UpsertProjectRedisConfig};
pub use services::{
    NewProject, ProjectRecord, ProjectRepo, ServiceRecord, ServiceRepo, UpdateProject,
};
pub use stacks::{NewStack, StackRecord, StackRepo, StackSecretMetadata, UpdateStack};
pub use supervisor::{
    NewSupervisorInstance, SupervisorInstanceMetadata, SupervisorInstanceRepo,
    UpdateSupervisorInstance,
};
pub use users::{NewSession, SessionRecord, UserRecord, UserRepo};

#[derive(Debug, Clone)]
pub struct DbPools {
    pub writer: SqlitePool,
    pub reader: SqlitePool,
}

#[derive(Debug, Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid timestamp in database: {0}")]
    InvalidTimestamp(String),
    #[error("invalid domain value in database: {0}")]
    InvalidDomainValue(String),
}

impl DbPools {
    pub async fn connect(path: &Path) -> Result<Self, DbError> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let writer = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts.clone())
            .await?;

        sqlx::migrate!("../../migrations").run(&writer).await?;

        let reader = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;

        Ok(Self { writer, reader })
    }

    pub async fn close(&self) {
        self.reader.close().await;
        self.writer.close().await;
    }
}

pub fn new_id() -> String {
    Uuid::now_v7().to_string()
}

pub fn format_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub fn now_rfc3339() -> String {
    format_utc(Utc::now())
}

pub fn parse_utc(s: &str) -> Result<DateTime<Utc>, DbError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| DbError::InvalidTimestamp(s.to_owned()))
}
