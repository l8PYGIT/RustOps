<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    bulkSetProjectSecrets,
    cancelDeployment,
    clearQueuedDeployments,
    createDomain,
    createProject,
    deleteDeployment,
    deleteDomain,
    deleteProject,
    deleteProjectSecret,
    deleteStack,
    formatTimestamp,
    generateWebhookSecret,
    getNginxSettings,
    getProject,
    getProjectDotenv,
    getProjectEnvReferences,
    isAbortError,
    listCredentialRepos,
    listCredentials,
    listProjects,
    listRegistryCredentials,
    listStacks,
    rollbackDeployment,
    runProjectLifecycle,
    runStackLifecycle,
    setProjectSecret,
    triggerDeploy,
    triggerStackDeploy,
    updateProject,
    type CredentialView,
    type NginxSettingsView,
    type NginxSslMode,
    type ProjectDetailResponse,
    type ProjectEnvReferencesView,
    type ProjectLifecycleAction,
    type ProjectView,
    type RegistryCredentialView,
    type RemoteRepoView,
    type SseSubscribe,
    type StackDeployMode,
    type StackOverviewView,
  } from '../lib/api';
  import ActionMenu from '../lib/ActionMenu.svelte';
  import DeployPolicyAndDryRun from '../lib/DeployPolicyAndDryRun.svelte';
  import ProjectLogsPanel from '../lib/ProjectLogsPanel.svelte';
  import ProjectRuntimeServicesTab from '../lib/ProjectRuntimeServicesTab.svelte';
  import StackBuilderPanel from '../lib/StackBuilderPanel.svelte';
  import StackCard from '../lib/StackCard.svelte';
  import StackModals, { type StackModalMode } from '../lib/StackModals.svelte';

  interface Props {
    subscribeSse: SseSubscribe;
    onOpenCredentials?: () => void;
    onOpenDatabases?: () => void;
  }

  let { subscribeSse, onOpenCredentials, onOpenDatabases }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';
  type DetailTab = 'runtime' | 'logs' | 'deployments' | 'stack' | 'env' | 'git' | 'domains';
  type ProjectsViewMode = 'grouped' | 'all';

  let viewState = $state<ViewState>('loading');
  let viewMode = $state<ProjectsViewMode>('grouped');
  let projects = $state<ProjectView[]>([]);
  let stacks = $state<StackOverviewView[]>([]);
  let credentials = $state<CredentialView[]>([]);
  let registryCredentials = $state<RegistryCredentialView[]>([]);
  let nginxSettings = $state<NginxSettingsView | null>(null);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  // Stack modal & action busy state
  let stackModalMode = $state<StackModalMode | null>(null);
  let busyStackAction = $state<string | null>(null);
  let busyProjectAction = $state<string | null>(null);

  let standaloneProjects = $derived(projects.filter((p) => !p.stack_id));

  // Create form state
  let showCreateForm = $state(false);
  let creating = $state(false);
  let formName = $state('');
  let formSlug = $state('');
  let slugTouched = $state(false);
  let formRepo = $state('');
  let formBranch = $state('main');
  let formRuntime = $state('auto');
  let formPort = $state<string | number>('');
  let formHealthPath = $state('');
  let formWorkingDir = $state('');
  let formCredentialId = $state('');
  let formGitToken = $state('');
  let formAutoDeploy = $state(false);
  let formStackId = $state('');
  let formDeployOrder = $state<string | number>('');

  // Remote repo picker state
  let remoteRepos = $state<RemoteRepoView[]>([]);
  let reposState = $state<'idle' | 'loading' | 'error' | 'loaded'>('idle');
  let reposError = $state<string | null>(null);
  let repoSearch = $state('');
  let reposController: AbortController | null = null;
  let reposSeq = 0;

  let filteredRepos = $derived(
    repoSearch.trim()
      ? remoteRepos.filter((r) =>
          `${r.full_name} ${r.description ?? ''}`
            .toLowerCase()
            .includes(repoSearch.trim().toLowerCase()),
        )
      : remoteRepos,
  );

  // Project Detail state
  let selectedSlug = $state<string | null>(null);
  let detailState = $state<'loading' | 'error' | 'synced'>('loading');
  let detail = $state<ProjectDetailResponse | null>(null);
  let envRefs = $state<ProjectEnvReferencesView | null>(null);
  let detailError = $state<string | null>(null);
  let activeTab = $state<DetailTab>('runtime');
  let logServiceFilter = $state<string>('all');
  let deploying = $state(false);
  let expandedLogId = $state<string | null>(null);
  let confirmDelete = $state(false);
  let deleting = $state(false);

  // Env vars form state
  let envMode = $state<'bulk' | 'single'>('bulk');
  let bulkDotenv = $state('');
  let bulkReplaceAll = $state(false);
  let loadingDotenv = $state(false);
  let savingBulkEnv = $state(false);
  let envKey = $state('');
  let envValue = $state('');
  let savingEnv = $state(false);

  let bulkLineCount = $derived(
    bulkDotenv
      .split('\n')
      .map((l) => l.trim())
      .filter((l) => l.length > 0 && !l.startsWith('#') && l.includes('=')).length,
  );

  // Git & Webhook settings state
  let editRepo = $state('');
  let editBranch = $state('main');
  let editRuntime = $state('auto');
  let editPort = $state<string | number>('');
  let editHealthPath = $state('');
  let editAutoDeploy = $state(false);
  let editCredentialId = $state('');
  let editRegistryCredentialId = $state('');
  let editReuseGitForGhcr = $state(false);
  let editGitToken = $state('');
  let savingSettings = $state(false);
  let generatingWebhook = $state(false);
  let revealedWebhookSecret = $state<string | null>(null);
  let copiedText = $state<string | null>(null);

  // Domain attach form state
  let domainName = $state('');
  let domainUpstream = $state('http://127.0.0.1:3000');
  let domainSslMode = $state<NginxSslMode>('http');
  let domainCertPath = $state('');
  let domainKeyPath = $state('');
  let applyingDomain = $state(false);
  let deletingDomainId = $state<string | null>(null);

  let listController: AbortController | null = null;
  let detailController: AbortController | null = null;
  let listSeq = 0;
  let detailSeq = 0;

  function slugify(raw: string): string {
    return raw
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .slice(0, 64);
  }

  function handleNameInput(value: string) {
    formName = value;
    if (!slugTouched) {
      formSlug = slugify(value);
    }
  }

  async function loadReposForCredential(credId: string) {
    reposController?.abort();
    repoSearch = '';
    if (!credId) {
      remoteRepos = [];
      reposState = 'idle';
      reposError = null;
      return;
    }
    const cred = credentials.find((c) => c.id === credId);
    if (cred && cred.provider !== 'github' && cred.provider !== 'gitlab') {
      remoteRepos = [];
      reposState = 'idle';
      reposError = null;
      return;
    }

    const controller = new AbortController();
    reposController = controller;
    const seq = ++reposSeq;
    reposState = 'loading';
    reposError = null;

    try {
      const res = await listCredentialRepos(credId, controller.signal);
      if (seq !== reposSeq) return;
      remoteRepos = res.repos;
      reposState = 'loaded';
    } catch (err) {
      if (isAbortError(err) || seq !== reposSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      reposError = err instanceof Error ? err.message : 'Unable to load repositories.';
      reposState = 'error';
    }
  }

  function handleCredentialSelect(credId: string) {
    formCredentialId = credId;
    void loadReposForCredential(credId);
  }

  function pickRemoteRepo(repo: RemoteRepoView) {
    formName = repo.name;
    formSlug = slugify(repo.name);
    slugTouched = false;
    formRepo = repo.clone_url;
    formBranch = repo.default_branch || 'main';
  }

  async function loadProjects(silent = false) {
    listController?.abort();
    const controller = new AbortController();
    listController = controller;
    const seq = ++listSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const [projRes, stackRes, credRes, regCredRes, nginxRes] = await Promise.all([
        listProjects(controller.signal),
        listStacks(controller.signal).catch(() => ({ stacks: [], total: 0 })),
        listCredentials(controller.signal).catch(() => ({ credentials: [], total: 0 })),
        listRegistryCredentials(controller.signal).catch(() => ({
          registry_credentials: [],
          total: 0,
        })),
        getNginxSettings(controller.signal).catch(() => null),
      ]);
      if (seq !== listSeq) return;
      projects = projRes.projects;
      stacks = stackRes.stacks;
      credentials = credRes.credentials;
      registryCredentials = regCredRes.registry_credentials;
      if (nginxRes) {
        nginxSettings = nginxRes.settings;
        domainSslMode = nginxRes.settings.default_ssl_mode;
        domainCertPath = nginxRes.settings.default_ssl_cert_path ?? '';
        domainKeyPath = nginxRes.settings.default_ssl_key_path ?? '';
      }
      viewState =
        projRes.projects.length === 0 && stackRes.stacks.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== listSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load projects.';
      viewState = 'error';
    }
  }

  async function openProject(slug: string, silent = false) {
    selectedSlug = slug;
    detailController?.abort();
    const controller = new AbortController();
    detailController = controller;
    const seq = ++detailSeq;

    if (!silent) {
      detailState = 'loading';
      detailError = null;
      confirmDelete = false;
      revealedWebhookSecret = null;
    }

    try {
      const [res, refs] = await Promise.all([
        getProject(slug, controller.signal),
        getProjectEnvReferences(slug, controller.signal).catch(() => null),
      ]);
      if (seq !== detailSeq) return;
      detail = res;
      envRefs = refs;
      editRepo = res.project.repository_url ?? '';
      editBranch = res.project.branch ?? 'main';
      editRuntime = res.project.runtime ?? 'auto';
      editPort = res.project.port ? String(res.project.port) : '';
      editHealthPath = res.project.healthcheck_path ?? '';
      editAutoDeploy = res.project.auto_deploy;
      editCredentialId = res.project.credential_id ?? '';
      editRegistryCredentialId = res.project.registry_credential_id ?? '';
      editReuseGitForGhcr = res.project.reuse_git_credential_for_ghcr ?? false;
      editGitToken = '';
      if (!domainName) {
        domainUpstream = `http://127.0.0.1:${res.project.port ?? 3000}`;
      }
      detailState = 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== detailSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      detailError = err instanceof Error ? err.message : 'Failed to load project.';
      detailState = 'error';
    }
  }

  function closeDetail() {
    selectedSlug = null;
    detail = null;
    envRefs = null;
    confirmDelete = false;
    revealedWebhookSecret = null;
    void loadProjects(true);
  }

  async function handleCreateProject(event: SubmitEvent) {
    event.preventDefault();
    if (creating) return;
    creating = true;
    feedback = null;

    try {
      const trimmedPort = String(formPort ?? '').trim();
      const portNum = trimmedPort ? Number.parseInt(trimmedPort, 10) : undefined;
      if (portNum !== undefined && (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535)) {
        feedback = { kind: 'err', text: 'Port must be a number between 1 and 65535.' };
        return;
      }
      const trimmedOrder = String(formDeployOrder ?? '').trim();
      const deployOrderNum =
        formStackId && trimmedOrder ? Number.parseInt(trimmedOrder, 10) : undefined;
      if (
        deployOrderNum !== undefined &&
        (!Number.isInteger(deployOrderNum) || deployOrderNum < 1 || deployOrderNum > 9999)
      ) {
        feedback = { kind: 'err', text: 'Deploy order must be a number between 1 and 9999.' };
        return;
      }

      const res = await createProject({
        name: formName.trim(),
        slug: (formSlug.trim() || slugify(formName)).toLowerCase(),
        repository_url: formRepo.trim() || undefined,
        branch: formBranch.trim() || 'main',
        runtime: formRuntime,
        port: portNum,
        healthcheck_path: formHealthPath.trim() || undefined,
        working_dir: formWorkingDir.trim() || undefined,
        credential_id: formCredentialId || undefined,
        git_token: formCredentialId ? undefined : formGitToken.trim() || undefined,
        auto_deploy: formAutoDeploy,
        stack_id: formStackId || undefined,
        deploy_order: deployOrderNum,
      });

      feedback = {
        kind: 'ok',
        text: `Project '${res.project.name}' created. Click Deploy Now to clone & start it.`,
      };
      showCreateForm = false;
      formName = '';
      formSlug = '';
      slugTouched = false;
      formRepo = '';
      formBranch = 'main';
      formRuntime = 'auto';
      formPort = '';
      formHealthPath = '';
      formWorkingDir = '';
      formCredentialId = '';
      formGitToken = '';
      formAutoDeploy = false;
      formStackId = '';
      formDeployOrder = '';

      await loadProjects(true);
      await openProject(res.project.slug);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to create project.',
      };
    } finally {
      creating = false;
    }
  }

  async function handleDeploy(slug: string) {
    if (deploying) return;
    deploying = true;
    feedback = null;
    try {
      const res = await triggerDeploy(slug);
      feedback = {
        kind: 'ok',
        text: `Deployment ${res.deployment_id} queued (job ${res.job_id}).`,
      };
      if (selectedSlug === slug) {
        activeTab = 'deployments';
        await openProject(slug, true);
      }
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to trigger deployment.',
      };
    } finally {
      deploying = false;
    }
  }

  let cancellingDeployIds = $state<Record<string, boolean>>({});
  let deletingDeployIds = $state<Record<string, boolean>>({});
  let clearingProjectQueued = $state(false);
  let projectQueuedCount = $derived(
    detail ? detail.deployments.filter((d) => d.state === 'queued').length : 0,
  );

  function isDeployCancellable(state: string): boolean {
    return state === 'queued' || state === 'cloning' || state === 'staging' || state === 'activating';
  }

  function isDeployDeletable(state: string): boolean {
    return state === 'queued' || state === 'cancelled' || state === 'failed' || state === 'rolled_back';
  }

  async function handleCancelDeployment(deploymentId: string) {
    if (!selectedSlug || cancellingDeployIds[deploymentId]) return;
    cancellingDeployIds = { ...cancellingDeployIds, [deploymentId]: true };
    feedback = null;
    try {
      await cancelDeployment(deploymentId);
      feedback = { kind: 'ok', text: `Deployment ${deploymentId} cancelled.` };
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to cancel deployment.',
      };
    } finally {
      const next = { ...cancellingDeployIds };
      delete next[deploymentId];
      cancellingDeployIds = next;
    }
  }

  async function handleDeleteDeployment(deploymentId: string) {
    if (!selectedSlug || deletingDeployIds[deploymentId]) return;
    deletingDeployIds = { ...deletingDeployIds, [deploymentId]: true };
    feedback = null;
    try {
      await deleteDeployment(deploymentId);
      if (expandedLogId === deploymentId) expandedLogId = null;
      feedback = { kind: 'ok', text: `Deployment ${deploymentId} removed.` };
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to remove deployment.',
      };
    } finally {
      const next = { ...deletingDeployIds };
      delete next[deploymentId];
      deletingDeployIds = next;
    }
  }

  async function handleClearProjectQueued() {
    if (!selectedSlug || !detail || clearingProjectQueued || projectQueuedCount === 0) return;
    clearingProjectQueued = true;
    feedback = null;
    try {
      const res = await clearQueuedDeployments(detail.project.id);
      feedback = {
        kind: 'ok',
        text:
          res.cleared === 0
            ? 'No queued deployments to clear.'
            : `Cleared ${res.cleared} queued ${res.cleared === 1 ? 'deployment' : 'deployments'}.`,
      };
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to clear queued deployments.',
      };
    } finally {
      clearingProjectQueued = false;
    }
  }

  async function handleRollback(deploymentId: string) {
    if (!selectedSlug) return;
    feedback = null;
    try {
      const res = await rollbackDeployment(deploymentId);
      feedback = { kind: 'ok', text: `Rollback queued (job ${res.job_id}).` };
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Rollback failed.',
      };
    }
  }

  async function handleAddEnv(event: SubmitEvent) {
    event.preventDefault();
    if (!selectedSlug || savingEnv) return;
    savingEnv = true;
    feedback = null;
    try {
      await setProjectSecret(selectedSlug, envKey.trim().toUpperCase(), envValue);
      feedback = { kind: 'ok', text: `Encrypted secret ${envKey.trim().toUpperCase()} saved.` };
      envKey = '';
      envValue = '';
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to save secret.',
      };
    } finally {
      savingEnv = false;
    }
  }

  async function handleLoadDotenv() {
    if (!selectedSlug || loadingDotenv) return;
    loadingDotenv = true;
    feedback = null;
    try {
      const res = await getProjectDotenv(selectedSlug);
      bulkDotenv = res.dotenv;
      bulkReplaceAll = true;
      envMode = 'bulk';
      feedback = {
        kind: 'ok',
        text:
          res.count > 0
            ? `Loaded ${res.count} existing variable(s) into the editor. Edit freely and click Save .env.`
            : 'No runtime variables stored yet — paste your .env content below.',
      };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed loading existing .env.',
      };
    } finally {
      loadingDotenv = false;
    }
  }

  async function handleBulkEnv(event: SubmitEvent) {
    event.preventDefault();
    if (!selectedSlug || savingBulkEnv) return;
    if (!bulkDotenv.trim() && !bulkReplaceAll) return;
    savingBulkEnv = true;
    feedback = null;
    try {
      const res = await bulkSetProjectSecrets(selectedSlug, bulkDotenv, bulkReplaceAll);
      const delMsg = res.deleted > 0 ? `, removed ${res.deleted}` : '';
      feedback = {
        kind: 'ok',
        text: `Saved ${res.imported} encrypted variable(s)${delMsg}.`,
      };
      bulkDotenv = '';
      bulkReplaceAll = false;
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to save .env variables.',
      };
    } finally {
      savingBulkEnv = false;
    }
  }

  async function handleDeleteEnv(key: string) {
    if (!selectedSlug) return;
    feedback = null;
    try {
      await deleteProjectSecret(selectedSlug, key);
      feedback = { kind: 'ok', text: `Deleted secret ${key}.` };
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to delete secret.',
      };
    }
  }

  async function handleSaveGitSettings(event: SubmitEvent) {
    event.preventDefault();
    if (!selectedSlug || savingSettings) return;
    savingSettings = true;
    feedback = null;

    try {
      const trimmedPort = String(editPort ?? '').trim();
      const portNum = trimmedPort ? Number.parseInt(trimmedPort, 10) : undefined;
      if (portNum !== undefined && (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535)) {
        feedback = { kind: 'err', text: 'Port must be between 1 and 65535.' };
        return;
      }

      await updateProject(selectedSlug, {
        repository_url: editRepo.trim(),
        branch: editBranch.trim() || 'main',
        runtime: editRuntime,
        port: portNum,
        clear_port: !trimmedPort,
        healthcheck_path: editHealthPath.trim(),
        auto_deploy: editAutoDeploy,
        credential_id: editCredentialId || undefined,
        clear_credential: !editCredentialId,
        registry_credential_id: editRegistryCredentialId || undefined,
        clear_registry_credential: !editRegistryCredentialId,
        reuse_git_credential_for_ghcr: editReuseGitForGhcr,
        git_token: editGitToken.trim() || undefined,
      });
      feedback = { kind: 'ok', text: 'Project Git & runtime settings updated.' };
      editGitToken = '';
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to update project settings.',
      };
    } finally {
      savingSettings = false;
    }
  }

  async function handleGenerateWebhookSecret() {
    if (!selectedSlug || generatingWebhook) return;
    generatingWebhook = true;
    feedback = null;
    try {
      const res = await generateWebhookSecret(selectedSlug);
      revealedWebhookSecret = res.webhook_secret;
      feedback = {
        kind: 'ok',
        text: 'New HMAC-SHA256 webhook secret generated. Copy it now — it will not be shown again.',
      };
      await openProject(selectedSlug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to generate webhook secret.',
      };
    } finally {
      generatingWebhook = false;
    }
  }

  async function handleAttachDomain(event: SubmitEvent) {
    event.preventDefault();
    if (!detail || applyingDomain) return;
    applyingDomain = true;
    feedback = null;
    try {
      const res = await createDomain({
        project_id: detail.project.id,
        domain: domainName.trim(),
        upstream: domainUpstream.trim(),
        ssl_enabled: domainSslMode !== 'http',
        ssl_mode: domainSslMode,
        ssl_cert_path: domainSslMode === 'custom' ? domainCertPath.trim() : null,
        ssl_key_path: domainSslMode === 'custom' ? domainKeyPath.trim() : null,
        force_https: nginxSettings?.default_force_https ?? true,
        websocket: nginxSettings?.default_websocket ?? true,
        proxy_buffering: nginxSettings?.default_proxy_buffering ?? false,
        client_max_body_size: nginxSettings?.default_client_max_body_size ?? '20m',
        proxy_read_timeout_secs: nginxSettings?.default_proxy_read_timeout_secs ?? 120,
      });
      feedback = {
        kind: 'ok',
        text: `Domain ${res.domain.domain} linked to ${res.domain.upstream} (${res.domain.ssl_mode.toUpperCase()}).`,
      };
      domainName = '';
      await openProject(detail.project.slug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to attach domain.',
      };
    } finally {
      applyingDomain = false;
    }
  }

  async function handleRemoveProjectDomain(domainId: string) {
    if (!detail || deletingDomainId) return;
    deletingDomainId = domainId;
    feedback = null;
    try {
      const res = await deleteDomain(domainId);
      feedback = { kind: 'ok', text: `Removed domain ${res.domain}.` };
      await openProject(detail.project.slug, true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to remove domain.',
      };
    } finally {
      deletingDomainId = null;
    }
  }

  async function handleDeleteProject() {
    if (!selectedSlug || deleting) return;
    deleting = true;
    feedback = null;
    try {
      await deleteProject(selectedSlug);
      feedback = { kind: 'ok', text: `Project '${selectedSlug}' deleted.` };
      closeDetail();
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to delete project.',
      };
    } finally {
      deleting = false;
    }
  }

  async function copyToClipboard(label: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copiedText = label;
      setTimeout(() => {
        if (copiedText === label) copiedText = null;
      }, 2000);
    } catch {
      feedback = { kind: 'err', text: 'Clipboard unavailable in this context.' };
    }
  }

  async function handleProjectLifecycle(slug: string, action: ProjectLifecycleAction) {
    if (busyProjectAction) return;
    busyProjectAction = `${slug}:${action}`;
    feedback = null;
    try {
      const res = await runProjectLifecycle(slug, action);
      feedback = { kind: 'ok', text: res.message };
      if (selectedSlug === slug) {
        void openProject(slug, true);
      } else {
        void loadProjects(true);
      }
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to ${action} project '${slug}'.`,
      };
    } finally {
      busyProjectAction = null;
    }
  }

  async function handleDeployStack(stackSlug: string, mode: StackDeployMode) {
    if (busyStackAction) return;
    busyStackAction = `${stackSlug}:deploy`;
    feedback = null;
    try {
      const res = await triggerStackDeploy(stackSlug, mode);
      feedback = {
        kind: 'ok',
        text: `Queued sequential ${mode === 'smart' ? 'Smart (Changed-Only)' : 'Force All'} stack deploy for '${stackSlug}' (job ${res.job_id.slice(0, 8)}).`,
      };
      void loadProjects(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed triggering deploy for stack '${stackSlug}'.`,
      };
    } finally {
      busyStackAction = null;
    }
  }

  async function handleStackLifecycle(stackSlug: string, action: ProjectLifecycleAction) {
    if (busyStackAction) return;
    busyStackAction = `${stackSlug}:${action}`;
    feedback = null;
    try {
      const res = await runStackLifecycle(stackSlug, action);
      feedback = {
        kind: res.failed === 0 ? 'ok' : 'err',
        text:
          res.failed === 0
            ? `Stack '${stackSlug}': ${action} completed across ${res.succeeded} project(s).`
            : `Stack '${stackSlug}': ${action} finished with ${res.succeeded} succeeded and ${res.failed} failed.`,
      };
      void loadProjects(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to ${action} stack '${stackSlug}'.`,
      };
    } finally {
      busyStackAction = null;
    }
  }

  async function handleDeleteStack(overview: StackOverviewView) {
    if (busyStackAction) return;
    busyStackAction = `${overview.stack.slug}:delete`;
    feedback = null;
    try {
      await deleteStack(overview.stack.slug);
      feedback = {
        kind: 'ok',
        text: `Deleted stack '${overview.stack.name}'. Member projects are now Standalone.`,
      };
      void loadProjects(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed deleting stack '${overview.stack.slug}'.`,
      };
    } finally {
      busyStackAction = null;
    }
  }

  function insertReferenceChip(expression: string, label: string) {
    if (envMode === 'single') {
      envValue = envValue ? `${envValue}${expression}` : expression;
      if (!envKey.trim()) {
        const cleanKey = label.replace(/[^A-Za-z0-9]+/g, '_').toUpperCase();
        envKey = cleanKey;
      }
    } else {
      const keyGuess = label.replace(/[^A-Za-z0-9]+/g, '_').toUpperCase();
      const line = `${keyGuess}=${expression}`;
      bulkDotenv = bulkDotenv.trim().length > 0 ? `${bulkDotenv.trimEnd()}\n${line}` : line;
    }
  }

  function stateStyle(state: string): string {
    if (state === 'succeeded') {
      return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
    }
    if (state === 'failed') {
      return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
    }
    if (['cloning', 'staging', 'activating', 'rolled_back'].includes(state)) {
      return 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);';
    }
    return 'background-color: var(--surface-elevated); color: var(--muted);';
  }

  function webhookFullUrl(path: string): string {
    if (typeof window !== 'undefined' && window.location.origin) {
      return `${window.location.origin}${path}`;
    }
    return path;
  }

  onMount(() => {
    void loadProjects();
    let sseTimer: ReturnType<typeof setTimeout> | null = null;
    let stackSseTimer: ReturnType<typeof setTimeout> | null = null;
    const unsubDep = subscribeSse('deployment.updated', () => {
      if (selectedSlug) {
        if (sseTimer) clearTimeout(sseTimer);
        sseTimer = setTimeout(() => {
          sseTimer = null;
          if (selectedSlug) {
            void openProject(selectedSlug, true);
          }
        }, 120);
      } else {
        if (stackSseTimer) clearTimeout(stackSseTimer);
        stackSseTimer = setTimeout(() => {
          stackSseTimer = null;
          void loadProjects(true);
        }, 180);
      }
    });
    const unsubJob = subscribeSse('job.updated', () => {
      if (selectedSlug) return;
      if (stackSseTimer) clearTimeout(stackSseTimer);
      stackSseTimer = setTimeout(() => {
        stackSseTimer = null;
        void loadProjects(true);
      }, 150);
    });
    return () => {
      if (sseTimer) clearTimeout(sseTimer);
      if (stackSseTimer) clearTimeout(stackSseTimer);
      listController?.abort();
      detailController?.abort();
      reposController?.abort();
      unsubDep();
      unsubJob();
    };
  });
</script>

{#if selectedSlug}
  <section class="space-y-6" aria-labelledby="project-detail-heading">
    <header class="flex flex-wrap items-start justify-between gap-4">
      <div class="space-y-1.5 min-w-0">
        <button
          type="button"
          class="text-xs font-medium hover:underline"
          style="color: var(--muted);"
          onclick={closeDetail}
        >
          ← Back to Projects
        </button>
        {#if detail}
          <div class="flex flex-wrap items-center gap-2.5">
            <h1 id="project-detail-heading" class="text-xl font-semibold tracking-tight">
              {detail.project.name}
            </h1>
            <span
              class="rounded-full border px-2.5 py-0.5 text-[11px] font-medium mono-tabular"
              style="background-color: var(--surface-elevated); color: var(--muted);"
            >
              {detail.project.runtime}
            </span>
            {#if detail.project.port}
              <span
                class="rounded-full border px-2.5 py-0.5 text-[11px] font-medium mono-tabular"
                style="background-color: var(--surface-elevated); color: var(--muted);"
              >
                127.0.0.1:{detail.project.port}
              </span>
            {/if}
            {#if detail.credential}
              <span
                class="rounded-full border px-2.5 py-0.5 text-[11px] font-medium"
                style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
              >
                Credential: {detail.credential.name}
              </span>
            {/if}
            {#if envRefs?.stack_slug}
              <span
                class="rounded-full border px-2.5 py-0.5 text-[11px] font-medium mono-tabular"
                style="background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--accent);"
              >
                Stack: {envRefs.stack_name ?? envRefs.stack_slug} · #{detail.project.deploy_order} · alias: {envRefs.effective_alias}
              </span>
            {/if}
            {#if envRefs?.stale_env}
              <span
                class="rounded-full border px-2.5 py-0.5 text-[11px] font-medium"
                style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
              >
                Env changed
              </span>
            {/if}
          </div>
          <p class="text-xs mono-tabular wrap-anywhere" style="color: var(--muted);">
            {#if detail.project.repository_url}
              {detail.project.repository_url} ({detail.project.branch ?? 'main'})
            {:else}
              {detail.project.working_dir}
            {/if}
          </p>
        {:else}
          <h1 id="project-detail-heading" class="text-xl font-semibold tracking-tight">
            {selectedSlug}
          </h1>
        {/if}
      </div>

      {#if detail}
        {@const projSlug = detail.project.slug}
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="btn-primary h-8 rounded-md px-3.5 text-xs font-medium disabled:opacity-60"
            onclick={() => handleDeploy(projSlug)}
            disabled={deploying}
          >
            {deploying ? 'Queueing…' : 'Deploy Now'}
          </button>
          <button
            type="button"
            class="btn-secondary h-8 rounded-md px-3 text-xs font-medium disabled:opacity-60"
            onclick={() => handleProjectLifecycle(projSlug, 'restart')}
            disabled={Boolean(busyProjectAction)}
          >
            Restart
          </button>
          {#if confirmDelete}
            <button
              type="button"
              class="btn-secondary h-8 rounded-md px-3 text-xs font-medium disabled:opacity-60"
              style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
              onclick={handleDeleteProject}
              disabled={deleting}
            >
              {deleting ? 'Deleting…' : 'Confirm Delete'}
            </button>
            <button
              type="button"
              class="btn-secondary h-8 rounded-md px-2.5 text-xs font-medium"
              onclick={() => (confirmDelete = false)}
            >
              Cancel
            </button>
          {:else}
            <ActionMenu
              label={`More actions for ${detail.project.name}`}
              items={[
                {
                  id: 'start',
                  label: 'Start',
                  disabled: Boolean(busyProjectAction),
                  onSelect: () => handleProjectLifecycle(projSlug, 'start'),
                },
                {
                  id: 'stop',
                  label: 'Stop',
                  tone: 'warn',
                  disabled: Boolean(busyProjectAction),
                  onSelect: () => handleProjectLifecycle(projSlug, 'stop'),
                },
                {
                  id: 'refresh',
                  label: 'Refresh',
                  dividerBefore: true,
                  onSelect: () => openProject(projSlug),
                },
                {
                  id: 'delete',
                  label: 'Delete Project…',
                  tone: 'danger',
                  dividerBefore: true,
                  onSelect: () => (confirmDelete = true),
                },
              ]}
            />
          {/if}
        </div>
      {/if}
    </header>

    {#if feedback}
      <div
        role={feedback.kind === 'err' ? 'alert' : 'status'}
        class="rounded-md border px-4 py-3 text-sm"
        style={feedback.kind === 'ok'
          ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
          : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
      >
        {feedback.text}
      </div>
    {/if}

    {#if detailState === 'loading'}
      <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
        <div class="h-8 rounded" style="background-color: var(--surface-elevated);"></div>
        <div class="h-24 rounded" style="background-color: var(--surface-elevated);"></div>
      </div>
    {:else if detailState === 'error' || !detail}
      <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
        <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load project</h2>
        <p class="mt-1 text-sm">{detailError}</p>
      </div>
    {:else}
      <div class="ro-tablist" role="tablist" aria-label="Project sections">
        {#each [
          { id: 'runtime', label: 'Runtime Services' },
          { id: 'logs', label: 'Logs' },
          { id: 'deployments', label: `Deployments (${detail.deployments.length})` },
          {
            id: 'stack',
            label:
              detail.project.stack_services.length > 0
                ? `Database & Services (${detail.project.stack_services.length})`
                : 'Database & Services',
          },
          { id: 'env', label: `Environment (${detail.secrets.length})` },
          { id: 'git', label: 'Git & Webhook' },
          { id: 'domains', label: `Domains (${detail.domains.length})` },
        ] as tab (tab.id)}
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === tab.id}
            class="ro-tab"
            onclick={() => (activeTab = tab.id as DetailTab)}
          >
            {tab.label}
          </button>
        {/each}
      </div>

      {#if activeTab === 'runtime'}
        <ProjectRuntimeServicesTab
          project={detail.project}
          onOpenLogsForService={(svc) => {
            logServiceFilter = svc;
            activeTab = 'logs';
          }}
          onFeedback={(kind, text) => {
            feedback = { kind, text };
          }}
        />
      {:else if activeTab === 'logs'}
        <ProjectLogsPanel project={detail.project} initialService={logServiceFilter} />
      {:else if activeTab === 'deployments'}
        {#if detail.deployments.length === 0}
          <div class="panel-card p-8 text-center space-y-3">
            <h2 class="text-base font-medium">No deployments yet</h2>
            <p class="text-sm" style="color: var(--muted);">
              Click <strong>Deploy Now</strong> to clone the repository, run secret scanning, build, and activate this project.
            </p>
            <button
              type="button"
              class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
              onclick={() => handleDeploy(detail!.project.slug)}
              disabled={deploying}
            >
              {deploying ? 'Queueing…' : 'Deploy Now'}
            </button>
          </div>
        {:else}
          <div class="space-y-3">
            {#if projectQueuedCount > 0}
              <div class="flex items-center justify-between gap-3 rounded-md border px-3.5 py-2.5 text-xs" style="background-color: var(--surface-elevated);">
                <span class="tabular-nums" style="color: var(--muted);">
                  {projectQueuedCount} queued {projectQueuedCount === 1 ? 'deployment' : 'deployments'} waiting in queue.
                </span>
                <button
                  type="button"
                  class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                  style="border-color: var(--err-border); color: var(--err);"
                  disabled={clearingProjectQueued}
                  onclick={handleClearProjectQueued}
                >
                  {clearingProjectQueued ? 'Clearing…' : `Clear Queued (${projectQueuedCount})`}
                </button>
              </div>
            {/if}
            {#each detail.deployments as dep (dep.id)}
              <article class="panel-card p-4 space-y-3">
                <div class="flex flex-wrap items-center justify-between gap-3">
                  <div class="flex flex-wrap items-center gap-2.5 min-w-0">
                    <span
                      class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap"
                      style={stateStyle(dep.state)}
                    >
                      {dep.state}
                    </span>
                    <span class="mono-tabular text-xs font-medium">{dep.release_id}</span>
                    {#if dep.commit_sha}
                      <span
                        class="rounded px-1.5 py-0.5 mono-tabular text-[11px] border"
                        style="background-color: var(--surface-elevated); color: var(--muted);"
                      >
                        {dep.commit_sha}
                      </span>
                    {/if}
                    <span class="mono-tabular text-xs" style="color: var(--muted);">
                      {formatTimestamp(dep.created_at)}
                    </span>
                  </div>

                  <div class="flex items-center gap-2">
                    {#if isDeployCancellable(dep.state)}
                      <button
                        type="button"
                        class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                        style="border-color: var(--warn-border); color: var(--warn);"
                        disabled={Boolean(cancellingDeployIds[dep.id])}
                        onclick={() => handleCancelDeployment(dep.id)}
                      >
                        {cancellingDeployIds[dep.id] ? 'Cancelling…' : 'Cancel'}
                      </button>
                    {/if}
                    {#if isDeployDeletable(dep.state)}
                      <button
                        type="button"
                        class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                        style="border-color: var(--err-border); color: var(--err);"
                        disabled={Boolean(deletingDeployIds[dep.id])}
                        onclick={() => handleDeleteDeployment(dep.id)}
                      >
                        {deletingDeployIds[dep.id] ? 'Removing…' : 'Remove'}
                      </button>
                    {/if}
                    {#if dep.build_log}
                      <button
                        type="button"
                        class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                        onclick={() => (expandedLogId = expandedLogId === dep.id ? null : dep.id)}
                      >
                        {expandedLogId === dep.id ? 'Hide Logs' : 'Build Logs'}
                      </button>
                    {/if}
                    {#if dep.previous_release_id}
                      <button
                        type="button"
                        class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                        onclick={() => handleRollback(dep.id)}
                      >
                        Rollback
                      </button>
                    {/if}
                  </div>
                </div>

                {#if dep.error_message}
                  <p class="text-xs wrap-anywhere" style="color: var(--err);">{dep.error_message}</p>
                {:else if dep.health_result && dep.health_result !== 'skipped'}
                  <p class="text-xs" style="color: var(--muted);">Healthcheck: {dep.health_result}</p>
                {/if}

                {#if expandedLogId === dep.id && dep.build_log}
                  <pre
                    class="rounded-md border p-3 text-xs mono-tabular overflow-x-auto max-h-80 overflow-y-auto whitespace-pre-wrap wrap-anywhere"
                    style="background-color: var(--bg);"
                  >{dep.build_log}</pre>
                {/if}
              </article>
            {/each}
          </div>
        {/if}
      {:else if activeTab === 'stack'}
        <StackBuilderPanel
          project={detail.project}
          {onOpenDatabases}
          onProjectUpdated={(next, note) => {
            if (detail) {
              detail = { ...detail, project: next };
            }
            if (note) {
              feedback = { kind: 'ok', text: note };
            }
            void openProject(next.slug, true);
          }}
        />
      {:else if activeTab === 'env'}
        <div class="space-y-4">
          <div class="panel-card p-4 flex flex-wrap items-center gap-3 text-xs">
            <span style="color: var(--muted);">Stored encrypted at rest (XChaCha20-Poly1305). Values are never returned to the browser.</span>
            <span
              class="rounded-full border px-2 py-0.5"
              style={detail.has_git_token
                ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                : 'background-color: var(--surface-elevated); color: var(--muted);'}
            >
              GIT_TOKEN: {detail.has_git_token ? 'Configured' : 'Not set'}
            </span>
            <span
              class="rounded-full border px-2 py-0.5"
              style={detail.has_webhook_secret
                ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                : 'background-color: var(--surface-elevated); color: var(--muted);'}
            >
              WEBHOOK_SECRET: {detail.has_webhook_secret ? 'Configured' : 'Not set'}
            </span>
          </div>

          {#if envRefs?.stale_env}
            <div
              class="rounded-md border px-4 py-3 flex flex-wrap items-center justify-between gap-3 text-xs"
              style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
            >
              <span>
                Environment changed (Stack Shared Env, sibling reference, or project secrets differ from the running release). Redeploy to apply.
              </span>
              <button
                type="button"
                class="btn-primary rounded-md px-3 py-1.5 text-xs font-medium shrink-0"
                onclick={() => handleDeploy(detail!.project.slug)}
                disabled={deploying}
              >
                Redeploy Now
              </button>
            </div>
          {/if}

          {#if envRefs?.env_error}
            <div
              role="alert"
              class="rounded-md border px-4 py-3 text-xs wrap-anywhere"
              style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
            >
              Reference resolution warning: {envRefs.env_error}
            </div>
          {/if}

          {#if envRefs?.stack_slug}
            <div class="panel-card p-4 space-y-3">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="text-xs font-semibold">
                  Stack Wiring &amp; 1-Click Reference Variables ({envRefs.stack_name ?? envRefs.stack_slug})
                </div>
                {#if envRefs.network_name}
                  <span class="text-[11px] mono-tabular" style="color: var(--muted);">
                    net: {envRefs.network_name} · alias: {envRefs.effective_alias}
                  </span>
                {/if}
              </div>

              {#if envRefs.inherited_keys.length > 0 || envRefs.overridden_keys.length > 0}
                <div class="flex flex-wrap items-center gap-1.5 text-[11px]">
                  <span style="color: var(--muted);">Inherited from Stack:</span>
                  {#each envRefs.inherited_keys as key (key)}
                    <span
                      class="rounded border px-2 py-0.5 mono-tabular"
                      style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
                    >
                      {key}
                    </span>
                  {/each}
                  {#each envRefs.overridden_keys as key (key)}
                    <span
                      class="rounded border px-2 py-0.5 mono-tabular"
                      style="background-color: var(--surface-elevated); color: var(--muted);"
                      title="Overridden by a project-level secret"
                    >
                      {key} (overridden)
                    </span>
                  {/each}
                </div>
              {/if}

              {#if envRefs.chips.length > 0}
                <div class="space-y-1.5">
                  <div class="text-[11px]" style="color: var(--muted);">
                    Click any chip to insert into the editor below:
                  </div>
                  <div class="flex flex-wrap gap-1.5">
                    {#each envRefs.chips as chip (chip.expression)}
                      <button
                        type="button"
                        class="btn-secondary rounded-md px-2.5 py-1 text-[11px] mono-tabular"
                        title={chip.preview ? `Resolves to ${chip.preview}` : 'Resolves securely at deploy time'}
                        onclick={() => insertReferenceChip(chip.expression, chip.label)}
                      >
                        + {chip.expression}
                      </button>
                    {/each}
                  </div>
                </div>
              {/if}
            </div>
          {/if}

          <div class="panel-card p-5 space-y-4">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="inline-flex rounded-md border p-0.5" style="background-color: var(--bg);">
                <button
                  type="button"
                  class="rounded px-3 py-1 text-xs font-medium"
                  style={envMode === 'bulk'
                    ? 'background-color: var(--accent); color: var(--accent-text);'
                    : 'color: var(--muted);'}
                  onclick={() => (envMode = 'bulk')}
                >
                  Bulk .env Editor
                </button>
                <button
                  type="button"
                  class="rounded px-3 py-1 text-xs font-medium"
                  style={envMode === 'single'
                    ? 'background-color: var(--accent); color: var(--accent-text);'
                    : 'color: var(--muted);'}
                  onclick={() => (envMode = 'single')}
                >
                  Single Variable
                </button>
              </div>
              {#if envMode === 'bulk'}
                <div class="flex flex-wrap items-center gap-2.5">
                  <span class="text-xs mono-tabular" style="color: var(--muted);">
                    {bulkLineCount} variable{bulkLineCount === 1 ? '' : 's'} detected
                  </span>
                  <button
                    type="button"
                    class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                    onclick={handleLoadDotenv}
                    disabled={loadingDotenv}
                  >
                    {loadingDotenv ? 'Loading…' : 'Load Current .env'}
                  </button>
                </div>
              {/if}
            </div>

            {#if envMode === 'bulk'}
              <form class="space-y-3" onsubmit={handleBulkEnv}>
                <label for="bulk-dotenv" class="block text-xs font-medium" style="color: var(--muted);">
                  Paste or edit .env content (KEY=VALUE per line — click <strong>Load Current .env</strong> to edit existing values)
                </label>
                <textarea
                  id="bulk-dotenv"
                  rows="8"
                  spellcheck="false"
                  placeholder={'# Paste your .env file here\nDATABASE_URL=postgres://...\nBOT_TOKEN=123456:ABC...\nNODE_ENV=production'}
                  bind:value={bulkDotenv}
                  class="w-full rounded-md border px-3 py-2.5 text-base sm:text-xs mono-tabular leading-relaxed"
                  style="background-color: var(--bg); color: var(--text);"
                ></textarea>
                <div class="flex flex-wrap items-center justify-between gap-3">
                  <label class="inline-flex items-center gap-2 text-xs cursor-pointer">
                    <input type="checkbox" bind:checked={bulkReplaceAll} />
                    <span>Replace all (delete runtime variables removed from editor)</span>
                  </label>
                  <div class="flex items-center gap-2">
                    {#if bulkDotenv}
                      <button
                        type="button"
                        class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
                        onclick={() => {
                          bulkDotenv = '';
                          bulkReplaceAll = false;
                        }}
                      >
                        Clear
                      </button>
                    {/if}
                    <button
                      type="submit"
                      class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
                      disabled={savingBulkEnv || (bulkLineCount === 0 && !bulkReplaceAll)}
                    >
                      {savingBulkEnv ? 'Encrypting & Saving…' : `Save .env (${bulkLineCount})`}
                    </button>
                  </div>
                </div>
              </form>
            {:else}
              <form class="grid grid-cols-1 md:grid-cols-3 gap-3 items-end" onsubmit={handleAddEnv}>
                <div>
                  <label for="env-key" class="block text-xs font-medium mb-1" style="color: var(--muted);">Key (UPPER_SNAKE_CASE)</label>
                  <input
                    id="env-key"
                    type="text"
                    required
                    placeholder="DATABASE_URL"
                    bind:value={envKey}
                    class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                    style="background-color: var(--bg); color: var(--text);"
                  />
                </div>
                <div>
                  <label for="env-value" class="block text-xs font-medium mb-1" style="color: var(--muted);">Secret Value</label>
                  <input
                    id="env-value"
                    type="password"
                    autocomplete="new-password"
                    autocorrect="off"
                    autocapitalize="none"
                    spellcheck="false"
                    data-1p-ignore
                    data-lpignore="true"
                    required
                    placeholder="••••••••••••"
                    bind:value={envValue}
                    class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                    style="background-color: var(--bg); color: var(--text);"
                  />
                </div>
                <button
                  type="submit"
                  class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
                  disabled={savingEnv}
                >
                  {savingEnv ? 'Encrypting…' : 'Add / Update Secret'}
                </button>
              </form>
            {/if}
          </div>

          {#if detail.secrets.length === 0}
            <div class="panel-card p-6 text-center text-sm" style="color: var(--muted);">
              No environment secrets configured yet.
            </div>
          {:else}
            <div class="panel-card overflow-hidden">
              <table class="w-full text-left border-collapse text-sm">
                <thead>
                  <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
                    <th class="py-2.5 px-4 font-medium">Key</th>
                    <th class="py-2.5 px-4 font-medium">Value</th>
                    <th class="py-2.5 px-4 font-medium">Updated</th>
                    <th class="py-2.5 px-4 font-medium text-right">Action</th>
                  </tr>
                </thead>
                <tbody class="divide-y">
                  {#each detail.secrets as sec (sec.id)}
                    <tr class="table-row">
                      <td class="py-2.5 px-4 mono-tabular text-xs font-medium">{sec.key}</td>
                      <td class="py-2.5 px-4 mono-tabular text-xs" style="color: var(--muted);">•••••••• (v{sec.key_version})</td>
                      <td class="py-2.5 px-4 mono-tabular text-xs" style="color: var(--muted);">{formatTimestamp(sec.updated_at)}</td>
                      <td class="py-2.5 px-4 text-right">
                        <button
                          type="button"
                          class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                          style="color: var(--err);"
                          onclick={() => handleDeleteEnv(sec.key)}
                        >
                          Remove
                        </button>
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
        </div>
      {:else if activeTab === 'git'}
        <div class="space-y-5">
          <DeployPolicyAndDryRun
            project={detail.project}
            onTriggerDeploy={() => void handleDeploy(detail!.project.slug)}
          />
        <div class="grid grid-cols-1 lg:grid-cols-2 gap-5">
          <form class="panel-card p-5 space-y-4" onsubmit={handleSaveGitSettings}>
            <h2 class="text-sm font-semibold">Repository & Runtime</h2>
            <div class="space-y-3">
              <div>
                <label for="edit-repo" class="block text-xs font-medium mb-1" style="color: var(--muted);">Git Repository URL</label>
                <input
                  id="edit-repo"
                  type="text"
                  placeholder="https://github.com/user/repo.git"
                  bind:value={editRepo}
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                  style="background-color: var(--bg); color: var(--text);"
                />
              </div>
              <div class="grid grid-cols-2 gap-3">
                <div>
                  <label for="edit-branch" class="block text-xs font-medium mb-1" style="color: var(--muted);">Branch</label>
                  <input
                    id="edit-branch"
                    type="text"
                    bind:value={editBranch}
                    class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                    style="background-color: var(--bg); color: var(--text);"
                  />
                </div>
                <div>
                  <label for="edit-runtime" class="block text-xs font-medium mb-1" style="color: var(--muted);">Runtime</label>
                  <select
                    id="edit-runtime"
                    bind:value={editRuntime}
                    class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
                    style="background-color: var(--bg); color: var(--text);"
                  >
                    <option value="auto">Auto-detect</option>
                    <option value="compose">Docker Compose</option>
                    <option value="docker">Dockerfile / Node</option>
                    <option value="static">Static Site (Nginx)</option>
                    <option value="python">Python (uv)</option>
                    <option value="files">Files Only</option>
                  </select>
                </div>
              </div>
              <div class="grid grid-cols-2 gap-3">
                <div>
                  <label for="edit-port" class="block text-xs font-medium mb-1" style="color: var(--muted);">Loopback Port</label>
                  <input
                    id="edit-port"
                    type="number"
                    min="1"
                    max="65535"
                    placeholder="3000"
                    bind:value={editPort}
                    class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                    style="background-color: var(--bg); color: var(--text);"
                  />
                </div>
                <div>
                  <label for="edit-hc" class="block text-xs font-medium mb-1" style="color: var(--muted);">Healthcheck Path (optional)</label>
                  <input
                    id="edit-hc"
                    type="text"
                    autocomplete="off"
                    autocorrect="off"
                    autocapitalize="none"
                    spellcheck="false"
                    data-1p-ignore
                    data-lpignore="true"
                    placeholder="/health"
                    bind:value={editHealthPath}
                    class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                    style="background-color: var(--bg); color: var(--text);"
                  />
                </div>
              </div>
              <div>
                <div class="flex items-center justify-between mb-1">
                  <label for="edit-cred" class="block text-xs font-medium" style="color: var(--muted);">
                    Saved Git Credential
                  </label>
                  {#if onOpenCredentials}
                    <button
                      type="button"
                      class="text-[11px] hover:underline"
                      style="color: var(--muted);"
                      onclick={onOpenCredentials}
                    >
                      Manage Credentials →
                    </button>
                  {/if}
                </div>
                <select
                  id="edit-cred"
                  bind:value={editCredentialId}
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
                  style="background-color: var(--bg); color: var(--text);"
                >
                  <option value="">None (Public repo / per-project GIT_TOKEN)</option>
                  {#each credentials as c (c.id)}
                    <option value={c.id}>{c.name} ({c.provider})</option>
                  {/each}
                </select>
              </div>
              <div>
                <label for="edit-token" class="block text-xs font-medium mb-1" style="color: var(--muted);">
                  Per-Project Token Override (optional — leave blank to use Saved Credential)
                </label>
                <input
                  id="edit-token"
                  type="password"
                  autocomplete="new-password"
                  autocorrect="off"
                  autocapitalize="none"
                  spellcheck="false"
                  data-1p-ignore
                  data-lpignore="true"
                  placeholder={detail.has_git_token ? 'Per-project token set (enter new to rotate)' : 'ghp_... (only if not using a saved credential)'}
                  bind:value={editGitToken}
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                  style="background-color: var(--bg); color: var(--text);"
                />
              </div>
              <div class="pt-3 border-t space-y-3">
                <div>
                  <div class="flex items-center justify-between mb-1">
                    <label for="edit-registry-cred" class="block text-xs font-medium" style="color: var(--muted);">
                      Container Registry Credential (GHCR / Docker Hub / Custom)
                    </label>
                    {#if onOpenCredentials}
                      <button
                        type="button"
                        class="text-[11px] hover:underline"
                        style="color: var(--muted);"
                        onclick={onOpenCredentials}
                      >
                        Manage Registries →
                      </button>
                    {/if}
                  </div>
                  <select
                    id="edit-registry-cred"
                    bind:value={editRegistryCredentialId}
                    class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
                    style="background-color: var(--bg); color: var(--text);"
                  >
                    <option value="">None (Public images / Global default registries)</option>
                    {#each registryCredentials as r (r.id)}
                      <option value={r.id}>{r.name} ({r.registry}{r.is_default ? ' · Default' : ''})</option>
                    {/each}
                  </select>
                </div>

                <label class="flex items-start gap-2 text-xs cursor-pointer">
                  <input
                    id="edit-reuse-ghcr"
                    type="checkbox"
                    class="mt-0.5"
                    bind:checked={editReuseGitForGhcr}
                  />
                  <span>
                    <span class="font-medium">Reuse project's GitHub Git Credential for <code class="mono-tabular">ghcr.io</code></span>
                    <span class="block text-[11px] mt-0.5" style="color: var(--muted);">
                      Requires the linked GitHub PAT to include <code class="mono-tabular">read:packages</code>. Overridden if a dedicated <code class="mono-tabular">ghcr.io</code> registry credential is selected above.
                    </span>
                  </span>
                </label>
              </div>
              <label class="inline-flex items-center gap-2 text-xs cursor-pointer">
                <input type="checkbox" bind:checked={editAutoDeploy} />
                <span>Auto-deploy on signed GitHub push webhook</span>
              </label>
            </div>
            <button
              type="submit"
              class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
              disabled={savingSettings}
            >
              {savingSettings ? 'Saving…' : 'Save Settings'}
            </button>
          </form>

          <div class="panel-card p-5 space-y-4">
            <h2 class="text-sm font-semibold">GitHub Auto-Deploy Webhook</h2>
            <p class="text-xs leading-relaxed" style="color: var(--muted);">
              Add this webhook in your GitHub repository under <strong>Settings → Webhooks → Add webhook</strong>
              with Content type <code class="mono-tabular">application/json</code> and <strong>Just the push event</strong>.
            </p>

            <div class="space-y-1.5">
              <div class="text-xs font-medium" style="color: var(--muted);">Payload URL</div>
              <div class="flex items-center gap-2">
                <code
                  class="flex-1 rounded-md border px-3 py-2 text-xs mono-tabular wrap-anywhere"
                  style="background-color: var(--bg);"
                >
                  {webhookFullUrl(detail.webhook_path)}
                </code>
                <button
                  type="button"
                  class="btn-secondary rounded-md px-3 py-2 text-xs font-medium whitespace-nowrap"
                  onclick={() => copyToClipboard('url', webhookFullUrl(detail!.webhook_path))}
                >
                  {copiedText === 'url' ? 'Copied' : 'Copy'}
                </button>
              </div>
            </div>

            <div class="space-y-2">
              <div class="flex items-center justify-between gap-2">
                <span class="text-xs font-medium" style="color: var(--muted);">HMAC-SHA256 Secret</span>
                <button
                  type="button"
                  class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                  onclick={handleGenerateWebhookSecret}
                  disabled={generatingWebhook}
                >
                  {generatingWebhook
                    ? 'Generating…'
                    : detail.has_webhook_secret
                      ? 'Rotate Secret'
                      : 'Generate Secret'}
                </button>
              </div>

              {#if revealedWebhookSecret}
                <div class="flex items-center gap-2">
                  <code
                    class="flex-1 rounded-md border px-3 py-2 text-xs mono-tabular wrap-anywhere"
                    style="background-color: var(--ok-bg); border-color: var(--ok-border);"
                  >
                    {revealedWebhookSecret}
                  </code>
                  <button
                    type="button"
                    class="btn-secondary rounded-md px-3 py-2 text-xs font-medium whitespace-nowrap"
                    onclick={() => copyToClipboard('secret', revealedWebhookSecret!)}
                  >
                    {copiedText === 'secret' ? 'Copied' : 'Copy'}
                  </button>
                </div>
              {:else}
                <p class="text-xs" style="color: var(--muted);">
                  {detail.has_webhook_secret
                    ? 'A webhook secret is configured. Rotate it to reveal a fresh secret.'
                    : 'No webhook secret generated yet.'}
                </p>
              {/if}
            </div>
          </div>
        </div>
        </div>
      {:else}
        <div class="space-y-4">
          {#if nginxSettings?.auto_subdomain_enabled && nginxSettings.base_domain}
            <div class="panel-card px-4 py-3 text-xs flex flex-wrap items-center justify-between gap-2">
              <span>
                Auto-subdomain active: deployments with a port automatically provision
                <code class="mono-tabular font-medium">
                  {detail.project.slug.replace(/_/g, '-')}.{nginxSettings.base_domain}
                </code>
                ({nginxSettings.default_ssl_mode.toUpperCase()}).
              </span>
              <button
                type="button"
                class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                onclick={() => {
                  if (!detail || !nginxSettings?.base_domain) return;
                  domainName = `${detail.project.slug.replace(/_/g, '-')}.${nginxSettings.base_domain}`;
                }}
              >
                Fill Subdomain
              </button>
            </div>
          {/if}

          <form class="panel-card p-5 space-y-3" onsubmit={handleAttachDomain}>
            <div class="grid grid-cols-1 md:grid-cols-4 gap-3 items-end">
              <div>
                <label for="proj-domain" class="block text-xs font-medium mb-1" style="color: var(--muted);">Domain</label>
                <input
                  id="proj-domain"
                  type="text"
                  required
                  placeholder={nginxSettings?.base_domain ? `${detail.project.slug}.${nginxSettings.base_domain}` : 'app.example.com'}
                  bind:value={domainName}
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
                  style="background-color: var(--bg); color: var(--text);"
                />
              </div>
              <div>
                <label for="proj-upstream" class="block text-xs font-medium mb-1" style="color: var(--muted);">Loopback Upstream</label>
                <input
                  id="proj-upstream"
                  type="text"
                  required
                  bind:value={domainUpstream}
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                  style="background-color: var(--bg); color: var(--text);"
                />
              </div>
              <div>
                <label for="proj-ssl-mode" class="block text-xs font-medium mb-1" style="color: var(--muted);">SSL Mode</label>
                <select
                  id="proj-ssl-mode"
                  bind:value={domainSslMode}
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
                  style="background-color: var(--bg); color: var(--text);"
                >
                  <option value="http">HTTP Only</option>
                  <option value="custom">Custom / Wildcard Cert</option>
                  <option value="certbot">Certbot SSL</option>
                </select>
              </div>
              <button
                type="submit"
                class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
                disabled={applyingDomain}
              >
                {applyingDomain ? 'Applying…' : 'Attach Domain'}
              </button>
            </div>

            {#if domainSslMode === 'custom'}
              <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
                <input
                  type="text"
                  required
                  placeholder="/etc/ssl/certs/l8py.crt"
                  bind:value={domainCertPath}
                  aria-label="SSL Certificate Path"
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                  style="background-color: var(--bg); color: var(--text);"
                />
                <input
                  type="text"
                  required
                  placeholder="/etc/ssl/private/l8py.key"
                  bind:value={domainKeyPath}
                  aria-label="SSL Private Key Path"
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                  style="background-color: var(--bg); color: var(--text);"
                />
              </div>
            {/if}
          </form>

          {#if detail.domains.length === 0}
            <div class="panel-card p-6 text-center text-sm" style="color: var(--muted);">
              No domains attached to this project yet.
            </div>
          {:else}
            <div class="panel-card overflow-hidden">
              <table class="w-full text-left border-collapse text-sm">
                <thead>
                  <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
                    <th class="py-2.5 px-4 font-medium">Domain</th>
                    <th class="py-2.5 px-4 font-medium">Upstream</th>
                    <th class="py-2.5 px-4 font-medium">SSL</th>
                    <th class="py-2.5 px-4 font-medium">Nginx Config</th>
                    <th class="py-2.5 px-4 font-medium text-right">Action</th>
                  </tr>
                </thead>
                <tbody class="divide-y">
                  {#each detail.domains as d (d.id)}
                    <tr class="table-row">
                      <td class="py-2.5 px-4 text-xs font-medium">
                        <a
                          href={`${d.ssl_enabled ? 'https' : 'http'}://${d.domain}`}
                          target="_blank"
                          rel="noopener noreferrer"
                          class="hover:underline"
                        >
                          {d.domain}
                        </a>
                        {#if d.auto_managed}
                          <span class="ml-1.5 rounded-full border px-1.5 py-0.5 text-[10px]" style="color: var(--muted);">
                            Auto
                          </span>
                        {/if}
                      </td>
                      <td class="py-2.5 px-4 mono-tabular text-xs">{d.upstream}</td>
                      <td class="py-2.5 px-4 text-xs uppercase">{d.ssl_mode}</td>
                      <td class="py-2.5 px-4 mono-tabular text-xs wrap-anywhere" style="color: var(--muted);">{d.config_path}</td>
                      <td class="py-2.5 px-4 text-right">
                        <button
                          type="button"
                          class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                          style="color: var(--err);"
                          disabled={deletingDomainId === d.id}
                          onclick={() => handleRemoveProjectDomain(d.id)}
                        >
                          {deletingDomainId === d.id ? 'Removing…' : 'Remove'}
                        </button>
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
        </div>
      {/if}
    {/if}
  </section>
{:else}
  <section class="space-y-6" aria-labelledby="projects-heading">
    <header class="flex flex-wrap items-center justify-between gap-4">
      <div>
        <h1 id="projects-heading" class="text-xl font-semibold tracking-tight">Projects &amp; Stacks</h1>
        <p class="text-sm mt-0.5" style="color: var(--muted);">
          Deploy standalone repos or group related repositories into isolated App Stacks with shared env &amp; ordered deploys.
        </p>
      </div>

      <div class="flex flex-wrap items-center gap-2">
        <div
          class="inline-flex rounded-md border p-0.5"
          style="background-color: var(--bg);"
          role="group"
          aria-label="Projects view mode"
        >
          <button
            type="button"
            class="rounded px-2.5 py-1 text-xs font-medium"
            style={viewMode === 'grouped'
              ? 'background-color: var(--accent); color: var(--accent-text);'
              : 'color: var(--muted);'}
            onclick={() => (viewMode = 'grouped')}
          >
            Grouped
          </button>
          <button
            type="button"
            class="rounded px-2.5 py-1 text-xs font-medium"
            style={viewMode === 'all'
              ? 'background-color: var(--accent); color: var(--accent-text);'
              : 'color: var(--muted);'}
            onclick={() => (viewMode = 'all')}
          >
            All ({projects.length})
          </button>
        </div>
        <button
          type="button"
          class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
          onclick={() => (stackModalMode = { kind: 'create' })}
        >
          + New Stack
        </button>
        <button
          type="button"
          class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium"
          onclick={() => (showCreateForm = !showCreateForm)}
        >
          {showCreateForm ? 'Close Form' : '+ New Project'}
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
          onclick={() => loadProjects()}
        >
          Refresh
        </button>
      </div>
    </header>

    {#if feedback}
      <div
        role={feedback.kind === 'err' ? 'alert' : 'status'}
        class="rounded-md border px-4 py-3 text-sm"
        style={feedback.kind === 'ok'
          ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
          : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
      >
        {feedback.text}
      </div>
    {/if}

    {#if showCreateForm}
      <form class="panel-card p-5 space-y-4" onsubmit={handleCreateProject}>
        <div class="flex flex-wrap items-center justify-between gap-2">
          <h2 class="text-sm font-semibold">Import Git Repository / Create Project</h2>
          <span class="text-xs" style="color: var(--muted);">
            Select a saved GitHub/GitLab credential to browse &amp; import repos, or paste any Git URL.
          </span>
        </div>

        <div class="rounded-md border p-3.5 space-y-3" style="background-color: var(--surface-elevated);">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <label for="new-cred" class="block text-xs font-medium">
              1. Saved Git Credential (auto-loads GitHub / GitLab repositories)
            </label>
            {#if onOpenCredentials}
              <button
                type="button"
                class="text-xs font-medium hover:underline"
                style="color: var(--muted);"
                onclick={onOpenCredentials}
              >
                + Add / Manage Credentials →
              </button>
            {/if}
          </div>

          <div class="flex flex-wrap items-center gap-2">
            <select
              id="new-cred"
              value={formCredentialId}
              onchange={(e) => handleCredentialSelect((e.currentTarget as HTMLSelectElement).value)}
              class="flex-1 min-w-56 rounded-md border px-3 py-2 text-base sm:text-xs"
              style="background-color: var(--bg); color: var(--text);"
            >
              <option value="">None (Public repo / one-off token)</option>
              {#each credentials as c (c.id)}
                <option value={c.id}>{c.name} ({c.provider})</option>
              {/each}
            </select>
            {#if formCredentialId}
              <button
                type="button"
                class="btn-secondary rounded-md px-3 py-2 text-xs font-medium disabled:opacity-60"
                onclick={() => loadReposForCredential(formCredentialId)}
                disabled={reposState === 'loading'}
              >
                {reposState === 'loading' ? 'Loading…' : 'Reload Repos'}
              </button>
            {/if}
          </div>

          {#if reposState === 'loading'}
            <div class="text-xs py-2 animate-pulse" style="color: var(--muted);">
              Fetching repositories from provider…
            </div>
          {:else if reposState === 'error'}
            <div class="rounded border px-3 py-2 text-xs flex items-center justify-between gap-2" style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);">
              <span class="wrap-anywhere">{reposError}</span>
              <button
                type="button"
                class="btn-secondary rounded px-2 py-1 text-[11px] shrink-0"
                onclick={() => loadReposForCredential(formCredentialId)}
              >
                Retry
              </button>
            </div>
          {:else if reposState === 'loaded'}
            <div class="space-y-2">
              <input
                type="search"
                aria-label="Filter repositories"
                placeholder="Search {remoteRepos.length} repositories…"
                bind:value={repoSearch}
                class="w-full rounded-md border px-3 py-1.5 text-base sm:text-xs"
                style="background-color: var(--bg); color: var(--text);"
              />
              {#if filteredRepos.length === 0}
                <div class="text-xs py-2 text-center" style="color: var(--muted);">
                  No repositories match "{repoSearch}".
                </div>
              {:else}
                <div class="max-h-52 overflow-y-auto rounded-md border divide-y" style="background-color: var(--bg);">
                  {#each filteredRepos as repo (repo.full_name)}
                    <div class="px-3 py-2 flex items-center justify-between gap-3">
                      <div class="min-w-0">
                        <div class="flex items-center gap-2">
                          <span class="text-xs font-medium truncate">{repo.full_name}</span>
                          <span
                            class="rounded-full border px-1.5 py-0.5 text-[10px] shrink-0"
                            style="background-color: var(--surface-elevated); color: var(--muted);"
                          >
                            {repo.private ? 'Private' : 'Public'}
                          </span>
                          <span class="mono-tabular text-[11px] shrink-0" style="color: var(--muted);">
                            {repo.default_branch}
                          </span>
                        </div>
                        {#if repo.description}
                          <p class="text-[11px] truncate mt-0.5" style="color: var(--muted);">{repo.description}</p>
                        {/if}
                      </div>
                      <button
                        type="button"
                        class="btn-secondary rounded px-2.5 py-1 text-xs font-medium shrink-0"
                        onclick={() => pickRemoteRepo(repo)}
                      >
                        {formRepo === repo.clone_url ? 'Selected' : 'Import'}
                      </button>
                    </div>
                  {/each}
                </div>
              {/if}
            </div>
          {/if}
        </div>

        <div class="grid grid-cols-1 md:grid-cols-2 gap-3.5">
          <div>
            <label for="new-name" class="block text-xs font-medium mb-1" style="color: var(--muted);">Project Name</label>
            <input
              id="new-name"
              type="text"
              required
              placeholder="My Web App"
              value={formName}
              oninput={(e) => handleNameInput((e.currentTarget as HTMLInputElement).value)}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          <div>
            <label for="new-slug" class="block text-xs font-medium mb-1" style="color: var(--muted);">Slug</label>
            <input
              id="new-slug"
              type="text"
              required
              placeholder="my-web-app"
              bind:value={formSlug}
              oninput={() => (slugTouched = true)}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          <div class="md:col-span-2">
            <label for="new-repo" class="block text-xs font-medium mb-1" style="color: var(--muted);">GitHub / Git Repository URL</label>
            <input
              id="new-repo"
              type="text"
              placeholder="https://github.com/username/repository.git"
              bind:value={formRepo}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          <div>
            <label for="new-branch" class="block text-xs font-medium mb-1" style="color: var(--muted);">Branch</label>
            <input
              id="new-branch"
              type="text"
              placeholder="main"
              bind:value={formBranch}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          <div>
            <label for="new-runtime" class="block text-xs font-medium mb-1" style="color: var(--muted);">Runtime Mode</label>
            <select
              id="new-runtime"
              bind:value={formRuntime}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
              style="background-color: var(--bg); color: var(--text);"
            >
              <option value="auto">Auto-detect (rustops.toml / Compose / Dockerfile / Node / Static)</option>
              <option value="compose">Docker Compose</option>
              <option value="docker">Dockerfile / Node.js</option>
              <option value="static">Static Site (Nginx)</option>
              <option value="python">Python (uv)</option>
              <option value="files">Local Files Only</option>
            </select>
          </div>
          <div>
            <label for="new-port" class="block text-xs font-medium mb-1" style="color: var(--muted);">Loopback Port (optional if set in rustops.toml)</label>
            <input
              id="new-port"
              type="number"
              min="1"
              max="65535"
              placeholder="Auto from rustops.toml (e.g. 3000)"
              bind:value={formPort}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          <div>
            <label for="new-hc" class="block text-xs font-medium mb-1" style="color: var(--muted);">Healthcheck Path (optional if set in rustops.toml)</label>
            <input
              id="new-hc"
              type="text"
              placeholder="/health or /"
              bind:value={formHealthPath}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          {#if !formCredentialId}
            <div>
              <label for="new-token" class="block text-xs font-medium mb-1" style="color: var(--muted);">
                One-off GitHub Token / PAT (optional)
              </label>
              <input
                id="new-token"
                type="password"
                autocomplete="new-password"
                autocorrect="off"
                autocapitalize="none"
                spellcheck="false"
                data-1p-ignore
                data-lpignore="true"
                placeholder="ghp_... (or select a Saved Credential above)"
                bind:value={formGitToken}
                class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                style="background-color: var(--bg); color: var(--text);"
              />
            </div>
          {/if}
          <div>
            <label for="new-dir" class="block text-xs font-medium mb-1" style="color: var(--muted);">Local Directory (only if no Git URL)</label>
            <input
              id="new-dir"
              type="text"
              placeholder="/srv/rustops/apps/my-app"
              bind:value={formWorkingDir}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          {#if stacks.length > 0}
            <div>
              <label for="new-stack" class="block text-xs font-medium mb-1" style="color: var(--muted);">Assign to App Stack (optional)</label>
              <select
                id="new-stack"
                bind:value={formStackId}
                class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
                style="background-color: var(--bg); color: var(--text);"
              >
                <option value="">Standalone (no stack)</option>
                {#each stacks as st (st.stack.id)}
                  <option value={st.stack.id}>{st.stack.name} ({st.stack.slug})</option>
                {/each}
              </select>
            </div>
            {#if formStackId}
              <div>
                <label for="new-deploy-order" class="block text-xs font-medium mb-1" style="color: var(--muted);">
                  Deploy Order (lower deploys first)
                </label>
                <input
                  id="new-deploy-order"
                  type="number"
                  min="1"
                  max="9999"
                  placeholder="100 (e.g. 10 for API, 20 for consumer)"
                  bind:value={formDeployOrder}
                  class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                  style="background-color: var(--bg); color: var(--text);"
                />
              </div>
            {/if}
          {/if}
        </div>

        <div class="flex flex-wrap items-center justify-between gap-3 pt-1">
          <label class="inline-flex items-center gap-2 text-xs cursor-pointer">
            <input type="checkbox" bind:checked={formAutoDeploy} />
            <span>Enable Auto-Deploy on signed GitHub webhook pushes</span>
          </label>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
              onclick={() => (showCreateForm = false)}
            >
              Cancel
            </button>
            <button
              type="submit"
              class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
              disabled={creating}
            >
              {creating ? 'Creating…' : 'Create Project'}
            </button>
          </div>
        </div>
      </form>
    {/if}

    {#if viewState === 'loading'}
      <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
        {#each [1, 2, 3] as row (row)}
          <div class="h-12 rounded" style="background-color: var(--surface-elevated);"></div>
        {/each}
      </div>
    {:else if viewState === 'error'}
      <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
        <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load projects</h2>
        <p class="mt-1 text-sm">{errorMessage}</p>
        <button type="button" class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium" onclick={() => loadProjects()}>
          Retry
        </button>
      </div>
    {:else if viewState === 'empty'}
      <div class="panel-card p-8 text-center space-y-3">
        <h2 class="text-base font-medium">No projects yet</h2>
        <p class="text-sm max-w-md mx-auto" style="color: var(--muted);">
          Connect a GitHub repository to deploy Docker Compose, Dockerfile, Node.js, or Static sites directly to this server.
        </p>
        <button
          type="button"
          class="btn-primary rounded-md px-4 py-2 text-xs font-medium"
          onclick={() => (showCreateForm = true)}
        >
          + New Project
        </button>
      </div>
    {:else if viewMode === 'grouped' && stacks.length > 0}
      <div class="space-y-6">
        <div class="space-y-4">
          {#each stacks as overview (overview.stack.id)}
            <StackCard
              {overview}
              {busyStackAction}
              {busyProjectAction}
              onOpenProject={(slug) => openProject(slug)}
              onDeployProject={(slug) => handleDeploy(slug)}
              onProjectLifecycle={(slug, action) => handleProjectLifecycle(slug, action)}
              onDeployStack={(slug, mode) => handleDeployStack(slug, mode)}
              onStackLifecycle={(slug, action) => handleStackLifecycle(slug, action)}
              onOpenMembers={(ov) => (stackModalMode = { kind: 'members', overview: ov })}
              onOpenSharedEnv={(ov) => (stackModalMode = { kind: 'env', overview: ov })}
              onEditStack={(ov) => (stackModalMode = { kind: 'edit', overview: ov })}
              onDeleteStack={(ov) => handleDeleteStack(ov)}
            />
          {/each}
        </div>

        {#if standaloneProjects.length > 0}
          <div class="space-y-3">
            <h2 class="text-xs font-semibold uppercase tracking-wider" style="color: var(--muted);">
              Standalone Projects ({standaloneProjects.length})
            </h2>
            <div class="rw-canvas p-4 sm:p-5">
              <div class="rw-grid">
                {#each standaloneProjects as p (p.id)}
                  <article class="rw-tile p-4 flex flex-col justify-between gap-3.5 min-w-0">
                    <div class="space-y-2 min-w-0">
                      <div class="flex items-start justify-between gap-2 min-w-0">
                        <button
                          type="button"
                          class="min-w-0 flex-1 text-left"
                          onclick={() => openProject(p.slug)}
                        >
                          <h3 class="text-sm font-semibold truncate">{p.name}</h3>
                          <div class="mono-tabular text-[11px] truncate" style="color: var(--muted);">
                            {p.slug} · {p.runtime}
                          </div>
                        </button>
                        <ActionMenu
                          label={`Lifecycle actions for ${p.name}`}
                          compact
                          disabled={Boolean(busyProjectAction)}
                          items={[
                            {
                              id: 'deploy',
                              label: 'Deploy now',
                              disabled: deploying,
                              onSelect: () => handleDeploy(p.slug),
                            },
                            {
                              id: 'start',
                              label: 'Start',
                              dividerBefore: true,
                              onSelect: () => handleProjectLifecycle(p.slug, 'start'),
                            },
                            {
                              id: 'restart',
                              label: 'Restart',
                              onSelect: () => handleProjectLifecycle(p.slug, 'restart'),
                            },
                            {
                              id: 'stop',
                              label: 'Stop',
                              tone: 'danger',
                              dividerBefore: true,
                              onSelect: () => handleProjectLifecycle(p.slug, 'stop'),
                            },
                          ]}
                        />
                      </div>

                      <div
                        class="text-[11px] mono-tabular truncate"
                        style="color: var(--muted);"
                        title={p.repository_url ? `${p.repository_url} · ${p.branch ?? 'main'}` : p.working_dir}
                      >
                        {#if p.repository_url}
                          {p.repository_url} · {p.branch ?? 'main'}
                        {:else}
                          {p.working_dir}
                        {/if}
                      </div>

                      <div class="flex flex-wrap items-center gap-1.5 text-[11px]">
                        {#if p.port}
                          <span class="rounded border px-1.5 py-0.5 mono-tabular" style="background-color: var(--bg); color: var(--muted);">
                            :{p.port}
                          </span>
                        {/if}
                        {#if p.auto_deploy}
                          <span
                            class="rounded px-1.5 py-0.5 text-[10px] font-medium"
                            style="background-color: var(--ok-bg); color: var(--ok);"
                          >
                            Auto-deploy
                          </span>
                        {/if}
                      </div>
                    </div>

                    <div
                      class="flex items-center justify-end gap-2 pt-3 border-t"
                      style="border-color: var(--border-subtle);"
                    >
                      <button
                        type="button"
                        class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium"
                        onclick={() => openProject(p.slug)}
                      >
                        Manage
                      </button>
                    </div>
                  </article>
                {/each}
              </div>
            </div>
          </div>
        {/if}
      </div>
    {:else}
      <div class="rw-canvas p-4 sm:p-5">
        <div class="rw-grid">
          {#each projects as p (p.id)}
            <article class="rw-tile p-4 flex flex-col justify-between gap-3.5 min-w-0">
              <div class="space-y-2 min-w-0">
                <div class="flex items-start justify-between gap-2 min-w-0">
                  <button
                    type="button"
                    class="min-w-0 flex-1 text-left"
                    onclick={() => openProject(p.slug)}
                  >
                    <h2 class="text-sm font-semibold truncate">{p.name}</h2>
                    <div class="mono-tabular text-[11px] truncate" style="color: var(--muted);">
                      {p.slug} · {p.runtime}
                    </div>
                  </button>
                  <ActionMenu
                    label={`Lifecycle actions for ${p.name}`}
                    compact
                    disabled={Boolean(busyProjectAction)}
                    items={[
                      {
                        id: 'deploy',
                        label: 'Deploy now',
                        disabled: deploying,
                        onSelect: () => handleDeploy(p.slug),
                      },
                      {
                        id: 'start',
                        label: 'Start',
                        dividerBefore: true,
                        onSelect: () => handleProjectLifecycle(p.slug, 'start'),
                      },
                      {
                        id: 'restart',
                        label: 'Restart',
                        onSelect: () => handleProjectLifecycle(p.slug, 'restart'),
                      },
                      {
                        id: 'stop',
                        label: 'Stop',
                        tone: 'danger',
                        dividerBefore: true,
                        onSelect: () => handleProjectLifecycle(p.slug, 'stop'),
                      },
                    ]}
                  />
                </div>

                <div
                  class="text-[11px] mono-tabular truncate"
                  style="color: var(--muted);"
                  title={p.repository_url ? `${p.repository_url} · ${p.branch ?? 'main'}` : p.working_dir}
                >
                  {#if p.repository_url}
                    {p.repository_url} · {p.branch ?? 'main'}
                  {:else}
                    {p.working_dir}
                  {/if}
                </div>

                <div class="flex flex-wrap items-center gap-1.5 text-[11px]">
                  {#if p.port}
                    <span class="rounded border px-1.5 py-0.5 mono-tabular" style="background-color: var(--bg); color: var(--muted);">
                      :{p.port}
                    </span>
                  {/if}
                  {#if p.stack_id}
                    {@const parentStack = stacks.find((s) => s.stack.id === p.stack_id)}
                    <span
                      class="rounded px-1.5 py-0.5 mono-tabular text-[10px]"
                      style="background-color: var(--accent-soft); color: var(--accent);"
                    >
                      {parentStack?.stack.slug ?? 'stack'} · #{p.deploy_order}
                    </span>
                  {/if}
                  {#if p.auto_deploy}
                    <span
                      class="rounded px-1.5 py-0.5 text-[10px] font-medium"
                      style="background-color: var(--ok-bg); color: var(--ok);"
                    >
                      Auto-deploy
                    </span>
                  {/if}
                </div>
              </div>

              <div
                class="flex items-center justify-end gap-2 pt-3 border-t"
                style="border-color: var(--border-subtle);"
              >
                <button
                  type="button"
                  class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium"
                  onclick={() => openProject(p.slug)}
                >
                  Manage
                </button>
              </div>
            </article>
          {/each}
        </div>
      </div>
    {/if}

    <StackModals
      mode={stackModalMode}
      allProjects={projects}
      onClose={() => (stackModalMode = null)}
      onSaved={(msg) => {
        feedback = { kind: 'ok', text: msg };
        void loadProjects(true);
      }}
    />
  </section>
{/if}
