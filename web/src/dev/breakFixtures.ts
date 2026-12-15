import type {
  AlertEventView,
  CiWebhookRunView,
  DeployDryRunReport,
  DetectedRedisServiceView,
  DockerVolumeInfo,
  EffectiveConfigPreview,
  MetricSamplePoint,
  NotificationChannelView,
  ProjectDeployPolicy,
  ProjectLogEntry,
  ProjectLogsResponse,
  ProjectRedisConfig,
  ProjectRuntimeService,
  ProjectRuntimeSnapshot,
  ProjectView,
  RecoveryHistoryEntry,
  RedisMetricsSnapshot,
  SanitizedServiceInspect,
  TopologyGraph,
  VolumeBackupInfo,
  VolumeCleanupPreview,
} from '../lib/api';

export type BreakMode = 'demo' | 'worst' | 'empty' | 'one' | 'huge';
export type BreakSurface =
  | 'services'
  | 'logs'
  | 'redis'
  | 'deploy'
  | 'volumes'
  | 'topology'
  | 'monitoring'
  | 'alerts';

export const DEMO_PROJECT: ProjectView = {
  id: 'proj-selfl8',
  slug: 'selfl8-server',
  name: 'SELF Server',
  ownership: 'managed',
  working_dir: '/srv/rustops/stacks/selfl8-server/current',
  repository_url: 'https://github.com/l8PYGIT/selfl8py-userbot.git',
  branch: 'main',
  runtime: 'compose',
  port: 8051,
  auto_deploy: true,
  compose_file: 'docker-compose.yml',
  healthcheck_path: '/healthz',
  credential_id: null,
  registry_credential_id: null,
  reuse_git_credential_for_ghcr: true,
  db_mode: 'shared_postgres',
  db_env_key: 'DATABASE_URL',
  sqlite_format: null,
  shared_network: false,
  network_alias: 'selfl8',
  migrate_command: null,
  stack_services: [],
  stack_id: 'stack-loopy',
  deploy_order: 20,
  active_env_fingerprint: 'a1b2c3d4',
  created_at: '2026-12-01T10:00:00Z',
  updated_at: '2026-12-15T10:00:00Z',
};

const NOW_ISO = '2026-12-15T10:30:00Z';

function makeRuntimeSnapshot(mode: BreakMode): ProjectRuntimeSnapshot {
  if (mode === 'empty') {
    return {
      project_slug: DEMO_PROJECT.slug,
      active_release: null,
      collected_at: NOW_ISO,
      services: [],
    };
  }

  const demoServices: ProjectRuntimeService[] = [
    {
      service_name: 'selfl8-server',
      origin: 'repository_managed',
      state: 'running',
      container_id: '7f2e91c4a801',
      container_name: 'rustops-selfl8-server-selfl8-server-1',
      image: 'ghcr.io/l8pygit/selfl8py-userbot:latest',
      image_digest: 'sha256:9f8e7d6c5b4a3210fedcba9876543210abcdef1234567890abcdef1234567890',
      uptime_secs: 93_420,
      health_status: 'healthy',
      restart_count: 0,
      last_exit_code: 0,
      oom_killed: false,
      last_failure_reason: null,
      stats: {
        cpu_percent: 4.2,
        memory_bytes: 128 * 1024 * 1024,
        memory_limit_bytes: 512 * 1024 * 1024,
        net_rx_bytes: 24 * 1024 * 1024,
        net_tx_bytes: 18 * 1024 * 1024,
        block_read_bytes: 4 * 1024 * 1024,
        block_write_bytes: 12 * 1024 * 1024,
        pids: 19,
      },
      networks: ['rustops-selfl8-server_default', 'rustops-stack-loopy-suite'],
      ports: [{ host_ip: '127.0.0.1', host_port: 8051, container_port: 8051, protocol: 'tcp' }],
      volumes: [
        { source: 'plugins_storage', destination: '/app/plugins_storage', read_only: false, mount_type: 'volume' },
        { source: 'cache_socket', destination: '/run/selfl8-cache', read_only: true, mount_type: 'volume' },
      ],
      depends_on: ['cache'],
      active_release: 'rel-20261215-01',
      is_primary: true,
      is_redis: false,
      required: true,
      drift_reasons: [],
    },
    {
      service_name: 'cache',
      origin: 'repository_managed',
      state: 'running',
      container_id: '2a91b8f0c312',
      container_name: 'rustops-selfl8-server-cache-1',
      image: 'redis:7.4-alpine',
      image_digest: 'sha256:1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef',
      uptime_secs: 93_425,
      health_status: 'healthy',
      restart_count: 0,
      last_exit_code: 0,
      oom_killed: false,
      last_failure_reason: null,
      stats: {
        cpu_percent: 0.4,
        memory_bytes: 14 * 1024 * 1024,
        memory_limit_bytes: 64 * 1024 * 1024,
        net_rx_bytes: 0,
        net_tx_bytes: 0,
        block_read_bytes: 0,
        block_write_bytes: 0,
        pids: 6,
      },
      networks: ['rustops-selfl8-server_default'],
      ports: [],
      volumes: [{ source: 'cache_socket', destination: '/data', read_only: false, mount_type: 'volume' }],
      depends_on: [],
      active_release: 'rel-20261215-01',
      is_primary: false,
      is_redis: true,
      required: false,
      drift_reasons: [],
    },
  ];

  if (mode === 'demo') {
    return {
      project_slug: DEMO_PROJECT.slug,
      active_release: 'rel-20261215-01',
      collected_at: NOW_ISO,
      services: demoServices,
    };
  }
  if (mode === 'one') {
    return {
      project_slug: DEMO_PROJECT.slug,
      active_release: 'rel-1',
      collected_at: NOW_ISO,
      services: [demoServices[0]],
    };
  }
  if (mode === 'huge') {
    const services: ProjectRuntimeService[] = Array.from({ length: 1000 }, (_, i) => ({
      ...demoServices[i % 2],
      service_name: `worker-shard-${String(i + 1).padStart(4, '0')}`,
      container_id: `c${String(i).padStart(11, '0')}`,
      container_name: `rustops-selfl8-worker-shard-${String(i + 1).padStart(4, '0')}-1`,
      restart_count: i,
    }));
    return {
      project_slug: DEMO_PROJECT.slug,
      active_release: 'rel-1000',
      collected_at: NOW_ISO,
      services,
    };
  }

  const worstServices: ProjectRuntimeService[] = [
    {
      service_name: 'northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1',
      origin: 'repository_managed',
      state: 'drift',
      container_id: '9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f0123456789abcdef',
      container_name: 'rustops-northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1-replica-1',
      image:
        'ghcr.io/northwind-industries-holdings-platform/services/billing-reconciliation-webhook-ingestor:2026.12.15-rc.4-sha-9f8e7d6c5b4a',
      image_digest: 'sha256:9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f',
      uptime_secs: 4_622_400,
      health_status: 'unhealthy (failing streak: 14)',
      restart_count: 1284,
      last_exit_code: 137,
      oom_killed: true,
      last_failure_reason:
        'OOMKilled (exit 137): container exceeded 512MiB cgroup limit while processing payload from bartholomew.fitzgerald@northwind-industries-holdings.example.com — <script>alert(1)</script> — Benachrichtigungseinstellungen — نور الهدى عبد الرحمن — Đặng Thị Ngọc Hân — stderr tail: fatal error: runtime: out of memory allocating 67108864-byte slice in worker pool https://example.com/workspaces/northwind/projects/q4-launch/traces/9f8e7d6c5b4a?tab=flamegraph&filter=unresolved',
      stats: {
        cpu_percent: 184.7289,
        memory_bytes: 1_942_000_000,
        memory_limit_bytes: 2_147_483_648,
        net_rx_bytes: 842_900_000_000,
        net_tx_bytes: 1_234_567_890_123,
        block_read_bytes: 94_000_000_000,
        block_write_bytes: 128_500_000_000,
        pids: 4096,
      },
      networks: [
        'rustops-northwind-billing_default',
        'rustops-stack-northwind-production-core',
        'rustops-shared',
        'dmz-egress-eu-central-1',
        'telemetry-internal-mesh',
        'observability-prom-scrape',
      ],
      ports: [
        { host_ip: '127.0.0.1', host_port: 18051, container_port: 8051, protocol: 'tcp' },
        { host_ip: '127.0.0.1', host_port: 18052, container_port: 8052, protocol: 'tcp' },
        { host_ip: null, host_port: null, container_port: 9090, protocol: 'tcp' },
        { host_ip: null, host_port: null, container_port: 9091, protocol: 'udp' },
      ],
      volumes: [
        {
          source: 'northwind_enterprise_billing_reconciliation_plugins_storage_v2',
          destination: '/var/lib/northwind/plugins/third-party-extensions',
          read_only: false,
          mount_type: 'volume',
        },
        {
          source: 'northwind_tls_certificates_bundle_readonly',
          destination: '/etc/ssl/northwind/certs',
          read_only: true,
          mount_type: 'volume',
        },
        {
          source: 'northwind_unix_socket_shared_cache',
          destination: '/run/northwind-enterprise-cache',
          read_only: true,
          mount_type: 'volume',
        },
      ],
      depends_on: [
        'cache',
        'postgres-primary',
        'postgres-replica',
        'audit-sink',
        'session-store',
        'rate-limiter',
        'queue-dispatcher',
      ],
      active_release: 'rel-20261215-9f8e7d6c5b4a4c3d8e2f',
      is_primary: true,
      is_redis: true,
      required: false,
      drift_reasons: [
        'Image digest drift: running sha256:aaaa1111bbbb2222 differs from pinned manifest sha256:9f8e7d6c5b4a4c3d',
        'Network drift: sidecar unexpectedly attached to rustops-shared',
      ],
    },
    {
      service_name: 'x',
      origin: 'rustops_managed',
      state: 'missing',
      container_id: null,
      container_name: null,
      image: null,
      image_digest: null,
      uptime_secs: null,
      health_status: null,
      restart_count: 0,
      last_exit_code: null,
      oom_killed: false,
      last_failure_reason: null,
      stats: {
        cpu_percent: null,
        memory_bytes: null,
        memory_limit_bytes: null,
        net_rx_bytes: null,
        net_tx_bytes: null,
        block_read_bytes: null,
        block_write_bytes: null,
        pids: null,
      },
      networks: [],
      ports: [],
      volumes: [],
      depends_on: [],
      active_release: null,
      is_primary: false,
      is_redis: false,
      required: true,
      drift_reasons: [],
    },
    {
      service_name: '🦊-cache-Đặng-Thị-Ngọc-Hân',
      origin: 'ui_managed',
      state: 'degraded',
      container_id: 'deadbeef0001',
      container_name: 'rustops-redis-🦊-cache',
      image: 'valkey/valkey:8.0.1-alpine',
      image_digest: 'sha256:0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff',
      uptime_secs: 1,
      health_status: 'starting',
      restart_count: 1,
      last_exit_code: 1,
      oom_killed: false,
      last_failure_reason: 'Redis PING timed out after 5000ms on /run/selfl8-cache/redis.sock',
      stats: {
        cpu_percent: 0.0,
        memory_bytes: 0,
        memory_limit_bytes: 67_108_864,
        net_rx_bytes: 0,
        net_tx_bytes: 0,
        block_read_bytes: 0,
        block_write_bytes: 0,
        pids: 1,
      },
      networks: ['rustops-selfl8-server_default'],
      ports: [],
      volumes: [],
      depends_on: [],
      active_release: null,
      is_primary: false,
      is_redis: true,
      required: false,
      drift_reasons: [],
    },
    {
      service_name: 'legacy-orphaned-cron-worker',
      origin: 'external',
      state: 'orphaned',
      container_id: 'abcdef123456',
      container_name: 'legacy-orphaned-cron-worker',
      image: 'alpine:3.21',
      image_digest: null,
      uptime_secs: 0,
      health_status: null,
      restart_count: 0,
      last_exit_code: 143,
      oom_killed: false,
      last_failure_reason: null,
      stats: {
        cpu_percent: 0.1 + 0.2,
        memory_bytes: 1024,
        memory_limit_bytes: null,
        net_rx_bytes: 512,
        net_tx_bytes: 256,
        block_read_bytes: 0,
        block_write_bytes: 0,
        pids: 2,
      },
      networks: [],
      ports: [],
      volumes: [],
      depends_on: [],
      active_release: null,
      is_primary: false,
      is_redis: false,
      required: false,
      drift_reasons: ['Container exists on host but is not declared in docker-compose.yml'],
    },
  ];

  return {
    project_slug: DEMO_PROJECT.slug,
    active_release: 'rel-20261215-9f8e7d6c5b4a4c3d8e2f',
    collected_at: NOW_ISO,
    services: worstServices,
  };
}

function makeInspect(mode: BreakMode): SanitizedServiceInspect {
  return {
    service_name:
      mode === 'worst'
        ? 'northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1'
        : 'selfl8-server',
    container_id: '9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f',
    container_name:
      mode === 'worst'
        ? 'rustops-northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1-replica-1'
        : 'rustops-selfl8-server-selfl8-server-1',
    image: 'ghcr.io/northwind-industries-holdings/billing-ingestor:latest',
    image_digest: 'sha256:9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f',
    state: 'running',
    health_status: 'healthy',
    restart_count: mode === 'worst' ? 1284 : 0,
    last_exit_code: 0,
    oom_killed: mode === 'worst',
    started_at: '2026-12-15T10:00:00Z',
    finished_at: null,
    command:
      mode === 'worst'
        ? [
            'python3',
            '-m',
            'uvicorn',
            'northwind.billing.reconciliation.server:app',
            '--host',
            '0.0.0.0',
            '--port',
            '8051',
            '--proxy-headers',
          ]
        : ['uvicorn', 'app:main'],
    entrypoint: ['/bin/sh', '-c'],
    working_dir: '/app',
    networks: ['rustops-selfl8-server_default'],
    ports: [],
    volumes: [],
    env_redacted: [
      ['DATABASE_URL', 'postgres://app_selfl8:[REDACTED]@rustops-postgres:5432/selfl8'],
      ['REDIS_URL', 'redis+unix:///run/selfl8-cache/redis.sock'],
      [
        'WEBHOOK_CALLBACK_ENDPOINT_FOR_ENTERPRISE_BILLING_RECONCILIATION',
        'https://example.com/workspaces/northwind/projects/q4-launch/callbacks/9f8e7d6c5b4a?token=[REDACTED]&retry=true',
      ],
    ],
    labels: {},
  };
}

function makeConfigPreview(mode: BreakMode): EffectiveConfigPreview {
  return {
    validation: {
      valid: mode !== 'worst',
      errors:
        mode === 'worst'
          ? [
              'Component "northwind-enterprise-billing-reconciliation-webhook-ingestor" exceeds host memory cap (4096m > 3800m available)',
            ]
          : [],
      warnings:
        mode === 'worst'
          ? [
              'Duplicate Redis provisioning prevented: repository docker-compose.yml already defines service "cache" (redis:7.4-alpine, Unix socket)',
            ]
          : [],
    },
    detected_compose_services: ['selfl8-server', 'cache'],
    detected_redis_services: ['cache'],
    duplicate_redis_prevented: true,
    fields: [
      { key: 'network.port', value: 8051, source: 'repository', note: null },
      {
        key: 'services.redis',
        value: { mode: 'existing', service: 'cache', connection: 'unix', maxmemory: '64mb' },
        source: 'repository',
        note: 'Auto-detected from docker-compose.yml without extra env vars',
      },
      {
        key: 'network.stack_bridge',
        value: 'rustops-stack-northwind-production-isolated-eu-central-1',
        source: 'stack',
        note: null,
      },
    ],
  };
}

function makeLogs(mode: BreakMode): ProjectLogsResponse {
  if (mode === 'empty') {
    return { project_slug: DEMO_PROJECT.slug, services: [], entries: [], crash_timeline: [], truncated: false };
  }
  const baseEntry: ProjectLogEntry = {
    timestamp: '2026-12-15T10:30:12Z',
    service: 'selfl8-server',
    stream: 'stdout',
    level: 'info',
    line: 'Server listening on http://0.0.0.0:8051 (Redis Unix socket connected)',
    previous: false,
    deployment_id: 'dep-01',
  };
  if (mode === 'demo') {
    return {
      project_slug: DEMO_PROJECT.slug,
      services: ['selfl8-server', 'cache'],
      entries: [
        baseEntry,
        {
          timestamp: '2026-12-15T10:30:13Z',
          service: 'cache',
          stream: 'stdout',
          level: 'info',
          line: 'Ready to accept connections unix',
          previous: false,
          deployment_id: 'dep-01',
        },
      ],
      crash_timeline: [],
      truncated: false,
    };
  }
  if (mode === 'one') {
    return {
      project_slug: DEMO_PROJECT.slug,
      services: ['selfl8-server'],
      entries: [baseEntry],
      crash_timeline: [],
      truncated: false,
    };
  }
  if (mode === 'huge') {
    return {
      project_slug: DEMO_PROJECT.slug,
      services: ['selfl8-server', 'cache', 'worker'],
      entries: Array.from({ length: 1000 }, (_, i) => ({
        timestamp: new Date(Date.UTC(2026, 11, 15, 10, 0, i % 60)).toISOString(),
        service: i % 3 === 0 ? 'selfl8-server' : i % 3 === 1 ? 'cache' : 'worker',
        stream: i % 10 === 0 ? 'stderr' : 'stdout',
        level: i % 20 === 0 ? 'error' : i % 7 === 0 ? 'warn' : 'info',
        line: `Event #${i + 1}: processed batch request_id=9f8e7d6c-5b4a-4c3d-8e2f-${String(i).padStart(12, '0')} duration_ms=${(i % 45) + 1}`,
        previous: false,
        deployment_id: 'dep-1000',
      })),
      crash_timeline: [],
      truncated: true,
    };
  }

  return {
    project_slug: DEMO_PROJECT.slug,
    services: [
      'northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1',
      'x',
      '🦊-cache',
    ],
    entries: [
      {
        timestamp: '1970-01-01T00:00:00Z',
        service: 'northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1',
        stream: 'stderr',
        level: 'error',
        line: 'Uncaught exception for user bartholomew.fitzgerald@northwind-industries-holdings.example.com at https://example.com/workspaces/acme/projects/q3-launch/docs/9f8e7d6c5b4a?tab=comments&filter=unresolved payload=<script>alert(1)</script> &amp; **bold**',
        previous: true,
        deployment_id: 'dep-99',
      },
      {
        timestamp: null,
        service: 'x',
        stream: 'stdout',
        level: 'warn',
        line: 'Đặng Thị Ngọc Hân — نور الهدى عبد الرحمن — 王秀英 — 👩🏽‍💻 Priya — Benachrichtigungseinstellungen',
        previous: false,
        deployment_id: null,
      },
      {
        timestamp: '2026-12-31T23:59:59Z',
        service: '🦊-cache',
        stream: 'stdout',
        level: 'debug',
        line: 'Line one\nLine two with embedded newline and 0.30000000000000004 latency ms',
        previous: false,
        deployment_id: null,
      },
    ],
    crash_timeline: [
      {
        timestamp: '2026-12-15T10:12:00Z',
        service: 'northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1',
        exit_code: 137,
        oom_killed: true,
        reason:
          'OOMKilled (exit 137): memory usage 512.0MiB/512.0MiB exceeded cgroup limit during webhook burst from https://example.com/hooks/9f8e7d6c5b4a',
      },
    ],
    truncated: false,
  };
}

function makeRedis(mode: BreakMode): {
  config: ProjectRedisConfig | null;
  detected_compose_redis: DetectedRedisServiceView[];
  metrics: RedisMetricsSnapshot;
} {
  const demoDetected: DetectedRedisServiceView = {
    service_name: 'cache',
    engine: 'redis',
    image: 'redis:7.4-alpine',
    connection: 'unix',
    unix_socket_path: '/data/redis.sock',
    tcp_disabled: true,
    maxmemory: '64mb',
    eviction_policy: 'allkeys-lru',
    persistence_enabled: false,
    appendonly: false,
  };
  const demoConfig: ProjectRedisConfig = {
    project_id: DEMO_PROJECT.id,
    enabled: true,
    mode: 'dedicated',
    engine: 'redis',
    image: 'redis:7.4-alpine',
    connection: 'tcp',
    maxmemory: '64mb',
    eviction_policy: 'allkeys-lru',
    persistence: true,
    appendonly: true,
    rdb_save: '900 1',
    env_key: 'REDIS_URL',
    required: false,
    unix_socket_path: null,
    database_index: 0,
    acl_username: 'app_selfl8',
    container_name: 'rustops-redis-selfl8-server',
    volume_name: 'rustops_redis_selfl8_server',
    detected_service_name: null,
    updated_at: NOW_ISO,
  };
  const demoMetrics: RedisMetricsSnapshot = {
    container_name: 'rustops-selfl8-server-cache-1',
    used_memory_bytes: 18 * 1024 * 1024,
    peak_memory_bytes: 28 * 1024 * 1024,
    maxmemory_bytes: 64 * 1024 * 1024,
    connected_clients: 12,
    ops_per_sec: 240,
    keyspace_hits: 94_200,
    keyspace_misses: 5_800,
    hit_ratio: 94.2,
    evicted_keys: 0,
    expired_keys: 1_210,
    fragmentation_ratio: 1.08,
    uptime_secs: 93_420,
    persistence_status: 'cache-only (rdb=off, aof=off)',
    ping_latency_ms: 0.42,
  };

  if (mode === 'empty') {
    return {
      config: null,
      detected_compose_redis: [],
      metrics: { ...demoMetrics, used_memory_bytes: 0, ops_per_sec: 0, hit_ratio: 0 },
    };
  }
  if (mode === 'worst') {
    return {
      config: demoConfig,
      detected_compose_redis: [
        {
          ...demoDetected,
          service_name: 'northwind-enterprise-session-cache-primary-eu-central-1',
          image: 'ghcr.io/northwind-industries-holdings/infra/valkey-fips-hardened:8.0.1-alpine-20261215',
          unix_socket_path: '/var/run/northwind-enterprise-session-cache-primary/sockets/valkey-private.sock',
        },
      ],
      metrics: {
        container_name: 'rustops-northwind-enterprise-session-cache-primary-eu-central-1',
        used_memory_bytes: 18_420_000_000,
        peak_memory_bytes: 21_990_000_000,
        maxmemory_bytes: 17_179_869_184,
        connected_clients: 12_840,
        ops_per_sec: 1_284_990,
        keyspace_hits: 9_876_543_210,
        keyspace_misses: 123_456_789,
        hit_ratio: 98.7654321,
        evicted_keys: 4_829_104,
        expired_keys: 19_482_110,
        fragmentation_ratio: 3.456789,
        uptime_secs: 94_608_000,
        persistence_status: 'aof=enabled(rewrite_failed:ENOSPC), rdb=bgsave_err',
        ping_latency_ms: 1284.5678,
      },
    };
  }
  return {
    config: demoConfig,
    detected_compose_redis: [demoDetected],
    metrics: demoMetrics,
  };
}

function makeDeploy(mode: BreakMode): {
  policy: ProjectDeployPolicy;
  runs: CiWebhookRunView[];
  dryRun: DeployDryRunReport;
} {
  const policy: ProjectDeployPolicy = {
    project_id: DEMO_PROJECT.id,
    trigger_mode: 'github_actions',
    ci_workflow_name:
      mode === 'worst'
        ? 'Build, Sign SBOM, Attest Provenance & Publish Multi-Arch Container Images (eu-central-1 / production)'
        : 'Build and Publish',
    ci_branch: mode === 'worst' ? 'release/2026.12.15-northwind-enterprise-hotfix-billing' : 'main',
    image_tag_strategy: 'digest',
    polling_bot_guard: true,
    zero_downtime_enabled: false,
    graceful_shutdown_secs: mode === 'worst' ? 600 : 20,
    updated_at: NOW_ISO,
  };
  const runs: CiWebhookRunView[] =
    mode === 'empty'
      ? []
      : mode === 'one'
        ? [
            {
              id: 'run-1',
              event_type: 'workflow_run',
              workflow_name: 'Build and Publish',
              branch: 'main',
              commit_sha: '9f8e7d6c5b4a',
              image_digest: 'sha256:9f8e7d6c5b4a',
              run_number: 1,
              status: 'completed',
              conclusion: 'success',
              deployment_id: 'dep-1',
              received_at: '2026-12-15T10:20:00Z',
            },
          ]
        : mode === 'worst'
          ? [
              {
                id: 'run-w1',
                event_type: 'workflow_run',
                workflow_name:
                  'Build, Sign SBOM, Attest Provenance & Publish Multi-Arch Container Images (eu-central-1)',
                branch: 'release/2026.12.15-northwind-enterprise-hotfix-billing',
                commit_sha: '9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f01234567',
                image_digest: 'sha256:9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f',
                run_number: 128492,
                status: 'completed',
                conclusion: 'cancelled_superseded_by_newer_commit',
                deployment_id: null,
                received_at: '2026-12-15T10:20:00Z',
              },
              {
                id: 'run-w2',
                event_type: 'registry_package',
                workflow_name: null,
                branch: null,
                commit_sha: null,
                image_digest: null,
                run_number: null,
                status: 'waiting_for_ci',
                conclusion: null,
                deployment_id: null,
                received_at: '1970-01-01T00:00:00Z',
              },
            ]
          : [
              {
                id: 'run-d1',
                event_type: 'workflow_run',
                workflow_name: 'Build and Publish',
                branch: 'main',
                commit_sha: 'a1b2c3d',
                image_digest: 'sha256:1234567890abcdef',
                run_number: 42,
                status: 'completed',
                conclusion: 'success',
                deployment_id: 'dep-42',
                received_at: '2026-12-15T10:20:00Z',
              },
            ];

  const dryRun: DeployDryRunReport = {
    project_slug: DEMO_PROJECT.slug,
    trigger_mode: 'github_actions',
    image_tag_strategy: 'digest',
    polling_bot_guard: true,
    zero_downtime_effective: false,
    graceful_shutdown_secs: 20,
    estimated_cpu_cores: mode === 'worst' ? 12.75 : 0.75,
    estimated_memory_mb: mode === 'worst' ? 16_384 : 384,
    image_changed_despite_same_git: true,
    ready_to_deploy: true,
    image_changes: [
      {
        service_name:
          mode === 'worst'
            ? 'northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1'
            : 'selfl8-server',
        image_ref:
          mode === 'worst'
            ? 'ghcr.io/northwind-industries-holdings-platform/services/billing-reconciliation-webhook-ingestor:2026.12.15-rc.4'
            : 'ghcr.io/l8pygit/selfl8py-userbot:latest',
        previous_digest: 'sha256:1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff',
        next_digest: 'sha256:9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f',
        changed: true,
      },
    ],
    masked_env_diff:
      mode === 'worst'
        ? Array.from({ length: 18 }, (_, i) => ({
            key: `NORTHWIND_ENTERPRISE_SECRET_CONFIGURATION_KEY_${i + 1}`,
            masked_preview: '***',
            status: i % 3 === 0 ? 'added' : i % 3 === 1 ? 'changed' : 'unchanged',
          }))
        : [
            { key: 'DATABASE_URL', masked_preview: '***', status: 'unchanged' },
            { key: 'REDIS_URL', masked_preview: '***', status: 'unchanged' },
          ],
    dependency_checks: [],
    consistency_warnings:
      mode === 'worst'
        ? [
            'Polling bot single-instance guard active: zero-downtime rollout overridden to stop-before-start so two Telegram polling loops cannot conflict.',
          ]
        : [],
  };

  return { policy, runs, dryRun };
}

function makeVolumes(mode: BreakMode): {
  volumes: DockerVolumeInfo[];
  backups: VolumeBackupInfo[];
  cleanup: VolumeCleanupPreview;
} {
  if (mode === 'empty') {
    return {
      volumes: [],
      backups: [],
      cleanup: { orphaned_volumes: [], reclaimable_bytes: 0, protected_skipped_count: 0 },
    };
  }

  const demoVols: DockerVolumeInfo[] = [
    {
      name: 'rustops_shared_pgdata',
      driver: 'local',
      mountpoint: '/var/lib/docker/volumes/rustops_shared_pgdata/_data',
      created_at: '2026-11-20T08:00:00Z',
      project_slug: null,
      attached_containers: ['rustops-postgres'],
      mount_paths: ['/var/lib/postgresql/data'],
      size_bytes: 284 * 1024 * 1024,
      orphaned: false,
      persistent_protected: true,
      backup_count: 4,
      last_backup_at: '2026-12-15T02:00:00Z',
    },
    {
      name: 'selfl8_plugins_storage',
      driver: 'local',
      mountpoint: '/var/lib/docker/volumes/selfl8_plugins_storage/_data',
      created_at: '2026-12-01T10:00:00Z',
      project_slug: 'selfl8-server',
      attached_containers: ['rustops-selfl8-server-selfl8-server-1'],
      mount_paths: ['/app/plugins_storage'],
      size_bytes: 42 * 1024 * 1024,
      orphaned: false,
      persistent_protected: true,
      backup_count: 1,
      last_backup_at: '2026-12-15T02:00:00Z',
    },
    {
      name: 'old_scratch_cache_vol',
      driver: 'local',
      mountpoint: '/var/lib/docker/volumes/old_scratch_cache_vol/_data',
      created_at: '2026-10-15T12:00:00Z',
      project_slug: null,
      attached_containers: [],
      mount_paths: [],
      size_bytes: 120 * 1024 * 1024,
      orphaned: true,
      persistent_protected: false,
      backup_count: 0,
      last_backup_at: null,
    },
  ];

  const demoBackups: VolumeBackupInfo[] = [
    {
      filename: 'selfl8_plugins_storage-20261215.tar.gz',
      volume_name: 'selfl8_plugins_storage',
      project_slug: 'selfl8-server',
      size_bytes: 18 * 1024 * 1024,
      sha256_hex: 'a1b2c3d4e5f6',
      created_at: '2026-12-15T02:00:00Z',
    },
  ];

  if (mode === 'demo') {
    return {
      volumes: demoVols,
      backups: demoBackups,
      cleanup: { orphaned_volumes: [demoVols[2]], reclaimable_bytes: 120 * 1024 * 1024, protected_skipped_count: 2 },
    };
  }
  if (mode === 'one') {
    return {
      volumes: [demoVols[1]],
      backups: demoBackups,
      cleanup: { orphaned_volumes: [], reclaimable_bytes: 0, protected_skipped_count: 1 },
    };
  }
  if (mode === 'huge') {
    const vols = Array.from({ length: 1000 }, (_, i) => ({
      ...demoVols[i % 3],
      name: `rustops_volume_${String(i + 1).padStart(4, '0')}_data`,
      backup_count: i % 5,
    }));
    return {
      volumes: vols,
      backups: demoBackups,
      cleanup: { orphaned_volumes: vols.slice(0, 50), reclaimable_bytes: 5_000_000_000, protected_skipped_count: 950 },
    };
  }

  const worstVols: DockerVolumeInfo[] = [
    {
      name: 'northwind_enterprise_billing_reconciliation_persistent_event_store_volume_eu_central_1_v2',
      driver: 'local',
      mountpoint: '/var/lib/docker/volumes/northwind_enterprise_billing_reconciliation_persistent_event_store_volume_eu_central_1_v2/_data',
      created_at: '1970-01-01T00:00:00Z',
      project_slug: 'northwind-enterprise-billing-reconciliation-eu-central-1',
      attached_containers: [
        'rustops-northwind-enterprise-billing-reconciliation-primary-1',
        'rustops-northwind-enterprise-billing-reconciliation-worker-1',
        'rustops-northwind-enterprise-billing-reconciliation-worker-2',
        'rustops-northwind-enterprise-billing-reconciliation-backup-sidecar-1',
      ],
      mount_paths: [
        '/var/lib/northwind/event-store/primary-partition',
        '/var/lib/northwind/event-store/wal-archive',
        '/mnt/backups/snapshots/readonly',
      ],
      size_bytes: 4_829_104_920_576,
      orphaned: true,
      persistent_protected: true,
      backup_count: 1284,
      last_backup_at: '2026-12-15T02:00:00Z',
    },
    {
      name: 'v',
      driver: 'local',
      mountpoint: '/v',
      created_at: null,
      project_slug: null,
      attached_containers: [],
      mount_paths: [],
      size_bytes: null,
      orphaned: false,
      persistent_protected: false,
      backup_count: 1,
      last_backup_at: null,
    },
    {
      name: '9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f9f8e7d6c5b4a4c3d8e2f1a0b9c8d7e6f',
      driver: 'local',
      mountpoint: '/var/lib/docker/volumes/9f8e7d6c/_data',
      created_at: '2026-12-31T23:59:59Z',
      project_slug: '🦊-app',
      attached_containers: ['container-a'],
      mount_paths: ['/data'],
      size_bytes: 0,
      orphaned: true,
      persistent_protected: false,
      backup_count: 0,
      last_backup_at: null,
    },
  ];
  return {
    volumes: worstVols,
    backups: [
      {
        filename: 'Q4_Board_Billing_Archive_northwind_enterprise_reconciliation_v12_[verified_by_ops]-20261215T103000Z.tar.gz',
        volume_name: 'northwind_enterprise_billing_reconciliation_persistent_event_store_volume_eu_central_1_v2',
        project_slug: 'northwind-enterprise-billing-reconciliation-eu-central-1',
        size_bytes: 98_420_100_000,
        sha256_hex: '9f8e7d6c5b4a',
        created_at: '2026-12-15T02:00:00Z',
      },
    ],
    cleanup: { orphaned_volumes: [worstVols[2]], reclaimable_bytes: 0, protected_skipped_count: 1 },
  };
}

function makeTopology(mode: BreakMode): TopologyGraph {
  if (mode === 'empty') {
    return { nodes: [], edges: [], diagnostics: [] };
  }
  const demoGraph: TopologyGraph = {
    nodes: [
      { id: 'proj:loopy-drive', kind: 'project', label: 'Loopy Drive', health: 'healthy', project_slug: 'loopy-drive', stack_slug: 'loopy', detail: 'port 8040 · rustops-stack-loopy' },
      { id: 'proj:selfl8-server', kind: 'project', label: 'SELF Server', health: 'healthy', project_slug: 'selfl8-server', stack_slug: 'loopy', detail: 'port 8051 · alias selfl8' },
      { id: 'infra:postgres', kind: 'postgres', label: 'Shared PostgreSQL', health: 'healthy', project_slug: null, stack_slug: null, detail: 'rustops-postgres (rustops-shared)' },
      { id: 'svc:selfl8-server:cache', kind: 'redis', label: 'cache (Unix Redis)', health: 'healthy', project_slug: 'selfl8-server', stack_slug: 'loopy', detail: '64mb · allkeys-lru · private' },
      { id: 'vol:plugins_storage', kind: 'volume', label: 'plugins_storage', health: 'healthy', project_slug: 'selfl8-server', stack_slug: 'loopy', detail: '/app/plugins_storage' },
    ],
    edges: [
      { from: 'proj:loopy-drive', to: 'proj:selfl8-server', relation: 'private_api', required: true },
      { from: 'proj:selfl8-server', to: 'infra:postgres', relation: 'database', required: true },
      { from: 'proj:selfl8-server', to: 'svc:selfl8-server:cache', relation: 'unix_socket', required: false },
      { from: 'proj:selfl8-server', to: 'vol:plugins_storage', relation: 'volume_mount', required: true },
    ],
    diagnostics: [],
  };
  if (mode === 'demo') return demoGraph;
  if (mode === 'one') {
    return { nodes: [demoGraph.nodes[0]], edges: [], diagnostics: [] };
  }
  if (mode === 'huge') {
    const nodes = Array.from({ length: 1000 }, (_, i) => ({
      id: `svc:shard-${i}`,
      kind: i % 4 === 0 ? 'project' : i % 4 === 1 ? 'redis' : i % 4 === 2 ? 'postgres' : 'volume',
      label: `service-node-${String(i + 1).padStart(4, '0')}`,
      health: i % 10 === 0 ? 'degraded' : 'healthy',
      project_slug: `proj-${i}`,
      stack_slug: 'prod',
      detail: `rustops-stack-prod · shard ${i + 1}`,
    }));
    const edges = Array.from({ length: 1000 }, (_, i) => ({
      from: `svc:shard-${i}`,
      to: `svc:shard-${(i + 1) % 1000}`,
      relation: 'depends_on',
      required: i % 2 === 0,
    }));
    return { nodes, edges, diagnostics: [] };
  }

  return {
    nodes: [
      {
        id: 'proj:northwind-enterprise-billing-reconciliation-eu-central-1',
        kind: 'project',
        label: 'Aleksandra Wiśniewska-Kowalczyk — Northwind Enterprise Billing Reconciliation API (EU-Central-1)',
        health: 'degraded',
        project_slug: 'northwind-enterprise-billing-reconciliation-eu-central-1',
        stack_slug: 'northwind-prod',
        detail: 'ghcr.io/northwind-industries-holdings-platform/billing-reconciliation:2026.12.15-rc.4 · 127.0.0.1:18051',
      },
      {
        id: 'svc:x',
        kind: 'compose_service',
        label: 'J',
        health: 'missing',
        project_slug: null,
        stack_slug: null,
        detail: null,
      },
      {
        id: 'infra:redis:northwind-session-store-very-long-identifier',
        kind: 'redis',
        label: 'نور الهدى عبد الرحمن — Benachrichtigungseinstellungen',
        health: 'unknown',
        project_slug: 'northwind',
        stack_slug: null,
        detail: '/var/run/northwind-enterprise-session-cache-primary/sockets/valkey-private.sock',
      },
      {
        id: 'ext:webhook',
        kind: 'external',
        label: 'bartholomew.fitzgerald@northwind-industries-holdings.example.com',
        health: 'healthy',
        project_slug: null,
        stack_slug: null,
        detail: 'https://example.com/workspaces/acme/projects/q3-launch/docs/9f8e7d6c5b4a?tab=comments&filter=unresolved',
      },
    ],
    edges: [
      {
        from: 'proj:northwind-enterprise-billing-reconciliation-eu-central-1',
        to: 'infra:redis:northwind-session-store-very-long-identifier',
        relation: 'private_unix_socket_cache_dependency',
        required: false,
      },
      {
        from: 'proj:northwind-enterprise-billing-reconciliation-eu-central-1',
        to: 'ext:webhook',
        relation: 'outbound_https_webhook_delivery',
        required: true,
      },
    ],
    diagnostics: [
      {
        severity: 'warning',
        code: 'NETWORK_SIDECAR_DRIFT_DETECTED',
        message:
          'Sidecar container rustops-northwind-enterprise-session-cache-primary-eu-central-1 was manually attached to rustops-shared outside RustOps manifest policy; disconnect or explicitly authorize via Private Consumer Connectivity.',
        node_id: 'infra:redis:northwind-session-store-very-long-identifier',
      },
    ],
  };
}

function makeMonitoring(mode: BreakMode): {
  points: MetricSamplePoint[];
  recent_recoveries: RecoveryHistoryEntry[];
} {
  if (mode === 'empty') {
    return { points: [], recent_recoveries: [] };
  }
  const now = Math.floor(Date.now() / 1000);
  const demoPoints: MetricSamplePoint[] = Array.from({ length: 12 }, (_, i) => ({
    scope: 'host',
    entity_id: 'local',
    bucket_secs: 300,
    ts_epoch: now - (11 - i) * 300,
    cpu_pct: 12 + (i % 5) * 4,
    mem_bytes: (1450 + i * 25) * 1024 * 1024,
    swap_bytes: 120 * 1024 * 1024,
    disk_pct: 41.2,
    net_rx_bytes: (120 + i * 15) * 1024 * 1024,
    net_tx_bytes: (85 + i * 10) * 1024 * 1024,
    restarts: 0,
    deploy_duration_ms: 14_200,
    availability_pct: 100.0,
    db_connections: 6,
    redis_hit_rate: 94.8,
  }));

  if (mode === 'demo') {
    return {
      points: demoPoints,
      recent_recoveries: [
        {
          id: 'rec-1',
          project_id: DEMO_PROJECT.id,
          service_name: 'cache',
          trigger_reason: 'redis_ping_timeout',
          action_taken: 'restart',
          attempt_number: 1,
          oom_detected: false,
          crash_loop_detected: false,
          succeeded: true,
          detail: 'Container recovered after 1.4s',
          created_at: '2026-12-15T09:45:00Z',
        },
      ],
    };
  }
  if (mode === 'one') {
    return { points: [demoPoints[0]], recent_recoveries: [] };
  }
  if (mode === 'huge') {
    return {
      points: Array.from({ length: 1000 }, (_, i) => ({
        ...demoPoints[i % demoPoints.length],
        ts_epoch: now - (1000 - i) * 60,
        cpu_pct: 5 + ((i * 7) % 90),
      })),
      recent_recoveries: Array.from({ length: 200 }, (_, i) => ({
        id: `rec-${i}`,
        project_id: DEMO_PROJECT.id,
        service_name: `worker-${i}`,
        trigger_reason: 'healthcheck_failed',
        action_taken: 'restart',
        attempt_number: (i % 3) + 1,
        oom_detected: i % 5 === 0,
        crash_loop_detected: i % 11 === 0,
        succeeded: i % 4 !== 0,
        detail: `Recovery event #${i + 1}`,
        created_at: '2026-12-15T09:45:00Z',
      })),
    };
  }

  return {
    points: [
      {
        scope: 'host',
        entity_id: 'local',
        bucket_secs: 60,
        ts_epoch: now - 120,
        cpu_pct: 0,
        mem_bytes: 0,
        swap_bytes: 0,
        disk_pct: 99.94,
        net_rx_bytes: 9_876_543_210_987,
        net_tx_bytes: 8_765_432_109_876,
        restarts: 1284,
        deploy_duration_ms: 942_000,
        availability_pct: 142.5,
        db_connections: 12840,
        redis_hit_rate: 0.1 + 0.2,
      },
      {
        scope: 'host',
        entity_id: 'local',
        bucket_secs: 60,
        ts_epoch: now,
        cpu_pct: 198.7,
        mem_bytes: 1_942_000_000_000,
        swap_bytes: 842_000_000_000,
        disk_pct: 100.0,
        net_rx_bytes: 12_345_678_901_234,
        net_tx_bytes: 11_111_222_333_444,
        restarts: 1285,
        deploy_duration_ms: 1_284_000,
        availability_pct: -3.2,
        db_connections: 12849,
        redis_hit_rate: 99.99999,
      },
    ],
    recent_recoveries: [
      {
        id: 'rec-w1',
        project_id: DEMO_PROJECT.id,
        service_name: 'northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1',
        trigger_reason: 'oom_kill_and_crash_loop_backoff_exhausted',
        action_taken: 'cooldown_halted',
        attempt_number: 1284,
        oom_detected: true,
        crash_loop_detected: true,
        succeeded: false,
        detail:
          'Container killed by kernel OOM killer (exit 137) while handling webhook from https://example.com/workspaces/northwind/projects/q4-launch/docs/9f8e7d6c5b4a?tab=comments&filter=unresolved — operator notification sent to bartholomew.fitzgerald@northwind-industries-holdings.example.com',
        created_at: '1970-01-01T00:00:00Z',
      },
    ],
  };
}

function makeAlerts(mode: BreakMode): {
  channels: NotificationChannelView[];
  alerts: AlertEventView[];
  supported_events: string[];
} {
  const supported_events = [
    'deployment_succeeded',
    'deployment_failed',
    'rollback_executed',
    'container_stopped_unexpectedly',
    'crash_loop_detected',
    'out_of_memory',
    'disk_space_low',
    'database_unavailable',
    'redis_unavailable',
    'backup_failed',
    'ssl_expiring',
    'service_recovered',
  ];
  if (mode === 'empty') {
    return { channels: [], alerts: [], supported_events };
  }

  const demoCh: NotificationChannelView = {
    id: 'ch-1',
    name: 'Ops Telegram',
    kind: 'telegram',
    project_id: null,
    enabled: true,
    min_severity: 'warning',
    cooldown_secs: 300,
    events: supported_events,
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-01T00:00:00Z',
  };
  const demoAlert: AlertEventView = {
    id: 'al-1',
    dedup_key: 'dk-1',
    project_id: DEMO_PROJECT.id,
    service_name: 'cache',
    event_type: 'service_recovered',
    severity: 'info',
    title: 'SELF Server cache recovered',
    message: 'Unix socket Redis responded to PING in 0.4ms',
    state: 'resolved',
    delivery_status: 'delivered',
    last_sent_at: '2026-12-15T10:15:00Z',
    created_at: '2026-12-15T10:15:00Z',
    resolved_at: '2026-12-15T10:15:00Z',
  };

  if (mode === 'demo') {
    return { channels: [demoCh], alerts: [demoAlert], supported_events };
  }
  if (mode === 'one') {
    return {
      channels: [{ ...demoCh, events: ['out_of_memory'] }],
      alerts: [demoAlert],
      supported_events,
    };
  }
  if (mode === 'huge') {
    return {
      channels: Array.from({ length: 100 }, (_, i) => ({
        ...demoCh,
        id: `ch-${i}`,
        name: `Channel #${i + 1}`,
      })),
      alerts: Array.from({ length: 1000 }, (_, i) => ({
        ...demoAlert,
        id: `al-${i}`,
        dedup_key: `dk-${i}`,
        title: `Alert #${i + 1}: container restart detected`,
        state: i % 3 === 0 ? 'resolved' : 'firing',
      })),
      supported_events,
    };
  }

  return {
    channels: [
      {
        id: 'ch-w1',
        name: 'Aleksandra Wiśniewska-Kowalczyk — bartholomew.fitzgerald@northwind-industries-holdings.example.com (Benachrichtigungseinstellungen)',
        kind: 'email',
        project_id: DEMO_PROJECT.id,
        enabled: true,
        min_severity: 'critical',
        cooldown_secs: 86400,
        events: ['out_of_memory'],
        created_at: '2026-12-01T00:00:00Z',
        updated_at: '2026-12-01T00:00:00Z',
      },
      {
        id: 'ch-w2',
        name: '🦊 Đặng Thị Ngọc Hân — نور الهدى عبد الرحمن — <script>alert(1)</script>',
        kind: 'telegram',
        project_id: null,
        enabled: true,
        min_severity: 'info',
        cooldown_secs: 0,
        events: supported_events,
        created_at: '2026-12-01T00:00:00Z',
        updated_at: '2026-12-01T00:00:00Z',
      },
      {
        id: 'ch-w3',
        name: 'J',
        kind: 'webhook',
        project_id: null,
        enabled: false,
        min_severity: 'warning',
        cooldown_secs: 1,
        events: [],
        created_at: '2026-12-01T00:00:00Z',
        updated_at: '2026-12-01T00:00:00Z',
      },
    ],
    alerts: [
      {
        id: 'al-w1',
        dedup_key: 'dk-w1',
        project_id: DEMO_PROJECT.id,
        service_name: 'northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1',
        event_type: 'out_of_memory',
        severity: 'critical',
        title:
          'CRITICAL: northwind-enterprise-billing-reconciliation-webhook-ingestor-eu-central-1 OOMKilled 1,284 times (exit 137) — Benachrichtigungseinstellungen',
        message:
          'Failed webhook delivery to https://example.com/workspaces/northwind/projects/q4-launch/docs/9f8e7d6c5b4a?tab=comments&filter=unresolved for bartholomew.fitzgerald@northwind-industries-holdings.example.com — <script>alert(1)</script> — نور الهدى عبد الرحمن',
        state: 'firing',
        delivery_status: 'suppressed_cooldown_300s',
        last_sent_at: '1970-01-01T00:00:00Z',
        created_at: '1970-01-01T00:00:00Z',
        resolved_at: null,
      },
      {
        id: 'al-w2',
        dedup_key: 'dk-w2',
        project_id: null,
        service_name: null,
        event_type: 'ssl_expiring',
        severity: 'warning',
        title: 'Untitled',
        message: '',
        state: 'resolved',
        delivery_status: 'delivered',
        last_sent_at: '2026-12-31T23:59:59Z',
        created_at: '2026-12-31T23:59:59Z',
        resolved_at: '2026-12-31T23:59:59Z',
      },
    ],
    supported_events,
  };
}

let activeMode: BreakMode = 'demo';

export function setBreakMode(mode: BreakMode) {
  activeMode = mode;
}

export function installDevBreakFetchMock() {
  const originalFetch = window.fetch.bind(window);
  window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
    if (!urlStr.includes('/api/v1/')) {
      return originalFetch(input, init);
    }

    const jsonResp = (data: unknown, status = 200) =>
      new Response(JSON.stringify(data), {
        status,
        headers: { 'content-type': 'application/json' },
      });

    if (urlStr.includes('/runtime-services/') && urlStr.includes('/inspect')) {
      return jsonResp(makeInspect(activeMode));
    }
    if (urlStr.includes('/runtime-services/') && urlStr.includes('/action')) {
      return jsonResp({
        service_name: 'cache',
        action: 'restart',
        status: 'running',
        message: 'Restarted cache isolated (--no-deps)',
      });
    }
    if (urlStr.includes('/runtime-services')) {
      return jsonResp(makeRuntimeSnapshot(activeMode));
    }
    if (urlStr.includes('/manifest/preview')) {
      return jsonResp(makeConfigPreview(activeMode));
    }
    if (urlStr.includes('/logs')) {
      return jsonResp(makeLogs(activeMode));
    }
    if (urlStr.includes('/redis/metrics')) {
      return jsonResp(makeRedis(activeMode).metrics);
    }
    if (urlStr.includes('/redis/test')) {
      return jsonResp({
        reachable: true,
        latency_ms: activeMode === 'worst' ? 1284.5678 : 0.42,
        detail: 'PONG via Unix socket',
      });
    }
    if (urlStr.includes('/redis')) {
      const r = makeRedis(activeMode);
      return jsonResp({
        project_id: DEMO_PROJECT.id,
        project_slug: DEMO_PROJECT.slug,
        config: r.config,
        detected_compose_redis: r.detected_compose_redis,
      });
    }
    if (urlStr.includes('/deploy-policy')) {
      return jsonResp(makeDeploy(activeMode).policy);
    }
    if (urlStr.includes('/ci-runs')) {
      return jsonResp({ runs: makeDeploy(activeMode).runs });
    }
    if (urlStr.includes('/deploy/dry-run')) {
      return jsonResp(makeDeploy(activeMode).dryRun);
    }
    if (urlStr.includes('/volumes/cleanup-preview')) {
      return jsonResp(makeVolumes(activeMode).cleanup);
    }
    if (urlStr.includes('/volumes')) {
      const v = makeVolumes(activeMode);
      return jsonResp({ volumes: v.volumes, backups: v.backups });
    }
    if (urlStr.includes('/topology')) {
      return jsonResp(makeTopology(activeMode));
    }
    if (urlStr.includes('/metrics/history')) {
      const m = makeMonitoring(activeMode);
      return jsonResp({
        scope: 'host',
        entity_id: 'local',
        range: '1h',
        bucket_secs: 300,
        points: m.points,
        recent_recoveries: m.recent_recoveries,
      });
    }
    if (urlStr.includes('/alerts/channels')) {
      return jsonResp(makeAlerts(activeMode));
    }
    if (urlStr.includes('/domains')) {
      const domains =
        activeMode === 'empty'
          ? []
          : activeMode === 'worst'
            ? [
                {
                  id: 'dom-worst-1',
                  project_id: DEMO_PROJECT.id,
                  domain: 'billing-reconciliation-webhook-ingestor-eu-central-1.northwind-industries-holdings.example.com',
                  upstream: 'http://127.0.0.1:18080',
                  ssl_enabled: true,
                  ssl_mode: 'letsencrypt',
                  ssl_cert_path: null,
                  ssl_key_path: null,
                  force_https: true,
                  websocket: true,
                  proxy_buffering: false,
                  client_max_body_size: '50m',
                  proxy_read_timeout_secs: 60,
                  auto_managed: true,
                  config_path: '/etc/nginx/sites-enabled/northwind.conf',
                  owner: 'rustops',
                  state: 'active',
                  created_at: NOW_ISO,
                },
              ]
            : [
                {
                  id: 'dom-selfl8',
                  project_id: DEMO_PROJECT.id,
                  domain: 'selfl8.loopy.dev',
                  upstream: 'http://127.0.0.1:8051',
                  ssl_enabled: true,
                  ssl_mode: 'letsencrypt',
                  ssl_cert_path: null,
                  ssl_key_path: null,
                  force_https: true,
                  websocket: true,
                  proxy_buffering: false,
                  client_max_body_size: '25m',
                  proxy_read_timeout_secs: 60,
                  auto_managed: true,
                  config_path: '/etc/nginx/sites-enabled/selfl8.loopy.dev.conf',
                  owner: 'rustops',
                  state: 'active',
                  created_at: NOW_ISO,
                },
              ];
      return jsonResp({ domains });
    }

    return jsonResp({});
  };
}
