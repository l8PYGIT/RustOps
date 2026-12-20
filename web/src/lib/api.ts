export interface User {
  id: string;
  username: string;
  role: string;
}

export interface AuthResponse {
  user: User;
  csrf_token: string;
}

export interface HostInfoSnapshot {
  hostname: string;
  os_pretty: string;
  kernel: string;
  arch: string;
  cpu_count: number;
  mem_total_bytes: number;
  mem_available_bytes: number;
  swap_total_bytes: number;
  swap_used_bytes: number;
  disk_root_total_bytes: number;
  disk_root_used_bytes: number;
}

export interface PolicySummaryView {
  schema_version: number;
  loaded_from: string;
  strict_deny_mode: boolean;
  allow_systemd_count: number;
  allow_compose_roots: string[];
  build_enabled_on_host: boolean;
}

export interface AgentInfo {
  connected: boolean;
  version?: string | null;
  uptime_secs?: number | null;
  error?: string | null;
}

export interface SystemInfoResponse {
  agent: AgentInfo;
  host: HostInfoSnapshot | null;
  policy: PolicySummaryView | null;
  last_seen_at: string | null;
}

export interface SystemCheckResponse {
  job_id: string;
}

export interface SystemOptimizePayload {
  drop_caches?: boolean;
  clear_swap?: boolean;
  vacuum_journal?: boolean;
  target_swap_mb?: number | null;
  swappiness?: number | null;
  prune_docker_cache?: boolean;
  prune_unused_images?: boolean;
}

export interface SystemOptimizeReport {
  before: HostInfoSnapshot;
  after: HostInfoSnapshot;
  actions: string[];
  warnings: string[];
  swappiness: number | null;
}

export interface SystemOptimizeResponse {
  report: SystemOptimizeReport;
  ram_reclaimed_bytes: number;
  swap_freed_bytes: number;
  disk_reclaimed_bytes?: number;
}

export interface UpdateCheckResponse {
  current_version: string;
  latest_version: string;
  latest_tag: string;
  update_available: boolean;
  release_url: string;
  release_notes: string | null;
  published_at: string | null;
  checked_at: string;
}

export interface ApplyUpdateResponse {
  ok: boolean;
  target_tag: string;
  restarted: boolean;
  message: string;
}

export type JobState =
  | 'queued'
  | 'leased'
  | 'running'
  | 'reconciling'
  | 'succeeded'
  | 'failed'
  | 'cancelled';

export interface JobRecord {
  id: string;
  kind: string;
  target_type: string | null;
  target_id: string | null;
  state: JobState;
  idempotency_key: string | null;
  payload_json: unknown;
  result_json: unknown | null;
  error_message: string | null;
  lease_owner: string | null;
  lease_expires_at: string | null;
  heartbeat_at: string | null;
  attempts: number;
  max_attempts: number;
  created_by: string;
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
}

export interface JobsListResponse {
  jobs: JobRecord[];
  total: number;
}

export interface JobResponse {
  job: JobRecord;
}

export interface AuditEntry {
  id: string;
  actor: string;
  actor_type: string;
  action: string;
  target_type: string | null;
  target_id: string | null;
  result: string;
  request_id: string;
  details_json: unknown;
  created_at: string;
}

export interface AuditListResponse {
  entries: AuditEntry[];
  total: number;
}

export interface ApiErrorEnvelope {
  error?: {
    code?: string;
    message?: string;
    request_id?: string;
  };
}

export class ApiClientError extends Error {
  status: number;
  code: string;
  requestId?: string;
  retryAfter?: string | null;

  constructor(
    status: number,
    code: string,
    message: string,
    requestId?: string,
    retryAfter?: string | null,
  ) {
    super(message);
    this.name = 'ApiClientError';
    this.status = status;
    this.code = code;
    this.requestId = requestId;
    this.retryAfter = retryAfter;
  }
}

let csrfToken: string | null = null;
let unauthorizedHandler: (() => void) | null = null;
const activeEventStreams = new Set<EventSource>();

export function closeAllEventStreams(): void {
  for (const es of activeEventStreams) {
    es.close();
  }
  activeEventStreams.clear();
}

export function setUnauthorizedHandler(handler: () => void): void {
  unauthorizedHandler = handler;
}

export function setCsrfToken(token: string | null): void {
  csrfToken = token;
}

export function readCsrfCookie(): string | null {
  if (typeof document === 'undefined') return null;
  const cookies = document.cookie ? document.cookie.split(';') : [];
  for (const part of cookies) {
    const idx = part.indexOf('=');
    if (idx === -1) continue;
    const name = part.slice(0, idx).trim();
    if (name === 'rustops_csrf') {
      return decodeURIComponent(part.slice(idx + 1).trim());
    }
  }
  return null;
}

function getEffectiveCsrfToken(): string | null {
  return csrfToken ?? readCsrfCookie();
}

const UNSAFE_METHODS = new Set(['POST', 'PUT', 'PATCH', 'DELETE']);

export async function apiFetch<T>(
  path: string,
  init: RequestInit = {},
  options: { skipUnauthorizedCallback?: boolean } = {},
): Promise<T> {
  const method = (init.method ?? 'GET').toUpperCase();
  const headers = new Headers(init.headers);

  if (init.body !== undefined && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }

  if (UNSAFE_METHODS.has(method)) {
    const token = getEffectiveCsrfToken();
    if (token) {
      headers.set('X-RustOps-CSRF', token);
    }
  }

  const response = await fetch(path, {
    ...init,
    method,
    headers,
    credentials: 'same-origin',
  });

  const requestId = response.headers.get('X-Request-Id') ?? undefined;
  const retryAfter = response.headers.get('Retry-After');

  if (!response.ok) {
    let code = `http_${response.status}`;
    let message = response.statusText || `Request failed with status ${response.status}`;
    let bodyRequestId = requestId;

    try {
      const text = await response.text();
      if (text) {
        const parsed = JSON.parse(text) as ApiErrorEnvelope;
        if (parsed?.error) {
          code = parsed.error.code ?? code;
          message = parsed.error.message ?? message;
          bodyRequestId = parsed.error.request_id ?? bodyRequestId;
        }
      }
    } catch {
      // Keep status fallback when response is non-JSON.
    }

    if (response.status === 401) {
      csrfToken = null;
      closeAllEventStreams();
      if (!options.skipUnauthorizedCallback && unauthorizedHandler) {
        unauthorizedHandler();
      }
    }

    throw new ApiClientError(response.status, code, message, bodyRequestId, retryAfter);
  }

  if (response.status === 204) {
    return undefined as T;
  }

  return (await response.json()) as T;
}

export async function getMe(): Promise<AuthResponse> {
  const data = await apiFetch<AuthResponse>('/api/v1/auth/me', {}, { skipUnauthorizedCallback: true });
  csrfToken = data.csrf_token;
  return data;
}

export async function login(username: string, password: string): Promise<AuthResponse> {
  const data = await apiFetch<AuthResponse>(
    '/api/v1/auth/login',
    {
      method: 'POST',
      body: JSON.stringify({ username, password }),
    },
    { skipUnauthorizedCallback: true },
  );
  csrfToken = data.csrf_token;
  return data;
}

export async function logout(): Promise<void> {
  closeAllEventStreams();
  try {
    await apiFetch<{ ok: boolean }>('/api/v1/auth/logout', {
      method: 'POST',
      body: JSON.stringify({}),
    });
  } finally {
    csrfToken = null;
  }
}

export type SseStatus = 'connected' | 'reconnecting' | 'disconnected';
export type SseEventType =
  | 'host.metrics'
  | 'job.updated'
  | 'audit.created'
  | 'discovery.updated'
  | 'service.updated'
  | 'deployment.updated'
  | 'supervisor.updated';
export type SseSubscribe = (eventType: SseEventType, listener: (data: string) => void) => () => void;

export function isAbortError(err: unknown): boolean {
  return err instanceof DOMException
    ? err.name === 'AbortError'
    : err instanceof Error && err.name === 'AbortError';
}

export async function getSystemInfo(signal?: AbortSignal): Promise<SystemInfoResponse> {
  return apiFetch<SystemInfoResponse>('/api/v1/system/info', { signal });
}

export async function runSystemCheck(idempotencyKey?: string): Promise<SystemCheckResponse> {
  return apiFetch<SystemCheckResponse>('/api/v1/system/check', {
    method: 'POST',
    body: JSON.stringify(idempotencyKey ? { idempotency_key: idempotencyKey } : {}),
  });
}

export async function optimizeSystem(
  payload: SystemOptimizePayload = {},
): Promise<SystemOptimizeResponse> {
  return apiFetch<SystemOptimizeResponse>('/api/v1/system/optimize', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function checkForUpdates(signal?: AbortSignal): Promise<UpdateCheckResponse> {
  return apiFetch<UpdateCheckResponse>('/api/v1/system/update/check', { signal });
}

export async function applySystemUpdate(targetTag?: string): Promise<ApplyUpdateResponse> {
  return apiFetch<ApplyUpdateResponse>('/api/v1/system/update/apply', {
    method: 'POST',
    body: JSON.stringify(targetTag ? { target_tag: targetTag } : {}),
  });
}

export async function checkHealth(): Promise<{ status: string; version?: string }> {
  return apiFetch<{ status: string; version?: string }>(
    '/api/v1/health',
    { cache: 'no-store' },
    { skipUnauthorizedCallback: true },
  );
}

export async function listJobs(
  limit = 50,
  offset = 0,
  signal?: AbortSignal,
): Promise<JobsListResponse> {
  const params = new URLSearchParams({
    limit: String(limit),
    offset: String(offset),
  });
  return apiFetch<JobsListResponse>(`/api/v1/jobs?${params.toString()}`, { signal });
}

export async function cancelJob(jobId: string): Promise<JobResponse> {
  return apiFetch<JobResponse>(`/api/v1/jobs/${encodeURIComponent(jobId)}/cancel`, {
    method: 'POST',
    body: JSON.stringify({}),
  });
}

export interface DiscoveryItem {
  id: string;
  external_id: string;
  runtime: 'docker' | 'compose' | 'systemd' | 'python' | 'supervisor' | 'native';
  name: string;
  status: 'running' | 'stopped' | 'failed' | 'degraded' | 'unknown';
  ownership: 'discovered' | 'adopted' | 'managed' | 'external' | 'archived';
  working_dir: string | null;
  ports: number[];
  evidence: string[];
  confidence: 'high' | 'medium' | 'low';
  metadata_json: unknown;
  last_seen_at: string;
}

export interface DependencyEdge {
  id: string;
  source_type: string;
  source_id: string;
  target_type: string;
  target_id: string;
  relation: string;
  evidence: string[];
  confidence: 'high' | 'medium' | 'low';
  created_at: string;
}

export interface DiscoveryResultsResponse {
  items: DiscoveryItem[];
  dependencies: DependencyEdge[];
  total: number;
  last_seen_at?: string | null;
  last_scan_at?: string | null;
}

export async function triggerDiscoveryScan(): Promise<SystemCheckResponse> {
  return apiFetch<SystemCheckResponse>('/api/v1/discovery/scan', {
    method: 'POST',
    body: JSON.stringify({}),
  });
}

export async function getDiscoveryResults(
  runtime?: string,
  signal?: AbortSignal,
): Promise<DiscoveryResultsResponse> {
  const qs = runtime ? `?runtime=${encodeURIComponent(runtime)}` : '';
  return apiFetch<DiscoveryResultsResponse>(`/api/v1/discovery/results${qs}`, { signal });
}

export interface ServiceRecordView {
  id: string;
  project_id: string | null;
  runtime: 'docker' | 'compose' | 'systemd' | 'python' | 'supervisor' | 'native';
  external_id: string;
  name: string;
  ownership: 'discovered' | 'adopted' | 'managed' | 'external' | 'archived';
  status: 'running' | 'stopped' | 'failed' | 'degraded' | 'unknown';
  metadata_json: unknown;
  last_seen_at: string;
}

export interface ServicesListResponse {
  services: ServiceRecordView[];
  total: number;
}

export interface ServiceLogsResponse {
  service_id: string;
  logs: {
    entries: Array<{ timestamp: string | null; stream: string; line: string }>;
    next_cursor: string | null;
    truncated: boolean;
  };
}

export interface ServiceMetricsResponse {
  service_id: string;
  metrics: {
    cpu_percent: number | null;
    memory_bytes: number | null;
    pids: number | null;
    uptime_secs: number | null;
  };
}

export async function listServices(signal?: AbortSignal): Promise<ServicesListResponse> {
  return apiFetch<ServicesListResponse>('/api/v1/services', { signal });
}

export async function adoptService(id: string): Promise<{ service: ServiceRecordView }> {
  return apiFetch<{ service: ServiceRecordView }>(
    `/api/v1/services/${encodeURIComponent(id)}/adopt`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function serviceAction(
  id: string,
  action: 'start' | 'stop' | 'restart',
): Promise<{ service: ServiceRecordView; message: string }> {
  return apiFetch<{ service: ServiceRecordView; message: string }>(
    `/api/v1/services/${encodeURIComponent(id)}/${action}`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function getServiceLogs(
  id: string,
  limit = 100,
  signal?: AbortSignal,
): Promise<ServiceLogsResponse> {
  return apiFetch<ServiceLogsResponse>(
    `/api/v1/services/${encodeURIComponent(id)}/logs?limit=${limit}`,
    { signal },
  );
}

export async function getServiceMetrics(
  id: string,
  signal?: AbortSignal,
): Promise<ServiceMetricsResponse> {
  return apiFetch<ServiceMetricsResponse>(
    `/api/v1/services/${encodeURIComponent(id)}/metrics`,
    { signal },
  );
}

export interface CredentialView {
  id: string;
  name: string;
  provider: 'github' | 'gitlab' | 'gitea' | 'generic' | string;
  kind: string;
  username: string | null;
  key_version: number;
  projects_count: number;
  created_by: string;
  created_at: string;
  updated_at: string;
}

export async function listCredentials(
  signal?: AbortSignal,
): Promise<{ credentials: CredentialView[]; total: number }> {
  return apiFetch<{ credentials: CredentialView[]; total: number }>('/api/v1/credentials', {
    signal,
  });
}

export async function createCredential(payload: {
  name: string;
  provider: string;
  username?: string;
  secret: string;
}): Promise<{ credential: CredentialView }> {
  return apiFetch<{ credential: CredentialView }>('/api/v1/credentials', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function updateCredential(
  id: string,
  payload: { name?: string; username?: string; secret?: string },
): Promise<{ credential: CredentialView }> {
  return apiFetch<{ credential: CredentialView }>(
    `/api/v1/credentials/${encodeURIComponent(id)}`,
    {
      method: 'PATCH',
      body: JSON.stringify(payload),
    },
  );
}

export interface RemoteRepoView {
  full_name: string;
  name: string;
  clone_url: string;
  default_branch: string;
  private: boolean;
  description: string | null;
  updated_at: string | null;
}

export async function listCredentialRepos(
  id: string,
  signal?: AbortSignal,
): Promise<{ provider: string; repos: RemoteRepoView[]; total: number }> {
  return apiFetch<{ provider: string; repos: RemoteRepoView[]; total: number }>(
    `/api/v1/credentials/${encodeURIComponent(id)}/repos`,
    { signal },
  );
}

export async function deleteCredential(id: string): Promise<{ deleted: boolean }> {
  return apiFetch<{ deleted: boolean }>(`/api/v1/credentials/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  });
}

export async function revealCredential(
  id: string,
): Promise<{ id: string; secret: string; key_version: number }> {
  return apiFetch<{ id: string; secret: string; key_version: number }>(
    `/api/v1/credentials/${encodeURIComponent(id)}/reveal`,
    {
      method: 'POST',
    },
  );
}

export interface RegistryCredentialView {
  id: string;
  name: string;
  registry: string;
  username: string;
  key_version: number;
  is_default: boolean;
  projects_count: number;
  created_by: string;
  created_at: string;
  updated_at: string;
}

export async function listRegistryCredentials(
  signal?: AbortSignal,
): Promise<{ registry_credentials: RegistryCredentialView[]; total: number }> {
  return apiFetch<{ registry_credentials: RegistryCredentialView[]; total: number }>(
    '/api/v1/registry-credentials',
    { signal },
  );
}

export async function createRegistryCredential(payload: {
  name: string;
  registry: string;
  username: string;
  password_or_token: string;
  is_default?: boolean;
}): Promise<{ registry_credential: RegistryCredentialView }> {
  return apiFetch<{ registry_credential: RegistryCredentialView }>(
    '/api/v1/registry-credentials',
    {
      method: 'POST',
      body: JSON.stringify(payload),
    },
  );
}

export async function updateRegistryCredential(
  id: string,
  payload: {
    name?: string;
    registry?: string;
    username?: string;
    password_or_token?: string;
    is_default?: boolean;
  },
): Promise<{ registry_credential: RegistryCredentialView }> {
  return apiFetch<{ registry_credential: RegistryCredentialView }>(
    `/api/v1/registry-credentials/${encodeURIComponent(id)}`,
    {
      method: 'PATCH',
      body: JSON.stringify(payload),
    },
  );
}

export async function deleteRegistryCredential(id: string): Promise<{ deleted: boolean }> {
  return apiFetch<{ deleted: boolean }>(
    `/api/v1/registry-credentials/${encodeURIComponent(id)}`,
    {
      method: 'DELETE',
    },
  );
}

export async function revealRegistryCredential(
  id: string,
): Promise<{ id: string; password_or_token: string; key_version: number }> {
  return apiFetch<{ id: string; password_or_token: string; key_version: number }>(
    `/api/v1/registry-credentials/${encodeURIComponent(id)}/reveal`,
    {
      method: 'POST',
    },
  );
}

export type ProjectDbMode =
  | 'auto'
  | 'none'
  | 'shared_postgres'
  | 'dedicated_postgres'
  | 'sqlite'
  | 'external';

export type SqliteUrlFormat = 'file' | 'sqlite' | 'sqlalchemy' | 'raw';

export interface StackComponent {
  name: string;
  context?: string | null;
  dockerfile?: string | null;
  image?: string | null;
  port?: number | null;
  container_port?: number | null;
  command: string[];
  volumes: string[];
  depends_on: string[];
  primary: boolean;
}

export interface ProjectView {
  id: string;
  slug: string;
  name: string;
  ownership: string;
  working_dir: string;
  repository_url: string | null;
  branch: string | null;
  runtime: string;
  port: number | null;
  auto_deploy: boolean;
  compose_file: string | null;
  healthcheck_path: string | null;
  credential_id: string | null;
  registry_credential_id: string | null;
  reuse_git_credential_for_ghcr: boolean;
  db_mode: ProjectDbMode;
  db_env_key: string | null;
  sqlite_format: SqliteUrlFormat | null;
  shared_network: boolean;
  network_alias: string | null;
  migrate_command: string | null;
  stack_services: StackComponent[];
  stack_id: string | null;
  deploy_order: number;
  active_env_fingerprint: string | null;
  created_at?: string;
  updated_at?: string;
}

export interface SecretMetadataView {
  id: string;
  project_id: string;
  key: string;
  key_version: number;
  updated_at: string;
}

export interface ProjectDetailResponse {
  project: ProjectView;
  credential: CredentialView | null;
  deployments: DeploymentView[];
  secrets: SecretMetadataView[];
  domains: DomainView[];
  has_git_token: boolean;
  has_webhook_secret: boolean;
  webhook_path: string;
}

export interface CreateProjectPayload {
  slug: string;
  name: string;
  working_dir?: string;
  repository_url?: string;
  branch?: string;
  runtime?: string;
  port?: number;
  auto_deploy?: boolean;
  compose_file?: string;
  healthcheck_path?: string;
  credential_id?: string;
  registry_credential_id?: string;
  reuse_git_credential_for_ghcr?: boolean;
  git_token?: string;
  db_mode?: ProjectDbMode;
  db_env_key?: string;
  sqlite_format?: SqliteUrlFormat;
  shared_network?: boolean;
  network_alias?: string;
  migrate_command?: string;
  stack_services?: StackComponent[];
  stack_id?: string;
  deploy_order?: number;
}

export interface UpdateProjectPayload {
  name?: string;
  repository_url?: string;
  branch?: string;
  runtime?: string;
  port?: number;
  clear_port?: boolean;
  auto_deploy?: boolean;
  compose_file?: string;
  healthcheck_path?: string;
  credential_id?: string;
  clear_credential?: boolean;
  registry_credential_id?: string;
  clear_registry_credential?: boolean;
  reuse_git_credential_for_ghcr?: boolean;
  git_token?: string;
  db_mode?: ProjectDbMode;
  db_env_key?: string;
  sqlite_format?: SqliteUrlFormat;
  shared_network?: boolean;
  network_alias?: string;
  migrate_command?: string;
  stack_services?: StackComponent[];
  stack_id?: string;
  clear_stack?: boolean;
  deploy_order?: number;
}

export interface DeploymentView {
  id: string;
  project_id: string;
  release_id: string;
  commit_sha: string | null;
  artifact_digest: string | null;
  previous_release_id: string | null;
  state: string;
  health_result: string | null;
  error_message: string | null;
  build_log: string | null;
  created_by: string;
  created_at: string;
  finished_at: string | null;
}

export async function listProjects(signal?: AbortSignal): Promise<{ projects: ProjectView[] }> {
  return apiFetch<{ projects: ProjectView[] }>('/api/v1/projects', { signal });
}

export async function getProject(
  idOrSlug: string,
  signal?: AbortSignal,
): Promise<ProjectDetailResponse> {
  return apiFetch<ProjectDetailResponse>(
    `/api/v1/projects/${encodeURIComponent(idOrSlug)}`,
    { signal },
  );
}

export async function createProject(
  payload: CreateProjectPayload,
): Promise<{ project: ProjectView }> {
  return apiFetch<{ project: ProjectView }>('/api/v1/projects', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function updateProject(
  idOrSlug: string,
  payload: UpdateProjectPayload,
): Promise<{ project: ProjectView }> {
  return apiFetch<{ project: ProjectView }>(
    `/api/v1/projects/${encodeURIComponent(idOrSlug)}`,
    {
      method: 'PATCH',
      body: JSON.stringify(payload),
    },
  );
}

export async function deleteProject(idOrSlug: string): Promise<{ deleted: boolean }> {
  return apiFetch<{ deleted: boolean }>(
    `/api/v1/projects/${encodeURIComponent(idOrSlug)}`,
    { method: 'DELETE' },
  );
}

export async function setProjectSecret(
  idOrSlug: string,
  key: string,
  value: string,
): Promise<{ secret: SecretMetadataView }> {
  return apiFetch<{ secret: SecretMetadataView }>(
    `/api/v1/projects/${encodeURIComponent(idOrSlug)}/secrets`,
    {
      method: 'POST',
      body: JSON.stringify({ key, value }),
    },
  );
}

export async function getProjectDotenv(
  idOrSlug: string,
): Promise<{ dotenv: string; count: number }> {
  return apiFetch<{ dotenv: string; count: number }>(
    `/api/v1/projects/${encodeURIComponent(idOrSlug)}/secrets/dotenv`,
  );
}

export async function bulkSetProjectSecrets(
  idOrSlug: string,
  dotenv: string,
  replaceAll = false,
): Promise<{
  imported: number;
  deleted: number;
  keys: string[];
  deleted_keys: string[];
  secrets: SecretMetadataView[];
}> {
  return apiFetch<{
    imported: number;
    deleted: number;
    keys: string[];
    deleted_keys: string[];
    secrets: SecretMetadataView[];
  }>(`/api/v1/projects/${encodeURIComponent(idOrSlug)}/secrets/bulk`, {
    method: 'POST',
    body: JSON.stringify({ dotenv, replace_all: replaceAll }),
  });
}

export async function deleteProjectSecret(
  idOrSlug: string,
  key: string,
): Promise<{ deleted: boolean }> {
  return apiFetch<{ deleted: boolean }>(
    `/api/v1/projects/${encodeURIComponent(idOrSlug)}/secrets/${encodeURIComponent(key)}`,
    { method: 'DELETE' },
  );
}

// --- App Stacks 2.0 & Project Lifecycle ---

export type StackNetworkMode = 'isolated' | 'shared';
export type StackDeployMode = 'smart' | 'force';
export type ProjectLifecycleAction = 'start' | 'stop' | 'restart';

export interface StackRecordView {
  id: string;
  slug: string;
  name: string;
  description: string | null;
  network_mode: StackNetworkMode;
  created_at: string;
  updated_at: string;
}

export interface StackSecretMetadataView {
  id: string;
  stack_id: string;
  key: string;
  key_version: number;
  updated_at: string;
}

export interface DetectedTopologyEdge {
  from_project_id: string;
  from_slug: string;
  to_project_id: string;
  to_slug: string;
  to_alias: string;
  properties: string[];
}

export interface AvailableReferenceChip {
  expression: string;
  label: string;
  category: 'network' | 'domain' | 'peer_secret' | 'shared' | string;
  target_alias: string;
  preview: string | null;
  is_secret: boolean;
}

export interface StackDeployStepResult {
  project_id: string;
  slug: string;
  name: string;
  alias: string;
  deploy_order: number;
  status: 'queued' | 'checking' | 'deploying' | 'skipped' | 'succeeded' | 'failed' | 'aborted' | string;
  deployment_id: string | null;
  reason: string | null;
  duration_ms: number | null;
}

export interface StackDeployJobView {
  id: string;
  kind: string;
  state: string;
  error_message: string | null;
  created_at: string;
  finished_at: string | null;
  result_json: {
    stack_id?: string;
    stack_slug?: string;
    mode?: string;
    deployed?: number;
    skipped?: number;
    total?: number;
    steps?: StackDeployStepResult[];
  } | null;
}

export interface StackMemberSummaryView {
  project: ProjectView;
  effective_alias: string;
  latest_deployment_state: string | null;
  latest_commit_sha: string | null;
  stale_env: boolean;
  env_error: string | null;
}

export interface StackOverviewView {
  stack: StackRecordView;
  network_name: string;
  secret_count: number;
  members: StackMemberSummaryView[];
  topology_edges: DetectedTopologyEdge[];
  latest_deploy_job: StackDeployJobView | null;
}

export interface ProjectEnvReferencesView {
  stack_id: string | null;
  stack_slug: string | null;
  stack_name: string | null;
  network_name: string | null;
  effective_alias: string;
  stale_env: boolean;
  env_error: string | null;
  inherited_keys: string[];
  overridden_keys: string[];
  chips: AvailableReferenceChip[];
  edges: DetectedTopologyEdge[];
}

export interface StackMemberAssignment {
  project_id: string;
  deploy_order: number;
}

export interface StackLifecycleResponse {
  stack_id: string;
  slug: string;
  action: ProjectLifecycleAction;
  succeeded: number;
  failed: number;
  results: Array<{
    project_id: string;
    slug: string;
    deploy_order: number;
    ok: boolean;
    status: string;
    message: string;
  }>;
}

export async function listStacks(
  signal?: AbortSignal,
): Promise<{ stacks: StackOverviewView[]; total: number }> {
  return apiFetch<{ stacks: StackOverviewView[]; total: number }>('/api/v1/stacks', { signal });
}

export async function createStack(payload: {
  slug: string;
  name: string;
  description?: string;
  network_mode?: StackNetworkMode;
  members?: StackMemberAssignment[];
}): Promise<{ stack: StackOverviewView }> {
  return apiFetch<{ stack: StackOverviewView }>('/api/v1/stacks', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function updateStack(
  idOrSlug: string,
  payload: {
    name?: string;
    description?: string;
    clear_description?: boolean;
    network_mode?: StackNetworkMode;
  },
): Promise<{ stack: StackOverviewView }> {
  return apiFetch<{ stack: StackOverviewView }>(
    `/api/v1/stacks/${encodeURIComponent(idOrSlug)}`,
    {
      method: 'PATCH',
      body: JSON.stringify(payload),
    },
  );
}

export async function deleteStack(
  idOrSlug: string,
): Promise<{ deleted: boolean; slug: string; network_cleanup: string | null }> {
  return apiFetch<{ deleted: boolean; slug: string; network_cleanup: string | null }>(
    `/api/v1/stacks/${encodeURIComponent(idOrSlug)}`,
    { method: 'DELETE' },
  );
}

export async function setStackMembers(
  idOrSlug: string,
  members: StackMemberAssignment[],
): Promise<{ stack: StackOverviewView }> {
  return apiFetch<{ stack: StackOverviewView }>(
    `/api/v1/stacks/${encodeURIComponent(idOrSlug)}/members`,
    {
      method: 'PUT',
      body: JSON.stringify({ members }),
    },
  );
}

export async function triggerStackDeploy(
  idOrSlug: string,
  mode: StackDeployMode = 'smart',
): Promise<{ job_id: string; stack_id: string; mode: StackDeployMode }> {
  return apiFetch<{ job_id: string; stack_id: string; mode: StackDeployMode }>(
    `/api/v1/stacks/${encodeURIComponent(idOrSlug)}/deploy`,
    {
      method: 'POST',
      body: JSON.stringify({ mode }),
    },
  );
}

export async function runStackLifecycle(
  idOrSlug: string,
  action: ProjectLifecycleAction,
): Promise<StackLifecycleResponse> {
  return apiFetch<StackLifecycleResponse>(
    `/api/v1/stacks/${encodeURIComponent(idOrSlug)}/${action}`,
    { method: 'POST' },
  );
}

export async function getStackDotenv(
  idOrSlug: string,
): Promise<{ dotenv: string; count: number }> {
  return apiFetch<{ dotenv: string; count: number }>(
    `/api/v1/stacks/${encodeURIComponent(idOrSlug)}/secrets/dotenv`,
  );
}

export async function bulkSetStackSecrets(
  idOrSlug: string,
  dotenv: string,
  replaceAll = false,
): Promise<{ imported: number; deleted: number; secrets: StackSecretMetadataView[] }> {
  return apiFetch<{ imported: number; deleted: number; secrets: StackSecretMetadataView[] }>(
    `/api/v1/stacks/${encodeURIComponent(idOrSlug)}/secrets/bulk`,
    {
      method: 'POST',
      body: JSON.stringify({ dotenv, replace_all: replaceAll }),
    },
  );
}

export async function runProjectLifecycle(
  idOrSlug: string,
  action: ProjectLifecycleAction,
): Promise<{ project_id: string; slug: string; action: string; status: string; message: string }> {
  return apiFetch<{
    project_id: string;
    slug: string;
    action: string;
    status: string;
    message: string;
  }>(`/api/v1/projects/${encodeURIComponent(idOrSlug)}/${action}`, { method: 'POST' });
}

export async function getProjectEnvReferences(
  idOrSlug: string,
  signal?: AbortSignal,
): Promise<ProjectEnvReferencesView> {
  return apiFetch<ProjectEnvReferencesView>(
    `/api/v1/projects/${encodeURIComponent(idOrSlug)}/env-references`,
    { signal },
  );
}

export async function generateWebhookSecret(
  idOrSlug: string,
): Promise<{ webhook_secret: string; webhook_path: string }> {
  return apiFetch<{ webhook_secret: string; webhook_path: string }>(
    `/api/v1/projects/${encodeURIComponent(idOrSlug)}/webhook-secret`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function listDeployments(
  signal?: AbortSignal,
): Promise<{ deployments: DeploymentView[] }> {
  return apiFetch<{ deployments: DeploymentView[] }>('/api/v1/deployments', { signal });
}

export async function triggerDeploy(
  projectId: string,
): Promise<{ job_id: string; deployment_id: string }> {
  return apiFetch<{ job_id: string; deployment_id: string }>(
    `/api/v1/projects/${encodeURIComponent(projectId)}/deploy`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function rollbackDeployment(
  deploymentId: string,
): Promise<{ job_id: string; deployment_id: string }> {
  return apiFetch<{ job_id: string; deployment_id: string }>(
    `/api/v1/deployments/${encodeURIComponent(deploymentId)}/rollback`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function cancelDeployment(
  deploymentId: string,
): Promise<{ deployment: DeploymentView; cancelled_job_id: string | null }> {
  return apiFetch<{ deployment: DeploymentView; cancelled_job_id: string | null }>(
    `/api/v1/deployments/${encodeURIComponent(deploymentId)}/cancel`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function deleteDeployment(
  deploymentId: string,
): Promise<{ deleted: boolean; deployment_id: string; cancelled_job_id: string | null }> {
  return apiFetch<{ deleted: boolean; deployment_id: string; cancelled_job_id: string | null }>(
    `/api/v1/deployments/${encodeURIComponent(deploymentId)}`,
    { method: 'DELETE' },
  );
}

export async function clearQueuedDeployments(
  projectId?: string,
): Promise<{ cleared: number; deployment_ids: string[] }> {
  return apiFetch<{ cleared: number; deployment_ids: string[] }>(
    '/api/v1/deployments/clear-queued',
    {
      method: 'POST',
      body: JSON.stringify(projectId ? { project_id: projectId } : {}),
    },
  );
}

export interface BackupView {
  id: string;
  kind: string;
  target_name: string;
  artifact_path: string;
  size_bytes: number;
  sha256_hex: string;
  restore_verified: boolean;
  restore_verified_at: string | null;
  state: string;
  created_by: string;
  created_at: string;
}

export interface CleanupPlanView {
  id: string;
  items: Array<{
    id: string;
    kind: string;
    path_or_target: string;
    estimated_bytes: number;
    risk: string;
    reason: string;
    protected: boolean;
  }>;
  estimated_bytes: number;
  expires_at: string;
  state: string;
  created_at: string;
}

export async function listBackups(signal?: AbortSignal): Promise<{ backups: BackupView[] }> {
  return apiFetch<{ backups: BackupView[] }>('/api/v1/backups', { signal });
}

export async function createBackup(label = 'rustops-panel'): Promise<{ backup: BackupView }> {
  return apiFetch<{ backup: BackupView }>('/api/v1/backups', {
    method: 'POST',
    body: JSON.stringify({ label }),
  });
}

export async function verifyBackupRestore(
  id: string,
): Promise<{ verified: boolean; detail: string; backup: BackupView }> {
  return apiFetch<{ verified: boolean; detail: string; backup: BackupView }>(
    `/api/v1/backups/${encodeURIComponent(id)}/verify-restore`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function createCleanupPlan(): Promise<{ plan: CleanupPlanView }> {
  return apiFetch<{ plan: CleanupPlanView }>('/api/v1/cleanup/plan', {
    method: 'POST',
    body: JSON.stringify({}),
  });
}

export async function executeCleanupPlan(
  planId: string,
): Promise<{ executed: boolean; removed_count: number; reclaimed_bytes: number }> {
  return apiFetch<{ executed: boolean; removed_count: number; reclaimed_bytes: number }>(
    '/api/v1/cleanup/execute',
    { method: 'POST', body: JSON.stringify({ plan_id: planId, confirm: true }) },
  );
}

export type NginxSslMode = 'http' | 'certbot' | 'custom';

export interface DomainView {
  id: string;
  project_id: string | null;
  domain: string;
  upstream: string;
  ssl_enabled: boolean;
  ssl_mode: NginxSslMode;
  ssl_cert_path: string | null;
  ssl_key_path: string | null;
  force_https: boolean;
  websocket: boolean;
  proxy_buffering: boolean;
  client_max_body_size: string | null;
  proxy_read_timeout_secs: number;
  auto_managed: boolean;
  config_path: string;
  owner: string;
  state: string;
  created_at: string;
  updated_at?: string;
}

export interface CreateDomainPayload {
  project_id?: string;
  domain: string;
  upstream: string;
  ssl_enabled?: boolean;
  ssl_mode?: NginxSslMode;
  ssl_cert_path?: string | null;
  ssl_key_path?: string | null;
  force_https?: boolean;
  websocket?: boolean;
  proxy_buffering?: boolean;
  client_max_body_size?: string | null;
  proxy_read_timeout_secs?: number;
  issue_cert?: boolean;
}

export interface NginxSettingsView {
  base_domain: string | null;
  auto_subdomain_enabled: boolean;
  default_ssl_mode: NginxSslMode;
  default_ssl_cert_path: string | null;
  default_ssl_key_path: string | null;
  default_force_https: boolean;
  default_websocket: boolean;
  default_proxy_buffering: boolean;
  default_client_max_body_size: string | null;
  default_proxy_read_timeout_secs: number;
  certbot_email: string | null;
  updated_at: string;
}

export interface CertbotCertView {
  name: string;
  domains: string[];
  expiry: string | null;
  expired: boolean;
  cert_path: string | null;
  key_path: string | null;
}

export interface LegacyNginxSiteView {
  domain: string;
  upstream: string | null;
  listen_ports: number[];
  ssl_mode: NginxSslMode;
  ssl_cert_path: string | null;
  ssl_key_path: string | null;
  client_max_body_size: string | null;
  proxy_buffering: boolean;
  websocket: boolean;
  proxy_read_timeout_secs: number;
  cert_expired: boolean | null;
  notes: string[];
}

export interface LegacyNginxFileView {
  path: string;
  canonical_path: string;
  is_symlink: boolean;
  is_rustops_managed: boolean;
  has_stream_or_unsupported: boolean;
  sites: LegacyNginxSiteView[];
  warnings: string[];
}

export interface LegacyNginxScanResponse {
  nginx_available: boolean;
  conf_d_dir: string;
  files: LegacyNginxFileView[];
  certbot_certs: CertbotCertView[];
}

export interface MigrateSitePayload {
  domain: string;
  upstream: string;
  ssl_mode: NginxSslMode;
  ssl_cert_path?: string | null;
  ssl_key_path?: string | null;
  force_https: boolean;
  websocket: boolean;
  proxy_buffering: boolean;
  client_max_body_size?: string | null;
  proxy_read_timeout_secs: number;
  project_id?: string | null;
}

export async function listDomains(signal?: AbortSignal): Promise<{ domains: DomainView[] }> {
  return apiFetch<{ domains: DomainView[] }>('/api/v1/domains', { signal });
}

export async function createDomain(
  payload: CreateDomainPayload,
): Promise<{ domain: DomainView; reloaded: boolean }> {
  return apiFetch<{ domain: DomainView; reloaded: boolean }>('/api/v1/domains', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function deleteDomain(
  id: string,
): Promise<{ deleted: boolean; domain: string; removed_path: string; reloaded: boolean }> {
  return apiFetch<{ deleted: boolean; domain: string; removed_path: string; reloaded: boolean }>(
    `/api/v1/domains/${encodeURIComponent(id)}`,
    { method: 'DELETE' },
  );
}

export async function issueDomainSsl(
  id: string,
): Promise<{ domain: DomainView; reloaded: boolean; detail: string }> {
  return apiFetch<{ domain: DomainView; reloaded: boolean; detail: string }>(
    `/api/v1/domains/${encodeURIComponent(id)}/issue-ssl`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function getNginxSettings(
  signal?: AbortSignal,
): Promise<{ settings: NginxSettingsView }> {
  return apiFetch<{ settings: NginxSettingsView }>('/api/v1/nginx/settings', { signal });
}

export async function updateNginxSettings(
  payload: Omit<NginxSettingsView, 'updated_at'>,
): Promise<{ settings: NginxSettingsView }> {
  return apiFetch<{ settings: NginxSettingsView }>('/api/v1/nginx/settings', {
    method: 'PUT',
    body: JSON.stringify(payload),
  });
}

export async function scanLegacyNginx(signal?: AbortSignal): Promise<LegacyNginxScanResponse> {
  return apiFetch<LegacyNginxScanResponse>('/api/v1/nginx/legacy', { signal });
}

export async function migrateLegacyNginx(payload: {
  source_path: string;
  sites: MigrateSitePayload[];
  disable_source: boolean;
}): Promise<{
  migrated: DomainView[];
  backup_path: string;
  source_disabled: boolean;
  reloaded: boolean;
}> {
  return apiFetch<{
    migrated: DomainView[];
    backup_path: string;
    source_disabled: boolean;
    reloaded: boolean;
  }>('/api/v1/nginx/migrate', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function getSslStatus(
  signal?: AbortSignal,
): Promise<{ certbot_available: boolean; detail: string }> {
  return apiFetch<{ certbot_available: boolean; detail: string }>('/api/v1/ssl/status', {
    signal,
  });
}

// ============================================================================
// Supervisor (Multivisor-style fleet manager, logs & local conf.d)
// ============================================================================

export type SupervisorActionKind =
  | 'start'
  | 'stop'
  | 'restart'
  | 'start_group'
  | 'stop_group'
  | 'restart_group'
  | 'start_all'
  | 'stop_all'
  | 'restart_all'
  | 'clear_log'
  | 'clear_all_logs'
  | 'signal'
  | 'reread'
  | 'update'
  | 'restart_daemon';

export type SupervisorLogStream = 'stdout' | 'stderr';

export interface SupervisorProcessInfo {
  name: string;
  group: string;
  full_name: string;
  state: number;
  statename: string;
  pid: number;
  start: number;
  stop: number;
  now: number;
  uptime_secs: number | null;
  exitstatus: number;
  spawnerr: string;
  description: string;
  stdout_logfile: string;
  stderr_logfile: string;
  memory_bytes: number | null;
  threads: number | null;
}

export interface SupervisorDaemonInfo {
  available: boolean;
  endpoint: string;
  supervisor_version: string | null;
  api_version: string | null;
  identification: string | null;
  state_code: number | null;
  state_name: string | null;
  pid: number | null;
  error: string | null;
}

export interface SupervisorSnapshot {
  daemon: SupervisorDaemonInfo;
  processes: SupervisorProcessInfo[];
}

export interface SupervisorInstanceOverview {
  id: string;
  name: string;
  url: string;
  is_local: boolean;
  enabled: boolean;
  tags: string;
  username: string | null;
  has_password: boolean;
  daemon: SupervisorDaemonInfo;
  processes: SupervisorProcessInfo[];
}

export interface SupervisorSummary {
  total_instances: number;
  online_instances: number;
  total_processes: number;
  running: number;
  stopped: number;
  failed: number;
  transitional: number;
  total_memory_bytes: number;
}

export interface SupervisorOverviewResponse {
  instances: SupervisorInstanceOverview[];
  summary: SupervisorSummary;
  fetched_at: string;
}

export interface SupervisorInstanceMetadata {
  id: string;
  name: string;
  url: string;
  username: string | null;
  has_password: boolean;
  tags: string;
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface CreateSupervisorInstancePayload {
  name: string;
  url: string;
  username?: string;
  password?: string;
  tags?: string;
  enabled?: boolean;
}

export interface UpdateSupervisorInstancePayload {
  name?: string;
  url?: string;
  username?: string;
  clear_username?: boolean;
  password?: string;
  clear_password?: boolean;
  tags?: string;
  enabled?: boolean;
}

export interface SupervisorTestResponse {
  ok: boolean;
  daemon: SupervisorDaemonInfo;
  process_count: number;
}

export interface SupervisorActionResult {
  ok: boolean;
  message: string;
  added: string[];
  changed: string[];
  removed: string[];
}

export interface SupervisorActionResponse {
  result: SupervisorActionResult;
  snapshot: SupervisorSnapshot;
}

export interface SupervisorBulkActionResponse {
  succeeded: number;
  failed: number;
  results: Array<{
    instance_id: string;
    target: string;
    ok: boolean;
    message: string;
  }>;
}

export interface SupervisorLogChunk {
  stream: SupervisorLogStream;
  data: string;
  offset: number;
  overflow: boolean;
}

export interface SupervisorConfigFileSummary {
  filename: string;
  path: string;
  size_bytes: number;
  modified_at: string | null;
  programs: string[];
}

export interface SupervisorConfigListResponse {
  conf_dir: string;
  available: boolean;
  files: SupervisorConfigFileSummary[];
}

export interface SupervisorConfigFile {
  filename: string;
  path: string;
  content: string;
  programs: string[];
}

export interface SupervisorConfigWriteResponse {
  filename: string;
  path: string;
  backup_path: string | null;
  update_result: SupervisorActionResult | null;
  update_error: string | null;
}

export async function getSupervisorOverview(
  signal?: AbortSignal,
): Promise<SupervisorOverviewResponse> {
  return apiFetch<SupervisorOverviewResponse>('/api/v1/supervisor/overview', { signal });
}

export async function createSupervisorInstance(
  payload: CreateSupervisorInstancePayload,
): Promise<{ instance: SupervisorInstanceMetadata }> {
  return apiFetch<{ instance: SupervisorInstanceMetadata }>('/api/v1/supervisor/instances', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function updateSupervisorInstance(
  id: string,
  payload: UpdateSupervisorInstancePayload,
): Promise<{ instance: SupervisorInstanceMetadata }> {
  return apiFetch<{ instance: SupervisorInstanceMetadata }>(
    `/api/v1/supervisor/instances/${encodeURIComponent(id)}`,
    {
      method: 'PATCH',
      body: JSON.stringify(payload),
    },
  );
}

export async function deleteSupervisorInstance(id: string): Promise<{ deleted: boolean }> {
  return apiFetch<{ deleted: boolean }>(
    `/api/v1/supervisor/instances/${encodeURIComponent(id)}`,
    { method: 'DELETE' },
  );
}

export async function testSupervisorInstance(id: string): Promise<SupervisorTestResponse> {
  return apiFetch<SupervisorTestResponse>(
    `/api/v1/supervisor/instances/${encodeURIComponent(id)}/test`,
    { method: 'POST' },
  );
}

export async function testSupervisorDraft(payload: {
  url: string;
  username?: string;
  password?: string;
}): Promise<SupervisorTestResponse> {
  return apiFetch<SupervisorTestResponse>('/api/v1/supervisor/instances/test-draft', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function supervisorAction(
  instanceId: string,
  payload: { action: SupervisorActionKind; target?: string; signal?: string },
): Promise<SupervisorActionResponse> {
  return apiFetch<SupervisorActionResponse>(
    `/api/v1/supervisor/instances/${encodeURIComponent(instanceId)}/action`,
    {
      method: 'POST',
      body: JSON.stringify(payload),
    },
  );
}

export async function supervisorBulkAction(payload: {
  action: 'start' | 'stop' | 'restart' | 'clear_log';
  items: Array<{ instance_id: string; target: string }>;
}): Promise<SupervisorBulkActionResponse> {
  return apiFetch<SupervisorBulkActionResponse>('/api/v1/supervisor/bulk-action', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function getSupervisorProcessLogs(
  instanceId: string,
  processName: string,
  stream: SupervisorLogStream = 'stdout',
  offset = 0,
  length = 32768,
  signal?: AbortSignal,
): Promise<SupervisorLogChunk> {
  const params = new URLSearchParams({
    stream,
    offset: String(offset),
    length: String(length),
  });
  return apiFetch<SupervisorLogChunk>(
    `/api/v1/supervisor/instances/${encodeURIComponent(instanceId)}/processes/${encodeURIComponent(processName)}/logs?${params.toString()}`,
    { signal },
  );
}

export async function listSupervisorConfigs(
  signal?: AbortSignal,
): Promise<SupervisorConfigListResponse> {
  return apiFetch<SupervisorConfigListResponse>('/api/v1/supervisor/configs', { signal });
}

export async function readSupervisorConfig(
  filename: string,
  signal?: AbortSignal,
): Promise<{ config: SupervisorConfigFile }> {
  return apiFetch<{ config: SupervisorConfigFile }>(
    `/api/v1/supervisor/configs/${encodeURIComponent(filename)}`,
    { signal },
  );
}

export async function writeSupervisorConfig(
  filename: string,
  content: string,
  applyUpdate = false,
): Promise<SupervisorConfigWriteResponse> {
  return apiFetch<SupervisorConfigWriteResponse>(
    `/api/v1/supervisor/configs/${encodeURIComponent(filename)}`,
    {
      method: 'PUT',
      body: JSON.stringify({ content, apply_update: applyUpdate }),
    },
  );
}

export async function deleteSupervisorConfig(
  filename: string,
): Promise<{ deleted: boolean; filename: string; path: string }> {
  return apiFetch<{ deleted: boolean; filename: string; path: string }>(
    `/api/v1/supervisor/configs/${encodeURIComponent(filename)}`,
    { method: 'DELETE' },
  );
}

// ============================================================================
// Shared Infrastructure: Managed PostgreSQL, Shared Network & Migrations
// ============================================================================

export type PostgresMode = 'shared' | 'dedicated';

export interface SharedNetworkMember {
  container_id: string;
  container_name: string;
  ipv4: string | null;
  aliases: string[];
  project_slug: string | null;
  status: string;
}

export interface SharedNetworkStatus {
  name: string;
  exists: boolean;
  subnet: string | null;
  gateway: string | null;
  members: SharedNetworkMember[];
}

export interface PostgresDatabaseInfo {
  name: string;
  owner: string;
  size_bytes: number;
  active_connections: number;
  container_name: string;
  mode: PostgresMode;
  project_slug: string | null;
}

export interface PostgresServerStatus {
  container_name: string;
  host: string;
  port: number;
  mode: PostgresMode;
  running: boolean;
  image: string | null;
  volume: string;
  project_slug: string | null;
  databases: PostgresDatabaseInfo[];
}

export interface PostgresBackupInfo {
  filename: string;
  db_name: string;
  container_name: string;
  size_bytes: number;
  sha256_hex: string;
  created_at: string;
}

export interface SqliteVolumeInfo {
  volume_name: string;
  project_slug: string | null;
}

export interface SqliteBackupInfo {
  filename: string;
  project_slug: string;
  volume_name: string;
  size_bytes: number;
  sha256_hex: string;
  created_at: string;
}

export interface InfraSnapshot {
  network: SharedNetworkStatus;
  shared_postgres: PostgresServerStatus;
  dedicated_postgres: PostgresServerStatus[];
  backups: PostgresBackupInfo[];
  backup_dir: string;
  sqlite_volumes: SqliteVolumeInfo[];
  sqlite_backups: SqliteBackupInfo[];
  sqlite_backup_dir: string;
}

export interface ProjectDatabaseConnectionResponse {
  project_slug: string;
  db_mode: ProjectDbMode;
  env_key: string;
  configured: boolean;
  connection_url: string | null;
  stack_reference: string;
  in_stack: boolean;
  shared_network_required: boolean;
  internal_host: string | null;
  managed_db_name: string | null;
  sqlite_volume: string | null;
}

export interface RotateDatabasePasswordResponse {
  rotated: boolean;
  env_key: string;
  host: string;
  port: number;
  database: string;
  connection_url: string;
  note: string;
}

export interface MigrateDatabasePayload {
  target_mode: 'shared_postgres' | 'dedicated_postgres' | 'external';
  external_url?: string;
  stop_app?: boolean;
  redeploy_after?: boolean;
}

export interface UploadSqliteResponse {
  imported: boolean;
  project: ProjectView;
  volume_name: string;
  mount_dir: string;
  db_path: string;
  env_key: string;
  env_value: string;
  size_bytes: number;
  pre_backup_filename: string | null;
  detail: string;
}

export interface UploadPostgresResponse {
  imported: boolean;
  project: ProjectView;
  container_name: string;
  db_name: string;
  backup_filename: string;
  size_bytes: number;
  detail: string;
}

export interface InfraOverviewResponse {
  infra: InfraSnapshot;
  project_names: Record<string, string>;
}

export interface ApplyDatabaseWizardPayload {
  db_mode: ProjectDbMode;
  db_env_key?: string;
  external_url?: string;
  sqlite_path?: string;
  sqlite_format?: SqliteUrlFormat;
  sqlite_value?: string;
  shared_network?: boolean;
  network_alias?: string;
  migrate_command?: string;
  provision_now?: boolean;
}

export interface ApplyDatabaseWizardResponse {
  project: ProjectView;
  provisioned: {
    mode: string;
    host?: string;
    port?: number;
    database?: string;
    username?: string;
    env_key: string;
    detail: string;
  } | null;
}

export interface RunMigrationResponse {
  ok: boolean;
  exit_code: number;
  service: string;
  stdout: string;
  stderr: string;
}

export async function getInfraOverview(signal?: AbortSignal): Promise<InfraOverviewResponse> {
  return apiFetch<InfraOverviewResponse>('/api/v1/infra/overview', { signal });
}

export async function ensureSharedPostgres(): Promise<{ infra: InfraSnapshot }> {
  return apiFetch<{ infra: InfraSnapshot }>('/api/v1/infra/postgres/ensure', {
    method: 'POST',
    body: JSON.stringify({}),
  });
}

export async function backupPostgresDatabase(
  container_name: string,
  db_name: string,
): Promise<{ backup: PostgresBackupInfo }> {
  return apiFetch<{ backup: PostgresBackupInfo }>('/api/v1/infra/postgres/backup', {
    method: 'POST',
    body: JSON.stringify({ container_name, db_name }),
  });
}

export function postgresBackupDownloadUrl(filename: string): string {
  return `/api/v1/infra/postgres/backups/${encodeURIComponent(filename)}`;
}

export async function restorePostgresDatabase(
  container_name: string,
  db_name: string,
  backup_filename: string,
): Promise<{ restored: boolean; detail: string }> {
  return apiFetch<{ restored: boolean; detail: string }>('/api/v1/infra/postgres/restore', {
    method: 'POST',
    body: JSON.stringify({ container_name, db_name, backup_filename, confirm: true }),
  });
}

export async function deletePostgresBackup(
  filename: string,
): Promise<{ deleted: boolean; filename: string }> {
  return apiFetch<{ deleted: boolean; filename: string }>(
    `/api/v1/infra/postgres/backups/${encodeURIComponent(filename)}`,
    { method: 'DELETE' },
  );
}

export async function dropPostgresDatabase(payload: {
  container_name: string;
  db_name: string;
  confirm_name: string;
  drop_role?: boolean;
  remove_dedicated_container?: boolean;
  backup_first?: boolean;
}): Promise<{
  dropped: boolean;
  container_name: string;
  db_name: string;
  removed_container: boolean;
  backup_filename: string | null;
  detail: string;
}> {
  return apiFetch('/api/v1/infra/postgres/drop', {
    method: 'POST',
    body: JSON.stringify({ ...payload, confirm: true }),
  });
}

export async function getProjectDatabaseConnection(
  projectIdOrSlug: string,
): Promise<ProjectDatabaseConnectionResponse> {
  return apiFetch<ProjectDatabaseConnectionResponse>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/database/connection`,
  );
}

export async function rotateProjectDatabasePassword(
  projectIdOrSlug: string,
): Promise<RotateDatabasePasswordResponse> {
  return apiFetch<RotateDatabasePasswordResponse>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/database/rotate-password`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function migrateProjectDatabase(
  projectIdOrSlug: string,
  payload: MigrateDatabasePayload,
): Promise<{ job: JobRecord }> {
  return apiFetch<{ job: JobRecord }>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/database/migrate-target`,
    {
      method: 'POST',
      body: JSON.stringify(payload),
    },
  );
}

export async function uploadProjectSqlite(
  projectIdOrSlug: string,
  file: File,
  options: { path?: string; env_key?: string; format?: SqliteUrlFormat } = {},
): Promise<UploadSqliteResponse> {
  const params = new URLSearchParams();
  if (options.path) params.set('path', options.path);
  if (options.env_key) params.set('env_key', options.env_key);
  if (options.format) params.set('format', options.format);
  const qs = params.toString();
  return apiFetch<UploadSqliteResponse>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/database/upload-sqlite${qs ? `?${qs}` : ''}`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/octet-stream' },
      body: file,
    },
  );
}

export async function uploadProjectPostgres(
  projectIdOrSlug: string,
  file: File,
  options: { target_mode?: 'shared_postgres' | 'dedicated_postgres' } = {},
): Promise<UploadPostgresResponse> {
  const params = new URLSearchParams();
  if (file.name) params.set('filename', file.name);
  if (options.target_mode) params.set('target_mode', options.target_mode);
  const qs = params.toString();
  return apiFetch<UploadPostgresResponse>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/database/upload-postgres${qs ? `?${qs}` : ''}`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/octet-stream' },
      body: file,
    },
  );
}

export async function backupSqliteVolume(
  project_slug: string,
  db_path?: string,
): Promise<{ backup: SqliteBackupInfo }> {
  return apiFetch<{ backup: SqliteBackupInfo }>('/api/v1/infra/sqlite/backup', {
    method: 'POST',
    body: JSON.stringify({ project_slug, db_path }),
  });
}

export function sqliteBackupDownloadUrl(filename: string): string {
  return `/api/v1/infra/sqlite/backups/${encodeURIComponent(filename)}`;
}

export async function restoreSqliteBackup(
  project_slug: string,
  backup_filename: string,
  db_path?: string,
): Promise<{ restored: boolean; pre_backup_filename: string | null; detail: string }> {
  return apiFetch<{ restored: boolean; pre_backup_filename: string | null; detail: string }>(
    '/api/v1/infra/sqlite/restore',
    {
      method: 'POST',
      body: JSON.stringify({ project_slug, backup_filename, db_path, confirm: true }),
    },
  );
}

export async function deleteSqliteBackup(
  filename: string,
): Promise<{ deleted: boolean; filename: string }> {
  return apiFetch<{ deleted: boolean; filename: string }>(
    `/api/v1/infra/sqlite/backups/${encodeURIComponent(filename)}`,
    { method: 'DELETE' },
  );
}

export type CronActionKind = 'project_command' | 'postgres_backup' | 'sqlite_backup';

export interface CronJobView {
  id: string;
  name: string;
  schedule: string;
  timezone: string;
  enabled: boolean;
  action_kind: CronActionKind;
  project_id: string | null;
  payload_json: Record<string, unknown>;
  prevent_overlap: boolean;
  last_run_at: string | null;
  next_run_at: string | null;
  last_status: string | null;
  last_job_id: string | null;
  last_error: string | null;
  created_by: string;
  created_at: string;
  updated_at: string;
}

export interface CronRunView {
  id: string;
  cron_job_id: string;
  job_id: string | null;
  trigger_kind: string;
  status: string;
  output_snippet: string | null;
  error_message: string | null;
  started_at: string;
  finished_at: string | null;
}

export async function listCronJobs(signal?: AbortSignal): Promise<{ cron_jobs: CronJobView[] }> {
  return apiFetch<{ cron_jobs: CronJobView[] }>('/api/v1/cron-jobs', { signal });
}

export async function previewCronSchedule(
  schedule: string,
  count = 5,
): Promise<{ schedule: string; timezone: string; next_runs: string[] }> {
  return apiFetch<{ schedule: string; timezone: string; next_runs: string[] }>(
    '/api/v1/cron-jobs/preview',
    {
      method: 'POST',
      body: JSON.stringify({ schedule, count }),
    },
  );
}

export async function createCronJob(payload: {
  name: string;
  schedule: string;
  enabled?: boolean;
  action_kind: CronActionKind;
  project_id?: string | null;
  payload_json: Record<string, unknown>;
  prevent_overlap?: boolean;
}): Promise<{ cron_job: CronJobView }> {
  return apiFetch<{ cron_job: CronJobView }>('/api/v1/cron-jobs', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function updateCronJob(
  id: string,
  payload: {
    name?: string;
    schedule?: string;
    enabled?: boolean;
    project_id?: string | null;
    payload_json?: Record<string, unknown>;
    prevent_overlap?: boolean;
  },
): Promise<{ cron_job: CronJobView }> {
  return apiFetch<{ cron_job: CronJobView }>(`/api/v1/cron-jobs/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: JSON.stringify(payload),
  });
}

export async function deleteCronJob(id: string): Promise<{ deleted: boolean }> {
  return apiFetch<{ deleted: boolean }>(`/api/v1/cron-jobs/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  });
}

export async function runCronJobNow(id: string): Promise<{ job: JobRecord; run: CronRunView }> {
  return apiFetch<{ job: JobRecord; run: CronRunView }>(
    `/api/v1/cron-jobs/${encodeURIComponent(id)}/run`,
    { method: 'POST', body: JSON.stringify({}) },
  );
}

export async function listCronJobRuns(
  id: string,
  signal?: AbortSignal,
): Promise<{ runs: CronRunView[] }> {
  return apiFetch<{ runs: CronRunView[] }>(
    `/api/v1/cron-jobs/${encodeURIComponent(id)}/runs`,
    { signal },
  );
}

export async function applyProjectDatabaseWizard(
  projectIdOrSlug: string,
  payload: ApplyDatabaseWizardPayload,
): Promise<ApplyDatabaseWizardResponse> {
  return apiFetch<ApplyDatabaseWizardResponse>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/database/apply`,
    {
      method: 'POST',
      body: JSON.stringify(payload),
    },
  );
}

export async function runProjectMigration(
  projectIdOrSlug: string,
  payload: { command?: string; service?: string } = {},
): Promise<RunMigrationResponse> {
  return apiFetch<RunMigrationResponse>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/migrate`,
    {
      method: 'POST',
      body: JSON.stringify(payload),
    },
  );
}

export async function listAudit(
  limit = 50,
  offset = 0,
  signal?: AbortSignal,
): Promise<AuditListResponse> {
  const params = new URLSearchParams({
    limit: String(limit),
    offset: String(offset),
  });
  return apiFetch<AuditListResponse>(`/api/v1/audit?${params.toString()}`, { signal });
}

export function openEventsStream(): EventSource {
  const es = new EventSource('/api/v1/events', { withCredentials: true });
  activeEventStreams.add(es);
  const origClose = es.close.bind(es);
  es.close = () => {
    activeEventStreams.delete(es);
    origClose();
  };
  return es;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '0 B';
  if (bytes === 0) return '0 B';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  const exponent = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const value = bytes / Math.pow(1024, exponent);
  return `${value >= 100 || exponent === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[exponent]}`;
}

export function formatUptime(secs: number | null | undefined): string {
  if (secs === null || secs === undefined || !Number.isFinite(secs) || secs < 0) {
    return '—';
  }
  const days = Math.floor(secs / 86400);
  const hours = Math.floor((secs % 86400) / 3600);
  const mins = Math.floor((secs % 3600) / 60);
  const remSecs = Math.floor(secs % 60);
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${mins}m`;
  if (mins > 0) return `${mins}m ${remSecs}s`;
  return `${remSecs}s`;
}

export function formatTimestamp(iso: string | null | undefined): string {
  if (!iso) return '—';
  const parsed = new Date(iso);
  if (Number.isNaN(parsed.getTime()) || parsed.getTime() <= 0) return '—';
  return parsed.toISOString().replace('T', ' ').replace(/\.\d{3}Z$/, 'Z');
}

const countFormatter = new Intl.NumberFormat(undefined, { maximumFractionDigits: 0 });
const compactCountFormatter = new Intl.NumberFormat(undefined, {
  notation: 'compact',
  maximumFractionDigits: 1,
});

export function formatCount(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '—';
  return countFormatter.format(Math.round(value));
}

export function formatCompactCount(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '—';
  return compactCountFormatter.format(value);
}

export function middleTruncate(text: string, maxLen = 42): string {
  if (text.length <= maxLen) return text;
  const keep = Math.max(6, Math.floor((maxLen - 1) / 2));
  return `${text.slice(0, keep)}…${text.slice(text.length - keep)}`;
}

export function formatPercent(used: number, total: number): number {
  if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return 0;
  return Math.max(0, Math.min(100, Math.round((used / total) * 100)));
}

// ============================================================
// v2.4 Manifest Preview, Runtime Services & Centralized Logs
// ============================================================

export type ConfigSource = 'repository' | 'ui_override' | 'stack' | 'project' | 'default';

export interface EffectiveConfigField {
  key: string;
  value: unknown;
  source: ConfigSource;
  note?: string | null;
}

export interface ManifestValidationResult {
  valid: boolean;
  errors: string[];
  warnings: string[];
}

export interface EffectiveConfigPreview {
  validation: ManifestValidationResult;
  fields: EffectiveConfigField[];
  detected_compose_services: string[];
  detected_redis_services: string[];
  duplicate_redis_prevented: boolean;
}

export type ServiceOrigin =
  | 'repository_managed'
  | 'rustops_managed'
  | 'ui_managed'
  | 'external';

export type ServiceReconcileState =
  | 'running'
  | 'stopped'
  | 'missing'
  | 'orphaned'
  | 'drift'
  | 'degraded'
  | 'starting'
  | 'restarting'
  | 'failed';

export type ProjectServiceActionKind =
  | 'start'
  | 'stop'
  | 'restart'
  | 'recreate'
  | 'pull'
  | 'rebuild';

export interface PortBindingInfo {
  host_ip: string | null;
  host_port: number | null;
  container_port: number;
  protocol: string;
}

export interface VolumeMountInfo {
  source: string;
  destination: string;
  read_only: boolean;
  mount_type: string;
}

export interface RuntimeContainerStats {
  cpu_percent: number | null;
  memory_bytes: number | null;
  memory_limit_bytes: number | null;
  net_rx_bytes: number | null;
  net_tx_bytes: number | null;
  block_read_bytes: number | null;
  block_write_bytes: number | null;
  pids: number | null;
}

export interface ProjectRuntimeService {
  service_name: string;
  container_name: string | null;
  container_id: string | null;
  origin: ServiceOrigin;
  state: ServiceReconcileState;
  drift_reasons: string[];
  image: string | null;
  image_digest: string | null;
  uptime_secs: number | null;
  health_status: string | null;
  restart_count: number;
  last_exit_code: number | null;
  last_failure_reason: string | null;
  oom_killed: boolean;
  stats: RuntimeContainerStats;
  networks: string[];
  ports: PortBindingInfo[];
  volumes: VolumeMountInfo[];
  depends_on: string[];
  active_release: string | null;
  is_primary: boolean;
  is_redis: boolean;
  required: boolean;
}

export interface ProjectRuntimeSnapshot {
  project_slug: string;
  active_release: string | null;
  services: ProjectRuntimeService[];
  collected_at: string;
}

export interface SanitizedServiceInspect {
  service_name: string;
  container_name: string;
  container_id: string;
  image: string;
  image_digest: string | null;
  state: string;
  health_status: string | null;
  restart_count: number;
  last_exit_code: number | null;
  oom_killed: boolean;
  started_at: string | null;
  finished_at: string | null;
  command: string[];
  entrypoint: string[];
  working_dir: string | null;
  networks: string[];
  ports: PortBindingInfo[];
  volumes: VolumeMountInfo[];
  env_redacted: [string, string][];
  labels: Record<string, string>;
}

export interface ProjectLogEntry {
  timestamp: string | null;
  service: string;
  stream: string;
  level: string;
  line: string;
  previous: boolean;
  deployment_id: string | null;
}

export interface CrashTimelineEvent {
  timestamp: string;
  service: string;
  exit_code: number | null;
  oom_killed: boolean;
  reason: string;
}

export interface ProjectLogsResponse {
  project_slug: string;
  entries: ProjectLogEntry[];
  services: string[];
  truncated: boolean;
  crash_timeline: CrashTimelineEvent[];
}

export async function previewProjectEffectiveConfig(
  projectIdOrSlug: string,
  payload: { toml_content?: string; compose_content?: string } = {},
  signal?: AbortSignal,
): Promise<EffectiveConfigPreview> {
  return apiFetch<EffectiveConfigPreview>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/manifest/preview`,
    {
      method: 'POST',
      body: JSON.stringify(payload),
      signal,
    },
  );
}

export async function getProjectRuntimeServices(
  projectIdOrSlug: string,
  includeStats = true,
  signal?: AbortSignal,
): Promise<ProjectRuntimeSnapshot> {
  return apiFetch<ProjectRuntimeSnapshot>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/runtime-services?include_stats=${includeStats ? 'true' : 'false'}`,
    { signal },
  );
}

export async function runProjectServiceAction(
  projectIdOrSlug: string,
  serviceName: string,
  action: ProjectServiceActionKind,
  options: { container_name?: string | null; stop_timeout_secs?: number } = {},
): Promise<{
  service_name: string;
  action: ProjectServiceActionKind;
  status: ServiceReconcileState;
  message: string;
  output?: string | null;
}> {
  return apiFetch(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/runtime-services/${encodeURIComponent(serviceName)}/action`,
    {
      method: 'POST',
      body: JSON.stringify({
        action,
        container_name: options.container_name ?? undefined,
        stop_timeout_secs: options.stop_timeout_secs,
      }),
    },
  );
}

export async function inspectProjectService(
  projectIdOrSlug: string,
  serviceName: string,
  containerName?: string | null,
  signal?: AbortSignal,
): Promise<SanitizedServiceInspect> {
  const qs = containerName ? `?container_name=${encodeURIComponent(containerName)}` : '';
  return apiFetch<SanitizedServiceInspect>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/runtime-services/${encodeURIComponent(serviceName)}/inspect${qs}`,
    { signal },
  );
}

export async function getProjectLogs(
  projectIdOrSlug: string,
  params: {
    service?: string;
    level?: string;
    search?: string;
    since?: string;
    until?: string;
    previous?: boolean;
    limit?: number;
  } = {},
  signal?: AbortSignal,
): Promise<ProjectLogsResponse> {
  const sp = new URLSearchParams();
  if (params.service && params.service !== 'all') sp.set('service', params.service);
  if (params.level && params.level !== 'all') sp.set('level', params.level);
  if (params.search?.trim()) sp.set('search', params.search.trim());
  if (params.since?.trim()) sp.set('since', params.since.trim());
  if (params.until?.trim()) sp.set('until', params.until.trim());
  if (params.previous) sp.set('previous', 'true');
  if (params.limit) sp.set('limit', String(params.limit));
  const qs = sp.toString() ? `?${sp.toString()}` : '';
  return apiFetch<ProjectLogsResponse>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/logs${qs}`,
    { signal },
  );
}

export function openProjectLogsStream(
  projectIdOrSlug: string,
  params: { service?: string; level?: string; search?: string; since?: string; previous?: boolean } = {},
): EventSource {
  const sp = new URLSearchParams();
  if (params.service && params.service !== 'all') sp.set('service', params.service);
  if (params.level && params.level !== 'all') sp.set('level', params.level);
  if (params.search?.trim()) sp.set('search', params.search.trim());
  if (params.since?.trim()) sp.set('since', params.since.trim());
  if (params.previous) sp.set('previous', 'true');
  const qs = sp.toString() ? `?${sp.toString()}` : '';
  const es = new EventSource(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/logs/stream${qs}`,
    { withCredentials: true },
  );
  activeEventStreams.add(es);
  const origClose = es.close.bind(es);
  es.close = () => {
    activeEventStreams.delete(es);
    origClose();
  };
  return es;
}

// ============================================================
// v2.4 Native Managed Redis & Volume Management
// ============================================================

export type RedisMode = 'existing' | 'dedicated' | 'shared' | 'external' | 'unix';
export type RedisEngine = 'redis' | 'valkey';

export interface ProjectRedisConfig {
  project_id: string;
  enabled: boolean;
  mode: RedisMode;
  engine: RedisEngine;
  image: string;
  connection: 'tcp' | 'unix';
  maxmemory: string;
  eviction_policy: string;
  persistence: boolean;
  appendonly: boolean;
  rdb_save: string | null;
  env_key: string;
  required: boolean;
  unix_socket_path: string | null;
  database_index: number;
  container_name: string | null;
  volume_name: string | null;
  acl_username: string | null;
  detected_service_name: string | null;
  updated_at: string;
}

export interface DetectedRedisServiceView {
  service_name: string;
  engine: RedisEngine;
  image: string | null;
  connection: 'tcp' | 'unix';
  unix_socket_path: string | null;
  tcp_disabled: boolean;
  maxmemory: string | null;
  eviction_policy: string | null;
  persistence_enabled: boolean;
  appendonly: boolean;
}

export interface ProjectRedisResponse {
  project_id: string;
  project_slug: string;
  config: ProjectRedisConfig | null;
  detected_compose_redis: DetectedRedisServiceView[];
}

export interface RedisMetricsSnapshot {
  container_name: string;
  used_memory_bytes: number;
  peak_memory_bytes: number;
  maxmemory_bytes: number;
  connected_clients: number;
  ops_per_sec: number;
  keyspace_hits: number;
  keyspace_misses: number;
  hit_ratio: number;
  evicted_keys: number;
  expired_keys: number;
  fragmentation_ratio: number;
  uptime_secs: number;
  persistence_status: string;
  ping_latency_ms: number;
}

export interface DockerVolumeInfo {
  name: string;
  driver: string;
  mountpoint: string;
  project_slug: string | null;
  attached_containers: string[];
  mount_paths: string[];
  size_bytes: number | null;
  created_at: string | null;
  backup_count: number;
  last_backup_at: string | null;
  orphaned: boolean;
  persistent_protected: boolean;
}

export interface VolumeBackupInfo {
  filename: string;
  volume_name: string;
  project_slug: string | null;
  size_bytes: number;
  sha256_hex: string;
  created_at: string;
}

export interface VolumeCleanupPreview {
  orphaned_volumes: DockerVolumeInfo[];
  reclaimable_bytes: number;
  protected_skipped_count: number;
}

export async function getProjectRedis(
  projectIdOrSlug: string,
  signal?: AbortSignal,
): Promise<ProjectRedisResponse> {
  return apiFetch<ProjectRedisResponse>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/redis`,
    { signal },
  );
}

export async function applyProjectRedis(
  projectIdOrSlug: string,
  payload: {
    enabled: boolean;
    mode: RedisMode;
    engine?: RedisEngine;
    image?: string;
    connection?: 'tcp' | 'unix';
    maxmemory?: string;
    eviction_policy?: string;
    persistence?: boolean;
    appendonly?: boolean;
    rdb_save?: string;
    env_key?: string;
    required?: boolean;
    unix_socket_path?: string;
    external_url?: string;
    force_override?: boolean;
  },
): Promise<{ config: ProjectRedisConfig; injected_env: boolean; detail: string }> {
  return apiFetch(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/redis/apply`,
    {
      method: 'POST',
      body: JSON.stringify(payload),
    },
  );
}

export async function getProjectRedisMetrics(
  projectIdOrSlug: string,
  signal?: AbortSignal,
): Promise<RedisMetricsSnapshot> {
  return apiFetch<RedisMetricsSnapshot>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/redis/metrics`,
    { signal },
  );
}

export async function testProjectRedis(
  projectIdOrSlug: string,
): Promise<{ reachable: boolean; latency_ms: number; detail: string }> {
  return apiFetch(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/redis/test`,
    { method: 'POST' },
  );
}

export async function rotateProjectRedisPassword(
  projectIdOrSlug: string,
): Promise<{ rotated: boolean; env_key: string; detail: string }> {
  return apiFetch(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/redis/rotate-password`,
    { method: 'POST' },
  );
}

export async function backupProjectRedis(
  projectIdOrSlug: string,
): Promise<{ filename: string; size_bytes: number }> {
  return apiFetch(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/redis/backup`,
    { method: 'POST' },
  );
}

export async function listVolumes(
  signal?: AbortSignal,
): Promise<{ volumes: DockerVolumeInfo[]; backups: VolumeBackupInfo[] }> {
  return apiFetch('/api/v1/volumes', { signal });
}

export async function backupVolume(
  volumeName: string,
  projectSlug?: string | null,
): Promise<VolumeBackupInfo> {
  return apiFetch(`/api/v1/volumes/${encodeURIComponent(volumeName)}/backup`, {
    method: 'POST',
    body: JSON.stringify({ project_slug: projectSlug ?? undefined }),
  });
}

export async function restoreVolume(
  volumeName: string,
  backupFilename: string,
): Promise<{ detail: string }> {
  return apiFetch(`/api/v1/volumes/${encodeURIComponent(volumeName)}/restore`, {
    method: 'POST',
    body: JSON.stringify({ backup_filename: backupFilename }),
  });
}

export async function migrateVolume(
  sourceVolume: string,
  targetVolume: string,
): Promise<{ detail: string }> {
  return apiFetch(`/api/v1/volumes/${encodeURIComponent(sourceVolume)}/migrate`, {
    method: 'POST',
    body: JSON.stringify({ target_volume: targetVolume }),
  });
}

export async function previewVolumeCleanup(): Promise<VolumeCleanupPreview> {
  return apiFetch('/api/v1/volumes/cleanup-preview');
}

export async function pruneOrphanedVolumes(
  volumeNames: string[],
  confirm: boolean,
): Promise<{ removed: string[]; skipped_protected: string[]; reclaimed_bytes: number }> {
  return apiFetch('/api/v1/volumes/prune', {
    method: 'POST',
    body: JSON.stringify({ volume_names: volumeNames, confirm }),
  });
}

// ============================================================
// v2.4 CI/CD Triggers, Image Digests & Deployment Reliability
// ============================================================

export type DeployTriggerMode =
  | 'git_push'
  | 'github_actions'
  | 'registry_push'
  | 'manual'
  | 'scheduled';

export interface ProjectDeployPolicy {
  project_id: string;
  trigger_mode: DeployTriggerMode;
  ci_workflow_name: string | null;
  ci_branch: string | null;
  image_tag_strategy: 'latest' | 'commit_sha' | 'digest';
  polling_bot_guard: boolean;
  zero_downtime_enabled: boolean;
  graceful_shutdown_secs: number;
  updated_at: string;
}

export interface ImageChangePreview {
  service_name: string;
  image_ref: string;
  previous_digest: string | null;
  next_digest: string | null;
  changed: boolean;
}

export interface MaskedEnvDiffItem {
  key: string;
  status: string;
  masked_preview: string;
}

export interface DependencyReadinessItem {
  name: string;
  kind: string;
  required: boolean;
  ready: boolean;
  detail: string;
}

export interface DeployDryRunReport {
  project_slug: string;
  trigger_mode: string;
  image_tag_strategy: string;
  polling_bot_guard: boolean;
  zero_downtime_effective: boolean;
  graceful_shutdown_secs: number;
  image_changes: ImageChangePreview[];
  image_changed_despite_same_git: boolean;
  masked_env_diff: MaskedEnvDiffItem[];
  dependency_checks: DependencyReadinessItem[];
  estimated_cpu_cores: number;
  estimated_memory_mb: number;
  consistency_warnings: string[];
  ready_to_deploy: boolean;
}

export interface CiWebhookRunView {
  id: string;
  event_type: string;
  workflow_name: string | null;
  branch: string | null;
  commit_sha: string | null;
  run_number: number | null;
  status: string;
  conclusion: string | null;
  image_digest: string | null;
  deployment_id: string | null;
  received_at: string;
}

export async function getProjectDeployPolicy(
  projectIdOrSlug: string,
  signal?: AbortSignal,
): Promise<ProjectDeployPolicy> {
  return apiFetch<ProjectDeployPolicy>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/deploy-policy`,
    { signal },
  );
}

export async function updateProjectDeployPolicy(
  projectIdOrSlug: string,
  payload: {
    trigger_mode: DeployTriggerMode;
    ci_workflow_name?: string | null;
    ci_branch?: string | null;
    image_tag_strategy?: 'latest' | 'commit_sha' | 'digest';
    polling_bot_guard?: boolean;
    zero_downtime_enabled?: boolean;
    graceful_shutdown_secs?: number;
  },
): Promise<ProjectDeployPolicy> {
  return apiFetch<ProjectDeployPolicy>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/deploy-policy`,
    {
      method: 'PUT',
      body: JSON.stringify(payload),
    },
  );
}

export async function dryRunProjectDeploy(
  projectIdOrSlug: string,
): Promise<DeployDryRunReport> {
  return apiFetch<DeployDryRunReport>(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/deploy/dry-run`,
    { method: 'POST' },
  );
}

export async function listProjectCiRuns(
  projectIdOrSlug: string,
  signal?: AbortSignal,
): Promise<{ runs: CiWebhookRunView[] }> {
  return apiFetch(
    `/api/v1/projects/${encodeURIComponent(projectIdOrSlug)}/ci-runs`,
    { signal },
  );
}

export async function rollbackDeploymentWithDigests(
  deploymentId: string,
): Promise<{
  deployment: unknown;
  pinned_digests: unknown[];
  database_migrations_preserved: boolean;
}> {
  return apiFetch(`/api/v1/deployments/${encodeURIComponent(deploymentId)}/rollback-digest`, {
    method: 'POST',
  });
}

// ============================================================
// v2.4 Monitoring, Health/Self-Healing, Topology & Alerts
// ============================================================

export type MetricsRange = '5m' | '1h' | '6h' | '24h' | '7d' | '30d';

export interface MetricSamplePoint {
  scope: string;
  entity_id: string;
  bucket_secs: number;
  ts_epoch: number;
  cpu_pct: number;
  mem_bytes: number;
  swap_bytes: number;
  disk_pct: number;
  net_rx_bytes: number;
  net_tx_bytes: number;
  restarts: number;
  deploy_duration_ms: number;
  availability_pct: number;
  db_connections: number;
  redis_hit_rate: number;
}

export interface RecoveryHistoryEntry {
  id: string;
  project_id: string;
  service_name: string;
  trigger_reason: string;
  action_taken: string;
  attempt_number: number;
  oom_detected: boolean;
  crash_loop_detected: boolean;
  succeeded: boolean;
  detail: string;
  created_at: string;
}

export interface TopologyNode {
  id: string;
  label: string;
  kind: string;
  health: string;
  project_slug: string | null;
  stack_slug: string | null;
  detail: string | null;
}

export interface TopologyEdge {
  from: string;
  to: string;
  relation: string;
  required: boolean;
}

export interface TopologyDiagnostic {
  severity: string;
  code: string;
  message: string;
  node_id: string | null;
}

export interface TopologyGraph {
  nodes: TopologyNode[];
  edges: TopologyEdge[];
  diagnostics: TopologyDiagnostic[];
}

export interface NotificationChannelView {
  id: string;
  name: string;
  kind: 'telegram' | 'discord' | 'webhook' | 'email';
  project_id: string | null;
  enabled: boolean;
  min_severity: 'info' | 'warning' | 'critical';
  cooldown_secs: number;
  events: string[];
  created_at: string;
  updated_at: string;
}

export interface AlertEventView {
  id: string;
  dedup_key: string;
  event_type: string;
  severity: string;
  project_id: string | null;
  service_name: string | null;
  state: 'firing' | 'resolved';
  title: string;
  message: string;
  last_sent_at: string;
  resolved_at: string | null;
  delivery_status: string;
  created_at: string;
}

export async function getHistoricalMetrics(
  params: { scope?: string; entity_id?: string; range?: MetricsRange } = {},
  signal?: AbortSignal,
): Promise<{
  scope: string;
  entity_id: string;
  range: string;
  bucket_secs: number;
  points: MetricSamplePoint[];
  recent_recoveries: RecoveryHistoryEntry[];
}> {
  const sp = new URLSearchParams();
  if (params.scope) sp.set('scope', params.scope);
  if (params.entity_id) sp.set('entity_id', params.entity_id);
  if (params.range) sp.set('range', params.range);
  return apiFetch(`/api/v1/metrics/history?${sp.toString()}`, { signal });
}

export async function getTopologyGraph(signal?: AbortSignal): Promise<TopologyGraph> {
  return apiFetch<TopologyGraph>('/api/v1/topology', { signal });
}

export async function connectTopologyLink(payload: {
  source_project: string;
  target_kind: 'project' | 'postgres' | 'redis' | 'external';
  target_ref: string;
  network_name?: string;
}): Promise<{ link: unknown }> {
  return apiFetch('/api/v1/topology/connect', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function listAlertsAndChannels(signal?: AbortSignal): Promise<{
  channels: NotificationChannelView[];
  alerts: AlertEventView[];
  supported_events: string[];
}> {
  return apiFetch('/api/v1/alerts/channels', { signal });
}

export async function createNotificationChannel(payload: {
  name: string;
  kind: 'telegram' | 'discord' | 'webhook' | 'email';
  project_id?: string | null;
  enabled: boolean;
  min_severity: 'info' | 'warning' | 'critical';
  cooldown_secs: number;
  events: string[];
  config: Record<string, string>;
}): Promise<{ channel: NotificationChannelView }> {
  return apiFetch('/api/v1/alerts/channels', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function deleteNotificationChannel(id: string): Promise<{ deleted: boolean }> {
  return apiFetch(`/api/v1/alerts/channels/${encodeURIComponent(id)}`, { method: 'DELETE' });
}

export async function dispatchTestAlert(payload: {
  event_type: string;
  severity: string;
  title?: string;
  message?: string;
}): Promise<{ alert: AlertEventView }> {
  return apiFetch('/api/v1/alerts/dispatch', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}
