<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    createDomain,
    deleteDomain,
    getNginxSettings,
    getSslStatus,
    isAbortError,
    issueDomainSsl,
    listDomains,
    listProjects,
    migrateLegacyNginx,
    scanLegacyNginx,
    updateNginxSettings,
    type DomainView,
    type LegacyNginxFileView,
    type LegacyNginxScanResponse,
    type MigrateSitePayload,
    type NginxSettingsView,
    type NginxSslMode,
    type ProjectView,
  } from '../lib/api';

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';
  type ActiveTab = 'sites' | 'defaults' | 'migrate';

  interface EditableMigrationSite {
    selected: boolean;
    domain: string;
    upstream: string;
    ssl_mode: NginxSslMode;
    ssl_cert_path: string;
    ssl_key_path: string;
    force_https: boolean;
    websocket: boolean;
    proxy_buffering: boolean;
    client_max_body_size: string;
    proxy_read_timeout_secs: number;
    cert_expired: boolean | null;
    notes: string[];
  }

  let activeTab = $state<ActiveTab>('sites');
  let viewState = $state<ViewState>('loading');
  let domains = $state<DomainView[]>([]);
  let projects = $state<ProjectView[]>([]);
  let sslStatus = $state<{ certbot_available: boolean; detail: string } | null>(null);
  let settings = $state<NginxSettingsView | null>(null);
  let legacyScan = $state<LegacyNginxScanResponse | null>(null);
  let scanningLegacy = $state(false);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  // Managed Sites toolbar & composer state
  let searchQuery = $state('');
  let showComposer = $state(false);
  let editingDomain = $state<string | null>(null);
  let newDomain = $state('');
  let newUpstream = $state('http://127.0.0.1:8000');
  let newProjectId = $state('');
  let newSslMode = $state<NginxSslMode>('http');
  let newSslCertPath = $state('');
  let newSslKeyPath = $state('');
  let newForceHttps = $state(true);
  let newWebsocket = $state(true);
  let newDisableBuffering = $state(true);
  let newMaxBodySize = $state('20m');
  let newReadTimeout = $state(120);
  let newIssueCert = $state(false);
  let submitting = $state(false);

  // Row action states
  let issuingDomainId = $state<string | null>(null);
  let deletingDomainId = $state<string | null>(null);
  let confirmDeleteId = $state<string | null>(null);

  // Auto-subdomain defaults form state
  let cfgBaseDomain = $state('');
  let cfgAutoEnabled = $state(false);
  let cfgSslMode = $state<NginxSslMode>('http');
  let cfgCertPath = $state('');
  let cfgKeyPath = $state('');
  let cfgForceHttps = $state(true);
  let cfgWebsocket = $state(true);
  let cfgDisableBuffering = $state(true);
  let cfgMaxBodySize = $state('20m');
  let cfgReadTimeout = $state(120);
  let cfgCertbotEmail = $state('');
  let savingSettings = $state(false);

  // Legacy migration editable state keyed by file path
  let migrationDrafts = $state<Record<string, EditableMigrationSite[]>>({});
  let disableSourceByFile = $state<Record<string, boolean>>({});
  let migratingFile = $state<string | null>(null);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  let projectById = $derived(new Map(projects.map((p) => [p.id, p])));

  let tlsCount = $derived(domains.filter((d) => d.ssl_enabled).length);

  let filteredDomains = $derived.by(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return domains;
    return domains.filter((d) => {
      const linked = d.project_id ? projectById.get(d.project_id)?.slug ?? '' : '';
      return (
        d.domain.toLowerCase().includes(q) ||
        d.upstream.toLowerCase().includes(q) ||
        d.ssl_mode.toLowerCase().includes(q) ||
        linked.toLowerCase().includes(q)
      );
    });
  });

  let legacyCandidates = $derived(
    (legacyScan?.files ?? []).filter((f) => !f.is_rustops_managed && f.sites.length > 0),
  );

  let hasWildcardDefaults = $derived(
    Boolean((settings?.default_ssl_cert_path || cfgCertPath) && (settings?.default_ssl_key_path || cfgKeyPath)),
  );

  function hydrateSettingsForm(s: NginxSettingsView) {
    cfgBaseDomain = s.base_domain ?? '';
    cfgAutoEnabled = s.auto_subdomain_enabled;
    cfgSslMode = s.default_ssl_mode;
    cfgCertPath = s.default_ssl_cert_path ?? '';
    cfgKeyPath = s.default_ssl_key_path ?? '';
    cfgForceHttps = s.default_force_https;
    cfgWebsocket = s.default_websocket;
    cfgDisableBuffering = !s.default_proxy_buffering;
    cfgMaxBodySize = s.default_client_max_body_size ?? '20m';
    cfgReadTimeout = s.default_proxy_read_timeout_secs || 120;
    cfgCertbotEmail = s.certbot_email ?? '';
  }

  function applySettingsDefaultsToSiteForm(s: NginxSettingsView | null) {
    if (!s || editingDomain) return;
    newSslMode = s.default_ssl_mode;
    newSslCertPath = s.default_ssl_cert_path ?? '';
    newSslKeyPath = s.default_ssl_key_path ?? '';
    newForceHttps = s.default_force_https;
    newWebsocket = s.default_websocket;
    newDisableBuffering = !s.default_proxy_buffering;
    newMaxBodySize = s.default_client_max_body_size ?? '20m';
    newReadTimeout = s.default_proxy_read_timeout_secs || 120;
  }

  function buildMigrationDrafts(scan: LegacyNginxScanResponse) {
    const nextDrafts: Record<string, EditableMigrationSite[]> = {};
    const nextDisable: Record<string, boolean> = {};
    for (const f of scan.files) {
      if (f.is_rustops_managed) continue;
      nextDisable[f.path] = true;
      nextDrafts[f.path] = f.sites.map((s) => ({
        selected: Boolean(s.upstream),
        domain: s.domain,
        upstream: s.upstream ?? 'http://127.0.0.1:8000',
        ssl_mode: s.ssl_mode,
        ssl_cert_path: s.ssl_cert_path ?? '',
        ssl_key_path: s.ssl_key_path ?? '',
        force_https: true,
        websocket: s.websocket || true,
        proxy_buffering: s.proxy_buffering,
        client_max_body_size: s.client_max_body_size ?? '20m',
        proxy_read_timeout_secs: s.proxy_read_timeout_secs || 120,
        cert_expired: s.cert_expired,
        notes: s.notes,
      }));
    }
    migrationDrafts = nextDrafts;
    disableSourceByFile = nextDisable;
  }

  async function loadAll(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const [domRes, sslRes, settingsRes, projRes, legacyRes] = await Promise.all([
        listDomains(controller.signal),
        getSslStatus(controller.signal).catch(() => null),
        getNginxSettings(controller.signal).catch(() => null),
        listProjects(controller.signal).catch(() => ({ projects: [] })),
        scanLegacyNginx(controller.signal).catch(() => null),
      ]);
      if (seq !== loadSeq) return;
      domains = domRes.domains;
      sslStatus = sslRes;
      projects = projRes.projects;
      if (settingsRes) {
        settings = settingsRes.settings;
        hydrateSettingsForm(settingsRes.settings);
        if (!silent) applySettingsDefaultsToSiteForm(settingsRes.settings);
      }
      if (legacyRes) {
        legacyScan = legacyRes;
        buildMigrationDrafts(legacyRes);
      }
      viewState = domRes.domains.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load domains.';
      viewState = 'error';
    }
  }

  async function handleRescanLegacy() {
    if (scanningLegacy) return;
    scanningLegacy = true;
    feedback = null;
    try {
      const scan = await scanLegacyNginx();
      legacyScan = scan;
      buildMigrationDrafts(scan);
      const count = scan.files.filter((f) => !f.is_rustops_managed && f.sites.length > 0).length;
      feedback = {
        kind: 'ok',
        text: `Scanned /etc/nginx: found ${count} legacy config file${count === 1 ? '' : 's'} and ${scan.certbot_certs.length} Certbot certificate${scan.certbot_certs.length === 1 ? '' : 's'}.`,
      };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to scan legacy Nginx configs.',
      };
    } finally {
      scanningLegacy = false;
    }
  }

  function openNewDomainComposer() {
    editingDomain = null;
    newDomain = '';
    newUpstream = 'http://127.0.0.1:8000';
    newProjectId = '';
    newIssueCert = false;
    applySettingsDefaultsToSiteForm(settings);
    showComposer = true;
    activeTab = 'sites';
    feedback = null;
  }

  function handleProjectPickerChange(projectId: string) {
    newProjectId = projectId;
    const proj = projectById.get(projectId);
    if (!proj) return;
    if (proj.port) {
      newUpstream = `http://127.0.0.1:${proj.port}`;
    }
    if (!editingDomain && settings?.base_domain) {
      newDomain = `${proj.slug.replace(/_/g, '-')}.${settings.base_domain}`;
    }
  }

  function startEditDomain(d: DomainView) {
    editingDomain = d.domain;
    newDomain = d.domain;
    newUpstream = d.upstream;
    newProjectId = d.project_id ?? '';
    newSslMode = d.ssl_mode;
    newSslCertPath = d.ssl_cert_path ?? '';
    newSslKeyPath = d.ssl_key_path ?? '';
    newForceHttps = d.force_https;
    newWebsocket = d.websocket;
    newDisableBuffering = !d.proxy_buffering;
    newMaxBodySize = d.client_max_body_size ?? '20m';
    newReadTimeout = d.proxy_read_timeout_secs || 120;
    newIssueCert = false;
    showComposer = true;
    activeTab = 'sites';
    feedback = null;
  }

  function closeComposer() {
    showComposer = false;
    editingDomain = null;
    newDomain = '';
    newProjectId = '';
    newIssueCert = false;
    applySettingsDefaultsToSiteForm(settings);
  }

  async function handleSubmitSite(event: SubmitEvent) {
    event.preventDefault();
    if (submitting) return;
    submitting = true;
    feedback = null;
    try {
      const res = await createDomain({
        project_id: newProjectId || undefined,
        domain: newDomain.trim(),
        upstream: newUpstream.trim(),
        ssl_enabled: newSslMode !== 'http',
        ssl_mode: newSslMode,
        ssl_cert_path: newSslMode === 'custom' ? newSslCertPath.trim() : null,
        ssl_key_path: newSslMode === 'custom' ? newSslKeyPath.trim() : null,
        force_https: newForceHttps,
        websocket: newWebsocket,
        proxy_buffering: !newDisableBuffering,
        client_max_body_size: newMaxBodySize.trim() || null,
        proxy_read_timeout_secs: Number(newReadTimeout) || 120,
        issue_cert: newSslMode === 'certbot' && newIssueCert,
      });
      feedback = {
        kind: 'ok',
        text: `Applied ${res.domain.domain} → ${res.domain.upstream} (${res.domain.ssl_mode.toUpperCase()}, ${res.reloaded ? 'Nginx reloaded' : 'saved'}).`,
      };
      closeComposer();
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to apply domain.',
      };
    } finally {
      submitting = false;
    }
  }

  async function handleIssueSsl(d: DomainView) {
    if (issuingDomainId) return;
    issuingDomainId = d.id;
    feedback = null;
    try {
      const res = await issueDomainSsl(d.id);
      feedback = {
        kind: 'ok',
        text: `Let's Encrypt certificate active for ${res.domain.domain} (${res.reloaded ? 'Nginx reloaded' : 'saved'}).`,
      };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to issue Certbot SSL certificate.',
      };
    } finally {
      issuingDomainId = null;
    }
  }

  async function handleDeleteDomain(d: DomainView) {
    if (deletingDomainId) return;
    deletingDomainId = d.id;
    feedback = null;
    try {
      const res = await deleteDomain(d.id);
      confirmDeleteId = null;
      feedback = {
        kind: 'ok',
        text: `Removed ${res.domain} (${res.reloaded ? 'Nginx reloaded' : 'config removed'}).`,
      };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to delete domain.',
      };
    } finally {
      deletingDomainId = null;
    }
  }

  async function handleSaveSettings(event: SubmitEvent) {
    event.preventDefault();
    if (savingSettings) return;
    savingSettings = true;
    feedback = null;
    try {
      const res = await updateNginxSettings({
        base_domain: cfgBaseDomain.trim() || null,
        auto_subdomain_enabled: cfgAutoEnabled,
        default_ssl_mode: cfgSslMode,
        default_ssl_cert_path: cfgCertPath.trim() || null,
        default_ssl_key_path: cfgKeyPath.trim() || null,
        default_force_https: cfgForceHttps,
        default_websocket: cfgWebsocket,
        default_proxy_buffering: !cfgDisableBuffering,
        default_client_max_body_size: cfgMaxBodySize.trim() || null,
        default_proxy_read_timeout_secs: Number(cfgReadTimeout) || 120,
        certbot_email: cfgCertbotEmail.trim() || null,
      });
      settings = res.settings;
      hydrateSettingsForm(res.settings);
      applySettingsDefaultsToSiteForm(res.settings);
      feedback = {
        kind: 'ok',
        text: res.settings.auto_subdomain_enabled
          ? `Auto-subdomain enabled for *.${res.settings.base_domain} (${res.settings.default_ssl_mode.toUpperCase()}).`
          : 'Nginx & auto-subdomain defaults saved.',
      };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to save Nginx settings.',
      };
    } finally {
      savingSettings = false;
    }
  }

  function setAllDraftsSelected(filePath: string, selected: boolean) {
    const list = migrationDrafts[filePath];
    if (!list) return;
    for (const item of list) {
      item.selected = selected;
    }
  }

  function applyWildcardToDraft(filePath: string, idx: number) {
    const list = migrationDrafts[filePath];
    if (!list || !list[idx]) return;
    const cert = settings?.default_ssl_cert_path || cfgCertPath;
    const key = settings?.default_ssl_key_path || cfgKeyPath;
    if (!cert || !key) return;
    list[idx].ssl_mode = 'custom';
    list[idx].ssl_cert_path = cert;
    list[idx].ssl_key_path = key;
    list[idx].cert_expired = false;
  }

  async function handleMigrateFile(file: LegacyNginxFileView) {
    if (migratingFile) return;
    const draftSites = (migrationDrafts[file.path] ?? []).filter((s) => s.selected);
    if (draftSites.length === 0) {
      feedback = { kind: 'err', text: 'Select at least one site to migrate.' };
      return;
    }

    migratingFile = file.path;
    feedback = null;
    try {
      const payloadSites: MigrateSitePayload[] = draftSites.map((s) => ({
        domain: s.domain.trim(),
        upstream: s.upstream.trim(),
        ssl_mode: s.ssl_mode,
        ssl_cert_path: s.ssl_mode === 'custom' ? s.ssl_cert_path.trim() : null,
        ssl_key_path: s.ssl_mode === 'custom' ? s.ssl_key_path.trim() : null,
        force_https: s.force_https,
        websocket: s.websocket,
        proxy_buffering: s.proxy_buffering,
        client_max_body_size: s.client_max_body_size.trim() || null,
        proxy_read_timeout_secs: Number(s.proxy_read_timeout_secs) || 120,
      }));
      const res = await migrateLegacyNginx({
        source_path: file.path,
        sites: payloadSites,
        disable_source: disableSourceByFile[file.path] ?? true,
      });
      feedback = {
        kind: 'ok',
        text: `Migrated ${res.migrated.length} site${res.migrated.length === 1 ? '' : 's'} into RustOps (${res.reloaded ? 'Nginx reloaded' : 'verified'}). Backup saved at ${res.backup_path}.`,
      };
      await loadAll(true);
      activeTab = 'sites';
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Legacy Nginx migration failed (rolled back).',
      };
    } finally {
      migratingFile = null;
    }
  }

  function sslBadgeLabel(mode: NginxSslMode): string {
    if (mode === 'custom') return 'Wildcard / Custom TLS';
    if (mode === 'certbot') return 'Certbot TLS';
    return 'HTTP Only';
  }

  function sslBadgeStyle(mode: NginxSslMode): string {
    if (mode === 'http') {
      return 'background-color: var(--surface-elevated); color: var(--muted);';
    }
    return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
  }

  onMount(() => {
    void loadAll();
    return () => activeController?.abort();
  });
</script>

<section class="space-y-6" aria-labelledby="domains-heading">
  <!-- Page Header -->
  <header class="flex flex-wrap items-start justify-between gap-4">
    <div class="space-y-1">
      <h1 id="domains-heading" class="text-xl font-semibold tracking-tight">Nginx Manager &amp; Domains</h1>
      <p class="text-sm" style="color: var(--muted);">
        Reverse-proxy routing in <code class="mono-tabular text-xs">/etc/nginx/conf.d/</code>, automatic project subdomains, TLS certificates, and atomic legacy migration.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="btn-secondary rounded-lg px-3 py-2 text-xs font-medium"
        onclick={() => loadAll()}
      >
        Refresh
      </button>
      <button
        type="button"
        class="btn-primary rounded-lg px-3.5 py-2 text-xs font-medium"
        onclick={() => (showComposer && !editingDomain ? closeComposer() : openNewDomainComposer())}
      >
        {showComposer && !editingDomain ? 'Close Form' : '+ Add Domain'}
      </button>
    </div>
  </header>

  <!-- Compact Summary Strip -->
  <div class="grid grid-cols-1 sm:grid-cols-3 gap-3.5">
    <div class="panel-card p-4 flex items-center justify-between gap-3">
      <div class="space-y-0.5">
        <div class="text-xs font-medium" style="color: var(--muted);">Managed Sites</div>
        <div class="text-xl font-semibold tabular-nums">{domains.length}</div>
        <div class="text-[11px] tabular-nums" style="color: var(--muted);">
          {tlsCount} HTTPS · {Math.max(0, domains.length - tlsCount)} HTTP
        </div>
      </div>
      <span
        class="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border"
        style="background-color: var(--surface-elevated); color: var(--muted);"
        aria-hidden="true"
      >
        <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
          <circle cx="12" cy="12" r="9" />
          <path d="M3 12h18M12 3a14 14 0 010 18M12 3a14 14 0 000 18" />
        </svg>
      </span>
    </div>

    <div class="panel-card p-4 flex items-center justify-between gap-3">
      <div class="min-w-0 space-y-0.5">
        <div class="text-xs font-medium" style="color: var(--muted);">Auto-Subdomain</div>
        {#if settings?.auto_subdomain_enabled && settings.base_domain}
          <div class="text-sm font-semibold mono-tabular truncate" style="color: var(--ok);">
            *.{settings.base_domain}
          </div>
          <div class="text-[11px] truncate" style="color: var(--muted);">
            {sslBadgeLabel(settings.default_ssl_mode)}
          </div>
        {:else}
          <div class="text-sm font-semibold">Disabled</div>
          <div class="text-[11px]" style="color: var(--muted);">Manual domain setup</div>
        {/if}
      </div>
      <button
        type="button"
        class="btn-secondary rounded-md px-2.5 py-1 text-[11px] font-medium shrink-0"
        onclick={() => (activeTab = 'defaults')}
      >
        Configure
      </button>
    </div>

    <div class="panel-card p-4 flex items-center justify-between gap-3">
      <div class="min-w-0 space-y-0.5">
        <div class="text-xs font-medium" style="color: var(--muted);">SSL &amp; Legacy Configs</div>
        {#if legacyCandidates.length > 0}
          <div class="text-sm font-semibold" style="color: var(--warn);">
            {legacyCandidates.length} legacy file{legacyCandidates.length === 1 ? '' : 's'}
          </div>
        {:else}
          <div class="text-sm font-semibold" style={sslStatus?.certbot_available ? 'color: var(--ok);' : ''}>
            {sslStatus?.certbot_available ? 'Certbot Ready' : 'Nginx Clean'}
          </div>
        {/if}
        <div class="text-[11px] truncate" title={sslStatus?.detail ?? ''} style="color: var(--muted);">
          {sslStatus?.detail ?? 'Ready to scan /etc/nginx'}
        </div>
      </div>
      {#if legacyCandidates.length > 0}
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1 text-[11px] font-medium shrink-0"
          onclick={() => (activeTab = 'migrate')}
        >
          Migrate →
        </button>
      {/if}
    </div>
  </div>

  <!-- Segmented Pill Tabs -->
  <div
    class="inline-flex flex-wrap items-center gap-1 rounded-xl border p-1 w-full sm:w-auto"
    style="background-color: var(--surface);"
    role="tablist"
    aria-label="Nginx sections"
  >
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'sites'}
      class="flex-1 sm:flex-none rounded-lg px-3.5 py-1.5 text-xs font-medium transition-colors"
      style={activeTab === 'sites'
        ? 'background-color: var(--accent); color: var(--accent-text);'
        : 'color: var(--muted);'}
      onclick={() => (activeTab = 'sites')}
    >
      Managed Sites ({domains.length})
    </button>
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'defaults'}
      class="flex-1 sm:flex-none rounded-lg px-3.5 py-1.5 text-xs font-medium transition-colors"
      style={activeTab === 'defaults'
        ? 'background-color: var(--accent); color: var(--accent-text);'
        : 'color: var(--muted);'}
      onclick={() => (activeTab = 'defaults')}
    >
      Auto-Subdomain Defaults
    </button>
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'migrate'}
      class="flex-1 sm:flex-none rounded-lg px-3.5 py-1.5 text-xs font-medium transition-colors inline-flex items-center justify-center gap-1.5"
      style={activeTab === 'migrate'
        ? 'background-color: var(--accent); color: var(--accent-text);'
        : 'color: var(--muted);'}
      onclick={() => (activeTab = 'migrate')}
    >
      <span>Migrate Legacy Nginx</span>
      {#if legacyCandidates.length > 0}
        <span
          class="rounded-full px-1.5 py-0.5 text-[10px] font-semibold leading-none mono-tabular"
          style={activeTab === 'migrate'
            ? 'background-color: rgba(255,255,255,0.22);'
            : 'background-color: var(--warn-bg); color: var(--warn);'}
        >
          {legacyCandidates.length}
        </span>
      {/if}
    </button>
  </div>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-lg border px-4 py-3 text-sm flex items-start justify-between gap-3 wrap-anywhere"
      style={feedback.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
        : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
    >
      <span>{feedback.text}</span>
      <button
        type="button"
        class="text-xs opacity-75 hover:opacity-100 shrink-0 px-1"
        aria-label="Dismiss notification"
        onclick={() => (feedback = null)}
      >
        ✕
      </button>
    </div>
  {/if}

  {#if activeTab === 'sites'}
    <!-- Collapsible Add / Edit Composer -->
    {#if showComposer}
      <form class="panel-card p-5 space-y-5" onsubmit={handleSubmitSite}>
        <div class="flex flex-wrap items-center justify-between gap-2 border-b pb-3">
          <div>
            <h2 class="text-sm font-semibold">
              {editingDomain ? `Edit Nginx Site: ${editingDomain}` : 'Add Nginx Site'}
            </h2>
            <p class="text-xs mt-0.5" style="color: var(--muted);">
              Writes an isolated <code class="mono-tabular">rustops-*.conf</code> file, validates with <code class="mono-tabular">nginx -t</code>, and reloads cleanly.
            </p>
          </div>
          <button
            type="button"
            class="btn-secondary rounded-lg px-2.5 py-1 text-xs font-medium"
            onclick={closeComposer}
          >
            Cancel
          </button>
        </div>

        <div class="grid grid-cols-1 md:grid-cols-3 gap-4">
          <div>
            <label for="project-picker" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
              Project (optional autofill)
            </label>
            <select
              id="project-picker"
              value={newProjectId}
              onchange={(e) => handleProjectPickerChange(e.currentTarget.value)}
              class="field-input"
            >
              <option value="">Standalone / External service</option>
              {#each projects as p (p.id)}
                <option value={p.id}>{p.name} ({p.slug}{p.port ? ` :${p.port}` : ''})</option>
              {/each}
            </select>
          </div>

          <div>
            <label for="domain-input" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
              Domain Name
            </label>
            <input
              id="domain-input"
              type="text"
              required
              autocapitalize="none"
              autocorrect="off"
              placeholder={settings?.base_domain ? `app.${settings.base_domain}` : 'app.example.com'}
              bind:value={newDomain}
              class="field-input mono-tabular"
            />
          </div>

          <div>
            <label for="upstream-input" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
              Loopback Upstream
            </label>
            <input
              id="upstream-input"
              type="text"
              required
              autocapitalize="none"
              autocorrect="off"
              placeholder="http://127.0.0.1:8000"
              bind:value={newUpstream}
              class="field-input mono-tabular"
            />
          </div>
        </div>

        <!-- SSL Mode Selector Cards -->
        <div class="space-y-2.5">
          <label for="ssl-mode-select" class="block text-xs font-medium" style="color: var(--muted);">
            TLS / SSL Certificate Mode
          </label>
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
            {#each [
              { id: 'custom', title: 'Wildcard / Custom Cert', desc: 'Instant HTTPS via shared .crt/.key' },
              { id: 'certbot', title: "Certbot (Let's Encrypt)", desc: 'Automatic HTTP-01 certificate' },
              { id: 'http', title: 'HTTP Only', desc: 'Port 80 without TLS' },
            ] as opt (opt.id)}
              <button
                type="button"
                class="rounded-lg border p-3 text-left transition-colors"
                style={newSslMode === opt.id
                  ? 'background-color: var(--accent-soft); border-color: var(--accent-border);'
                  : 'background-color: var(--bg);'}
                onclick={() => (newSslMode = opt.id as NginxSslMode)}
              >
                <div class="text-xs font-semibold">{opt.title}</div>
                <div class="text-[11px] mt-0.5" style="color: var(--muted);">{opt.desc}</div>
              </button>
            {/each}
          </div>
          <select id="ssl-mode-select" bind:value={newSslMode} class="sr-only" aria-label="SSL Mode">
            <option value="http">HTTP Only</option>
            <option value="custom">Custom / Wildcard Cert</option>
            <option value="certbot">Certbot (Let's Encrypt)</option>
          </select>
        </div>

        {#if newSslMode === 'custom'}
          <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
            <div>
              <label for="ssl-cert-path" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
                SSL Certificate Path
              </label>
              <input
                id="ssl-cert-path"
                type="text"
                required
                placeholder="/etc/ssl/certs/l8py.crt"
                bind:value={newSslCertPath}
                class="field-input mono-tabular"
              />
            </div>
            <div>
              <label for="ssl-key-path" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
                SSL Private Key Path
              </label>
              <input
                id="ssl-key-path"
                type="text"
                required
                placeholder="/etc/ssl/private/l8py.key"
                bind:value={newSslKeyPath}
                class="field-input mono-tabular"
              />
            </div>
          </div>
        {:else if newSslMode === 'certbot'}
          <label class="inline-flex items-center gap-2 text-xs cursor-pointer">
            <input type="checkbox" bind:checked={newIssueCert} />
            <span>Run Certbot to issue a fresh Let's Encrypt certificate before activating HTTPS</span>
          </label>
        {/if}

        <details class="rounded-lg border px-4 py-3" style="background-color: var(--bg);">
          <summary class="text-xs font-medium" style="color: var(--muted);">
            Advanced Proxy Options ({newWebsocket ? 'WebSocket ON' : 'WebSocket OFF'} · {newMaxBodySize || 'default'} · {newReadTimeout}s)
          </summary>
          <div class="mt-4 space-y-4">
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
              <div>
                <label for="max-body-size" class="block text-xs font-medium mb-1" style="color: var(--muted);">
                  Max Upload Size
                </label>
                <input
                  id="max-body-size"
                  type="text"
                  placeholder="20m"
                  bind:value={newMaxBodySize}
                  class="field-input mono-tabular"
                />
              </div>
              <div>
                <label for="read-timeout" class="block text-xs font-medium mb-1" style="color: var(--muted);">
                  Proxy Read Timeout (seconds)
                </label>
                <input
                  id="read-timeout"
                  type="number"
                  min="5"
                  max="3600"
                  bind:value={newReadTimeout}
                  class="field-input mono-tabular"
                />
              </div>
            </div>
            <div class="flex flex-wrap items-center gap-5 text-xs">
              <label class="inline-flex items-center gap-2 cursor-pointer">
                <input type="checkbox" bind:checked={newWebsocket} />
                <span>WebSocket Upgrade</span>
              </label>
              <label class="inline-flex items-center gap-2 cursor-pointer">
                <input type="checkbox" bind:checked={newDisableBuffering} />
                <span>Disable Buffering (SSE / bots)</span>
              </label>
              {#if newSslMode !== 'http'}
                <label class="inline-flex items-center gap-2 cursor-pointer">
                  <input type="checkbox" bind:checked={newForceHttps} />
                  <span>Force HTTP → HTTPS redirect</span>
                </label>
              {/if}
            </div>
          </div>
        </details>

        <div class="flex flex-wrap items-center justify-end gap-2 pt-1">
          <button
            type="button"
            class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
            onclick={closeComposer}
          >
            Cancel
          </button>
          <button
            type="submit"
            class="btn-primary rounded-lg px-4 py-2 text-xs font-medium disabled:opacity-60"
            disabled={submitting}
          >
            {submitting ? 'Validating with nginx -t…' : editingDomain ? 'Update Site' : 'Apply Domain'}
          </button>
        </div>
      </form>
    {/if}

    {#if viewState === 'loading'}
      <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
        {#each [1, 2, 3] as row (row)}
          <div class="h-10 rounded-lg" style="background-color: var(--surface-elevated);"></div>
        {/each}
      </div>
    {:else if viewState === 'error'}
      <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
        <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load domains</h2>
        <p class="mt-1 text-sm">{errorMessage}</p>
      </div>
    {:else if viewState === 'empty'}
      <div class="panel-card p-8 text-center space-y-4">
        <div class="space-y-1.5">
          <h2 class="text-base font-semibold">No RustOps-managed domains yet</h2>
          <p class="text-sm max-w-md mx-auto" style="color: var(--muted);">
            Add a domain manually, configure Auto-Subdomain Defaults, or import your existing Nginx server blocks with zero downtime.
          </p>
        </div>
        <div class="flex flex-wrap items-center justify-center gap-2.5">
          <button
            type="button"
            class="btn-primary rounded-lg px-4 py-2 text-xs font-medium"
            onclick={openNewDomainComposer}
          >
            + Add First Domain
          </button>
          {#if legacyCandidates.length > 0}
            <button
              type="button"
              class="btn-secondary rounded-lg px-4 py-2 text-xs font-medium"
              onclick={() => (activeTab = 'migrate')}
            >
              Migrate {legacyCandidates.length} Legacy Config{legacyCandidates.length === 1 ? '' : 's'}
            </button>
          {/if}
        </div>
      </div>
    {:else}
      <!-- Search Toolbar -->
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="relative flex-1 min-w-[220px] max-w-sm">
          <input
            type="search"
            placeholder="Filter by domain, port, SSL mode, or project…"
            bind:value={searchQuery}
            aria-label="Filter domains"
            class="field-input"
          />
        </div>
        <span class="text-xs tabular-nums" style="color: var(--muted);">
          Showing {filteredDomains.length} of {domains.length}
        </span>
      </div>

      {#if filteredDomains.length === 0}
        <div class="panel-card p-6 text-center text-sm" style="color: var(--muted);">
          No managed domains match "{searchQuery}".
        </div>
      {:else}
        <!-- Mobile & Tablet Card Stack (< lg) -->
        <div class="space-y-3 lg:hidden">
          {#each filteredDomains as d (d.id)}
            {@const linked = d.project_id ? projectById.get(d.project_id) : null}
            <article class="panel-card p-4 space-y-3">
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0 space-y-1">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span
                      class="h-2 w-2 rounded-full shrink-0"
                      style={`background-color: ${d.ssl_enabled ? 'var(--ok)' : 'var(--muted)'};`}
                    ></span>
                    <a
                      href={`${d.ssl_enabled ? 'https' : 'http'}://${d.domain}`}
                      target="_blank"
                      rel="noopener noreferrer"
                      class="font-semibold text-sm hover:underline wrap-anywhere"
                    >
                      {d.domain} ↗
                    </a>
                  </div>
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span
                      class="inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium"
                      style={sslBadgeStyle(d.ssl_mode)}
                    >
                      {sslBadgeLabel(d.ssl_mode)}
                    </span>
                    {#if d.auto_managed}
                      <span
                        class="rounded-full border px-2 py-0.5 text-[10px] font-medium"
                        style="background-color: var(--surface-elevated); color: var(--muted);"
                      >
                        Auto
                      </span>
                    {/if}
                    {#if linked}
                      <span
                        class="rounded-full border px-2 py-0.5 text-[10px] font-medium"
                        style="background-color: var(--surface-elevated); color: var(--text);"
                      >
                        {linked.slug}
                      </span>
                    {/if}
                  </div>
                </div>
              </div>

              <div
                class="rounded-lg border px-3 py-2 text-xs mono-tabular space-y-1"
                style="background-color: var(--bg);"
              >
                <div class="flex items-center justify-between gap-2">
                  <span style="color: var(--muted);">Upstream</span>
                  <span class="font-medium">{d.upstream}</span>
                </div>
                <div class="flex items-center justify-between gap-2">
                  <span style="color: var(--muted);">Proxy</span>
                  <span>{d.websocket ? 'WS' : 'HTTP'} · {d.client_max_body_size ?? 'default'} · {d.proxy_read_timeout_secs}s</span>
                </div>
              </div>

              <div class="flex flex-wrap items-center gap-2 pt-1">
                <button
                  type="button"
                  class="btn-secondary flex-1 rounded-lg px-3 py-1.5 text-xs font-medium"
                  onclick={() => startEditDomain(d)}
                >
                  Edit
                </button>
                {#if d.ssl_mode !== 'custom'}
                  <button
                    type="button"
                    class="btn-secondary flex-1 rounded-lg px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                    disabled={issuingDomainId === d.id}
                    onclick={() => handleIssueSsl(d)}
                  >
                    {issuingDomainId === d.id ? 'Issuing…' : d.ssl_mode === 'certbot' ? 'Renew SSL' : 'Certbot SSL'}
                  </button>
                {/if}
                {#if confirmDeleteId === d.id}
                  <button
                    type="button"
                    class="flex-1 rounded-lg border px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                    style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                    disabled={deletingDomainId === d.id}
                    onclick={() => handleDeleteDomain(d)}
                  >
                    {deletingDomainId === d.id ? 'Removing…' : 'Confirm'}
                  </button>
                  <button
                    type="button"
                    class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs"
                    onclick={() => (confirmDeleteId = null)}
                  >
                    Cancel
                  </button>
                {:else}
                  <button
                    type="button"
                    class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium"
                    style="color: var(--err);"
                    onclick={() => (confirmDeleteId = d.id)}
                  >
                    Delete
                  </button>
                {/if}
              </div>
            </article>
          {/each}
        </div>

        <!-- Desktop Table (lg+) -->
        <div class="panel-card overflow-hidden hidden lg:block">
          <div class="table-scroll-region" role="region" aria-label="Managed Nginx sites table">
            <table class="w-full text-left border-collapse text-sm">
              <thead>
                <tr class="border-b text-[11px] uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
                  <th class="py-3 px-4 font-medium">Domain</th>
                  <th class="py-3 px-4 font-medium">Upstream</th>
                  <th class="py-3 px-4 font-medium">TLS / SSL</th>
                  <th class="py-3 px-4 font-medium">Proxy</th>
                  <th class="py-3 px-4 font-medium text-right">Actions</th>
                </tr>
              </thead>
              <tbody class="divide-y">
                {#each filteredDomains as d (d.id)}
                  {@const linked = d.project_id ? projectById.get(d.project_id) : null}
                  <tr class="table-row">
                    <td class="py-3.5 px-4">
                      <div class="flex flex-wrap items-center gap-2">
                        <span
                          class="h-2 w-2 rounded-full shrink-0"
                          style={`background-color: ${d.ssl_enabled ? 'var(--ok)' : 'var(--muted)'};`}
                        ></span>
                        <a
                          href={`${d.ssl_enabled ? 'https' : 'http'}://${d.domain}`}
                          target="_blank"
                          rel="noopener noreferrer"
                          class="font-medium text-xs hover:underline"
                        >
                          {d.domain} ↗
                        </a>
                        {#if d.auto_managed}
                          <span
                            class="rounded-full border px-1.5 py-0.5 text-[10px] font-medium"
                            style="background-color: var(--surface-elevated); color: var(--muted);"
                          >
                            Auto
                          </span>
                        {/if}
                        {#if linked}
                          <span
                            class="rounded-full border px-1.5 py-0.5 text-[10px] font-medium"
                            style="background-color: var(--surface-elevated); color: var(--text);"
                          >
                            {linked.slug}
                          </span>
                        {/if}
                      </div>
                      <div class="text-[11px] mono-tabular mt-0.5 pl-4 truncate max-w-xs" title={d.config_path} style="color: var(--muted);">
                        {d.config_path}
                      </div>
                    </td>
                    <td class="py-3.5 px-4 whitespace-nowrap">
                      <code
                        class="rounded border px-2 py-0.5 mono-tabular text-xs"
                        style="background-color: var(--bg);"
                      >
                        {d.upstream}
                      </code>
                    </td>
                    <td class="py-3.5 px-4 whitespace-nowrap">
                      <span
                        class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-[11px] font-medium"
                        style={sslBadgeStyle(d.ssl_mode)}
                      >
                        {sslBadgeLabel(d.ssl_mode)}
                      </span>
                      {#if d.ssl_cert_path && d.ssl_mode === 'custom'}
                        <div class="text-[10px] mono-tabular mt-0.5 max-w-48 truncate" title={d.ssl_cert_path} style="color: var(--muted);">
                          {d.ssl_cert_path}
                        </div>
                      {/if}
                    </td>
                    <td class="py-3.5 px-4 whitespace-nowrap text-xs mono-tabular" style="color: var(--muted);">
                      {d.websocket ? 'WS' : 'HTTP'} · {d.client_max_body_size ?? 'default'} · {d.proxy_read_timeout_secs}s
                    </td>
                    <td class="py-3.5 px-4 whitespace-nowrap text-right">
                      <div class="inline-flex items-center gap-1.5">
                        <button
                          type="button"
                          class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium"
                          onclick={() => startEditDomain(d)}
                        >
                          Edit
                        </button>
                        {#if d.ssl_mode !== 'custom'}
                          <button
                            type="button"
                            class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                            disabled={issuingDomainId === d.id}
                            onclick={() => handleIssueSsl(d)}
                          >
                            {issuingDomainId === d.id ? 'Issuing…' : d.ssl_mode === 'certbot' ? 'Renew SSL' : 'Certbot SSL'}
                          </button>
                        {/if}
                        {#if confirmDeleteId === d.id}
                          <button
                            type="button"
                            class="rounded-md border px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                            style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                            disabled={deletingDomainId === d.id}
                            onclick={() => handleDeleteDomain(d)}
                          >
                            {deletingDomainId === d.id ? 'Removing…' : 'Confirm'}
                          </button>
                          <button
                            type="button"
                            class="btn-secondary rounded-md px-2 py-1 text-xs"
                            onclick={() => (confirmDeleteId = null)}
                          >
                            Cancel
                          </button>
                        {:else}
                          <button
                            type="button"
                            class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium"
                            style="color: var(--err);"
                            onclick={() => (confirmDeleteId = d.id)}
                          >
                            Delete
                          </button>
                        {/if}
                      </div>
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        </div>
      {/if}
    {/if}
  {:else if activeTab === 'defaults'}
    <form class="panel-card p-5 sm:p-6 space-y-6" onsubmit={handleSaveSettings}>
      <div class="space-y-1">
        <h2 class="text-base font-semibold">Auto-Subdomain &amp; Wildcard SSL Defaults</h2>
        <p class="text-xs leading-relaxed" style="color: var(--muted);">
          Automatically assign <code class="mono-tabular">&lt;subdomain-or-slug&gt;.&lt;base-domain&gt;</code> in Nginx whenever a project with a port deploys. Projects can also set a custom label via <code class="mono-tabular">[network].subdomain</code> in <code class="mono-tabular">rustops.toml</code>.
        </p>
      </div>

      <label
        class="flex items-start gap-3 rounded-xl border p-4 cursor-pointer"
        style={cfgAutoEnabled
          ? 'background-color: var(--accent-soft); border-color: var(--accent-border);'
          : 'background-color: var(--bg);'}
      >
        <input type="checkbox" class="mt-0.5" bind:checked={cfgAutoEnabled} />
        <div class="space-y-0.5">
          <div class="text-sm font-medium">Automatically assign a subdomain on every project deployment</div>
          <div class="text-xs" style="color: var(--muted);">
            Requires a wildcard DNS record (<code class="mono-tabular">*.yourdomain.com → VPS IP</code>) pointed to this server.
          </div>
        </div>
      </label>

      <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
        <div>
          <label for="cfg-base-domain" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
            Base Domain
          </label>
          <input
            id="cfg-base-domain"
            type="text"
            autocapitalize="none"
            autocorrect="off"
            placeholder="l8py.com"
            bind:value={cfgBaseDomain}
            class="field-input mono-tabular"
          />
          {#if cfgBaseDomain.trim()}
            <div
              class="mt-2 inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-[11px] mono-tabular"
              style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
            >
              <span>my-app → {cfgSslMode === 'http' ? 'http' : 'https'}://my-app.{cfgBaseDomain.trim().replace(/^\*\./, '')}</span>
            </div>
          {/if}
        </div>

        <div>
          <label for="cfg-ssl-mode" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
            Default SSL Mode
          </label>
          <select id="cfg-ssl-mode" bind:value={cfgSslMode} class="field-input">
            <option value="custom">Wildcard / Cloudflare Origin Certificate (Instant HTTPS)</option>
            <option value="certbot">Certbot HTTP-01 (Auto Let's Encrypt per subdomain)</option>
            <option value="http">HTTP Only</option>
          </select>
        </div>

        <div>
          <label for="cfg-cert-path" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
            Wildcard / Custom Certificate Path
          </label>
          <input
            id="cfg-cert-path"
            type="text"
            placeholder="/etc/ssl/certs/l8py.crt"
            bind:value={cfgCertPath}
            class="field-input mono-tabular"
          />
        </div>

        <div>
          <label for="cfg-key-path" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
            Wildcard / Custom Private Key Path
          </label>
          <input
            id="cfg-key-path"
            type="text"
            placeholder="/etc/ssl/private/l8py.key"
            bind:value={cfgKeyPath}
            class="field-input mono-tabular"
          />
        </div>

        <div>
          <label for="cfg-email" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
            Certbot Email (optional)
          </label>
          <input
            id="cfg-email"
            type="email"
            placeholder="admin@l8py.com"
            bind:value={cfgCertbotEmail}
            class="field-input"
          />
        </div>

        <div class="grid grid-cols-2 gap-3">
          <div>
            <label for="cfg-body-size" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
              Default Max Body
            </label>
            <input
              id="cfg-body-size"
              type="text"
              placeholder="20m"
              bind:value={cfgMaxBodySize}
              class="field-input mono-tabular"
            />
          </div>
          <div>
            <label for="cfg-timeout" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
              Proxy Timeout (s)
            </label>
            <input
              id="cfg-timeout"
              type="number"
              min="5"
              max="3600"
              bind:value={cfgReadTimeout}
              class="field-input mono-tabular"
            />
          </div>
        </div>
      </div>

      <div class="border-t pt-4 flex flex-wrap items-center gap-5 text-xs">
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={cfgForceHttps} />
          <span>Force HTTP → HTTPS (preserves ACME challenge)</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={cfgWebsocket} />
          <span>WebSocket Upgrade headers</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={cfgDisableBuffering} />
          <span>Disable buffering (SSE / bots)</span>
        </label>
      </div>

      <div class="flex justify-end">
        <button
          type="submit"
          class="btn-primary rounded-lg px-4 py-2 text-xs font-medium disabled:opacity-60"
          disabled={savingSettings}
        >
          {savingSettings ? 'Saving…' : 'Save Auto-Subdomain Settings'}
        </button>
      </div>
    </form>
  {:else}
    <div class="space-y-5">
      <div class="panel-card p-5 flex flex-wrap items-center justify-between gap-3">
        <div class="space-y-1 max-w-2xl">
          <h2 class="text-sm font-semibold">Legacy Nginx Config Migration</h2>
          <p class="text-xs leading-relaxed" style="color: var(--muted);">
            Scans <code class="mono-tabular">/etc/nginx/sites-enabled</code> and <code class="mono-tabular">/etc/nginx/conf.d</code> (resolving <code class="mono-tabular">map $host</code> ports). Every migration creates a backup, runs <code class="mono-tabular">nginx -t</code>, and rolls back atomically on any error.
          </p>
        </div>
        <button
          type="button"
          class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium disabled:opacity-60 shrink-0"
          disabled={scanningLegacy}
          onclick={handleRescanLegacy}
        >
          {scanningLegacy ? 'Scanning…' : 'Rescan /etc/nginx'}
        </button>
      </div>

      {#if legacyCandidates.length === 0}
        <div class="panel-card p-8 text-center space-y-2">
          <h3 class="text-base font-semibold">No unmigrated legacy Nginx configs found</h3>
          <p class="text-sm" style="color: var(--muted);">
            All active proxy configs in <code class="mono-tabular">/etc/nginx</code> are already managed by RustOps or system defaults.
          </p>
        </div>
      {:else}
        {#each legacyCandidates as file (file.path)}
          {@const drafts = migrationDrafts[file.path] ?? []}
          {@const selectedCount = drafts.filter((d) => d.selected).length}
          <article class="panel-card p-5 space-y-4">
            <div class="flex flex-wrap items-start justify-between gap-3 border-b pb-4">
              <div class="space-y-1.5 min-w-0">
                <div class="flex flex-wrap items-center gap-2">
                  <h3 class="text-sm font-semibold mono-tabular wrap-anywhere">{file.path}</h3>
                  {#if file.is_symlink}
                    <span class="rounded-full border px-2 py-0.5 text-[10px] mono-tabular" style="color: var(--muted);">
                      → {file.canonical_path}
                    </span>
                  {/if}
                  {#if file.has_stream_or_unsupported}
                    <span
                      class="rounded-full border px-2 py-0.5 text-[10px] font-medium"
                      style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                    >
                      Contains stream/custom directives
                    </span>
                  {/if}
                </div>
                {#if file.warnings.length > 0}
                  <p class="text-xs" style="color: var(--muted);">
                    {file.warnings.join(' · ')}
                  </p>
                {/if}
              </div>

              <div class="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  class="btn-secondary rounded-md px-2.5 py-1.5 text-xs"
                  onclick={() => setAllDraftsSelected(file.path, selectedCount < drafts.length)}
                >
                  {selectedCount < drafts.length ? 'Select All' : 'Deselect All'}
                </button>
                <button
                  type="button"
                  class="btn-primary rounded-lg px-4 py-1.5 text-xs font-medium disabled:opacity-60"
                  disabled={migratingFile === file.path || selectedCount === 0}
                  onclick={() => handleMigrateFile(file)}
                >
                  {migratingFile === file.path
                    ? 'Migrating & Testing…'
                    : `Migrate Selected (${selectedCount})`}
                </button>
              </div>
            </div>

            <!-- Responsive Per-Site Migration Cards (Zero horizontal table squish) -->
            <div class="space-y-3">
              {#each drafts as item, idx (item.domain)}
                <div
                  class="rounded-xl border p-4 space-y-3 transition-colors"
                  style={item.selected
                    ? 'background-color: var(--bg); border-color: var(--border);'
                    : 'background-color: var(--bg); opacity: 0.6;'}
                >
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <label class="inline-flex items-center gap-2.5 cursor-pointer min-w-0">
                      <input type="checkbox" bind:checked={item.selected} aria-label={`Select ${item.domain}`} />
                      <span class="font-semibold text-sm mono-tabular wrap-anywhere">{item.domain}</span>
                    </label>

                    <div class="flex flex-wrap items-center gap-2">
                      {#if item.cert_expired}
                        <span
                          class="inline-flex rounded-full border px-2 py-0.5 text-[10px] font-medium"
                          style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                        >
                          Cert EXPIRED
                        </span>
                      {/if}
                      {#if hasWildcardDefaults}
                        <button
                          type="button"
                          class="btn-secondary rounded-md px-2.5 py-1 text-[11px] font-medium"
                          onclick={() => applyWildcardToDraft(file.path, idx)}
                        >
                          Use Default Wildcard Cert
                        </button>
                      {/if}
                    </div>
                  </div>

                  <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
                    <div>
                      <span class="block text-[11px] font-medium mb-1" style="color: var(--muted);">Loopback Upstream</span>
                      <input
                        type="text"
                        bind:value={item.upstream}
                        aria-label={`Upstream for ${item.domain}`}
                        class="field-input mono-tabular"
                      />
                    </div>
                    <div>
                      <span class="block text-[11px] font-medium mb-1" style="color: var(--muted);">SSL Mode</span>
                      <select
                        bind:value={item.ssl_mode}
                        aria-label={`SSL mode for ${item.domain}`}
                        class="field-input"
                      >
                        <option value="custom">Custom / Wildcard Cert</option>
                        <option value="certbot">Certbot (Let's Encrypt)</option>
                        <option value="http">HTTP Only</option>
                      </select>
                    </div>
                  </div>

                  {#if item.ssl_mode === 'custom'}
                    <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
                      <div>
                        <span class="block text-[11px] font-medium mb-1" style="color: var(--muted);">Certificate Path</span>
                        <input
                          type="text"
                          placeholder="/etc/ssl/certs/..."
                          bind:value={item.ssl_cert_path}
                          class="field-input mono-tabular"
                        />
                      </div>
                      <div>
                        <span class="block text-[11px] font-medium mb-1" style="color: var(--muted);">Private Key Path</span>
                        <input
                          type="text"
                          placeholder="/etc/ssl/private/..."
                          bind:value={item.ssl_key_path}
                          class="field-input mono-tabular"
                        />
                      </div>
                    </div>
                  {/if}

                  {#if item.notes.length > 0}
                    <div class="text-[11px] space-y-0.5" style="color: var(--muted);">
                      {#each item.notes as note (note)}
                        <div>• {note}</div>
                      {/each}
                    </div>
                  {/if}
                </div>
              {/each}
            </div>

            <div class="border-t pt-4 flex flex-wrap items-center justify-between gap-3">
              <label class="inline-flex items-start gap-2.5 text-xs cursor-pointer">
                <input type="checkbox" class="mt-0.5" bind:checked={disableSourceByFile[file.path]} />
                <span>
                  Back up and disable <code class="mono-tabular">{file.path}</code> once <code class="mono-tabular">nginx -t</code> passes (prevents duplicate <code class="mono-tabular">server_name</code> conflicts)
                </span>
              </label>
            </div>
          </article>
        {/each}
      {/if}

      {#if legacyScan && legacyScan.certbot_certs.length > 0}
        <div class="panel-card overflow-hidden">
          <div class="px-5 py-3 border-b" style="background-color: var(--surface-elevated);">
            <h3 class="text-xs font-semibold uppercase tracking-wider" style="color: var(--muted);">
              Host Certbot Certificates ({legacyScan.certbot_certs.length})
            </h3>
          </div>
          <div class="divide-y">
            {#each legacyScan.certbot_certs as cert (cert.name)}
              <div class="px-5 py-3 flex flex-wrap items-center justify-between gap-2 text-xs">
                <div class="min-w-0 space-y-0.5">
                  <div class="flex items-center gap-2">
                    <span class="font-semibold mono-tabular">{cert.name}</span>
                    <span
                      class="inline-flex rounded-full border px-2 py-0.5 text-[10px] font-medium"
                      style={cert.expired
                        ? 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'
                        : 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'}
                    >
                      {cert.expired ? 'EXPIRED' : 'VALID'}
                    </span>
                  </div>
                  <div class="text-[11px] mono-tabular wrap-anywhere" style="color: var(--muted);">
                    {cert.cert_path ?? '—'}
                  </div>
                </div>
                <div class="text-[11px] mono-tabular" style="color: var(--muted);">
                  {cert.expiry ?? '—'}
                </div>
              </div>
            {/each}
          </div>
        </div>
      {/if}
    </div>
  {/if}
</section>
