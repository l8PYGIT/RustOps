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

  // Add / Edit Site form state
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

  let legacyCandidates = $derived(
    (legacyScan?.files ?? []).filter((f) => !f.is_rustops_managed && f.sites.length > 0),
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
    activeTab = 'sites';
    feedback = null;
  }

  function cancelEdit() {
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
        text: `Applied ${res.domain.domain} -> ${res.domain.upstream} (${res.domain.ssl_mode.toUpperCase()}, ${res.reloaded ? 'Nginx reloaded' : 'saved'}).`,
      };
      editingDomain = null;
      newDomain = '';
      newIssueCert = false;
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
        default_ssl_cert_path: cfgSslMode === 'custom' ? cfgCertPath.trim() || null : cfgCertPath.trim() || null,
        default_ssl_key_path: cfgSslMode === 'custom' ? cfgKeyPath.trim() || null : cfgKeyPath.trim() || null,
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
    if (mode === 'custom') return 'Custom / Wildcard TLS';
    if (mode === 'certbot') return 'Certbot TLS';
    return 'HTTP';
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
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="domains-heading" class="text-xl font-semibold tracking-tight">Nginx Manager & Domains</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Managed <code class="mono-tabular text-xs">/etc/nginx/conf.d/rustops-*.conf</code> sites, auto-subdomains, Certbot SSL, and atomic legacy migration.
      </p>
    </div>

    <div class="flex items-center gap-2">
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
        onclick={() => loadAll()}
      >
        Refresh
      </button>
    </div>
  </header>

  <div class="panel-card px-5 py-3.5 text-xs flex flex-wrap items-center justify-between gap-3">
    <div class="flex flex-wrap items-center gap-3">
      <div>
        <span class="font-medium">Auto-Subdomain:</span>
        {#if settings?.auto_subdomain_enabled && settings.base_domain}
          <span class="ml-1.5 mono-tabular font-medium" style="color: var(--ok);">
            *.{settings.base_domain}
          </span>
          <span class="ml-1" style="color: var(--muted);">({sslBadgeLabel(settings.default_ssl_mode)})</span>
        {:else}
          <span class="ml-1.5" style="color: var(--muted);">Disabled</span>
        {/if}
      </div>
      {#if sslStatus}
        <span style="color: var(--border);">|</span>
        <div>
          <span class="font-medium">Certbot:</span>
          <span class="ml-1.5 wrap-anywhere" style="color: var(--muted);">{sslStatus.detail}</span>
        </div>
      {/if}
    </div>
    <div class="flex items-center gap-2">
      {#if sslStatus}
        <span
          class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap"
          style={sslStatus.certbot_available
            ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
            : 'background-color: var(--surface-elevated); color: var(--muted);'}
        >
          {sslStatus.certbot_available ? 'Certbot Ready' : 'No Certbot'}
        </span>
      {/if}
    </div>
  </div>

  <div class="flex flex-wrap items-center gap-1 border-b pb-2" role="tablist" aria-label="Nginx sections">
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'sites'}
      class="rounded-md px-3.5 py-1.5 text-xs font-medium transition-colors"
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
      class="rounded-md px-3.5 py-1.5 text-xs font-medium transition-colors"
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
      class="rounded-md px-3.5 py-1.5 text-xs font-medium transition-colors inline-flex items-center gap-1.5"
      style={activeTab === 'migrate'
        ? 'background-color: var(--accent); color: var(--accent-text);'
        : 'color: var(--muted);'}
      onclick={() => (activeTab = 'migrate')}
    >
      <span>Migrate Legacy Nginx</span>
      {#if legacyCandidates.length > 0}
        <span
          class="rounded-full px-1.5 py-0.2 text-[10px] font-semibold mono-tabular"
          style={activeTab === 'migrate'
            ? 'background-color: rgba(255,255,255,0.2);'
            : 'background-color: var(--warn-bg, var(--surface-elevated)); color: var(--warn, var(--text));'}
        >
          {legacyCandidates.length}
        </span>
      {/if}
    </button>
  </div>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-md border px-4 py-3 text-sm wrap-anywhere"
      style={feedback.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
        : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
    >
      {feedback.text}
    </div>
  {/if}

  {#if activeTab === 'sites'}
    <form class="panel-card p-5 space-y-4" onsubmit={handleSubmitSite}>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <h2 class="text-sm font-semibold">
          {editingDomain ? `Edit Site: ${editingDomain}` : 'Add Nginx Site'}
        </h2>
        {#if editingDomain}
          <button
            type="button"
            class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
            onclick={cancelEdit}
          >
            Cancel Edit
          </button>
        {/if}
      </div>

      <div class="grid grid-cols-1 md:grid-cols-4 gap-3">
        <div>
          <label for="project-picker" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Link Project (optional)
          </label>
          <select
            id="project-picker"
            value={newProjectId}
            onchange={(e) => handleProjectPickerChange(e.currentTarget.value)}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
            style="background-color: var(--bg); color: var(--text);"
          >
            <option value="">Standalone / External service</option>
            {#each projects as p (p.id)}
              <option value={p.id}>{p.name} ({p.slug}{p.port ? ` :${p.port}` : ''})</option>
            {/each}
          </select>
        </div>

        <div>
          <label for="domain-input" class="block text-xs font-medium mb-1" style="color: var(--muted);">Domain</label>
          <input
            id="domain-input"
            type="text"
            required
            placeholder={settings?.base_domain ? `app.${settings.base_domain}` : 'app.example.com'}
            bind:value={newDomain}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>

        <div>
          <label for="upstream-input" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Loopback Upstream
          </label>
          <input
            id="upstream-input"
            type="text"
            required
            placeholder="http://127.0.0.1:8000"
            bind:value={newUpstream}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>

        <div>
          <label for="ssl-mode-select" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            SSL Mode
          </label>
          <select
            id="ssl-mode-select"
            bind:value={newSslMode}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
            style="background-color: var(--bg); color: var(--text);"
          >
            <option value="http">HTTP Only (Port 80)</option>
            <option value="custom">Custom / Wildcard Cert</option>
            <option value="certbot">Certbot (Let's Encrypt)</option>
          </select>
        </div>
      </div>

      {#if newSslMode === 'custom'}
        <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
          <div>
            <label for="ssl-cert-path" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              SSL Certificate Path
            </label>
            <input
              id="ssl-cert-path"
              type="text"
              required
              placeholder="/etc/ssl/certs/l8py.crt"
              bind:value={newSslCertPath}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          <div>
            <label for="ssl-key-path" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              SSL Private Key Path
            </label>
            <input
              id="ssl-key-path"
              type="text"
              required
              placeholder="/etc/ssl/private/l8py.key"
              bind:value={newSslKeyPath}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
        </div>
      {/if}

      <div class="grid grid-cols-1 md:grid-cols-5 gap-3 items-end">
        <div>
          <label for="max-body-size" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Max Upload Size
          </label>
          <input
            id="max-body-size"
            type="text"
            placeholder="20m"
            bind:value={newMaxBodySize}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>
        <div>
          <label for="read-timeout" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Proxy Timeout (s)
          </label>
          <input
            id="read-timeout"
            type="number"
            min="5"
            max="3600"
            bind:value={newReadTimeout}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>
        <div class="md:col-span-2 flex flex-wrap items-center gap-4 text-xs py-2">
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input type="checkbox" bind:checked={newWebsocket} />
            <span>WebSocket</span>
          </label>
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input type="checkbox" bind:checked={newDisableBuffering} />
            <span>No Buffering</span>
          </label>
          {#if newSslMode !== 'http'}
            <label class="inline-flex items-center gap-1.5 cursor-pointer">
              <input type="checkbox" bind:checked={newForceHttps} />
              <span>Force HTTPS</span>
            </label>
          {/if}
          {#if newSslMode === 'certbot'}
            <label class="inline-flex items-center gap-1.5 cursor-pointer">
              <input type="checkbox" bind:checked={newIssueCert} />
              <span>Issue Certbot Now</span>
            </label>
          {/if}
        </div>
        <button
          type="submit"
          class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
          disabled={submitting}
        >
          {submitting ? 'Validating…' : editingDomain ? 'Update Site' : 'Apply Domain'}
        </button>
      </div>
    </form>

    {#if viewState === 'loading'}
      <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
        {#each [1, 2] as row (row)}
          <div class="h-8 rounded" style="background-color: var(--surface-elevated);"></div>
        {/each}
      </div>
    {:else if viewState === 'error'}
      <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
        <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load domains</h2>
        <p class="mt-1 text-sm">{errorMessage}</p>
      </div>
    {:else if viewState === 'empty'}
      <div class="panel-card p-8 text-center space-y-3">
        <h2 class="text-base font-medium">No RustOps-managed Nginx sites yet</h2>
        <p class="text-sm" style="color: var(--muted);">
          Add a domain above, enable Auto-Subdomain Defaults, or import your existing server blocks from <strong>Migrate Legacy Nginx</strong>.
        </p>
        {#if legacyCandidates.length > 0}
          <button
            type="button"
            class="btn-primary rounded-md px-4 py-2 text-xs font-medium"
            onclick={() => (activeTab = 'migrate')}
          >
            Inspect {legacyCandidates.length} Legacy Config{legacyCandidates.length === 1 ? '' : 's'}
          </button>
        {/if}
      </div>
    {:else}
      <div class="panel-card overflow-hidden">
        <div class="table-scroll-region" role="region" aria-label="Managed Nginx sites table">
          <table class="w-full text-left border-collapse text-sm">
            <thead>
              <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
                <th class="py-3 px-4 font-medium">Domain</th>
                <th class="py-3 px-4 font-medium">Upstream</th>
                <th class="py-3 px-4 font-medium">SSL</th>
                <th class="py-3 px-4 font-medium">Options</th>
                <th class="py-3 px-4 font-medium text-right">Actions</th>
              </tr>
            </thead>
            <tbody class="divide-y">
              {#each domains as d (d.id)}
                {@const linked = d.project_id ? projectById.get(d.project_id) : null}
                <tr class="table-row">
                  <td class="py-3 px-4">
                    <div class="flex flex-wrap items-center gap-1.5">
                      <a
                        href={`${d.ssl_enabled ? 'https' : 'http'}://${d.domain}`}
                        target="_blank"
                        rel="noopener noreferrer"
                        class="font-medium text-xs hover:underline"
                      >
                        {d.domain}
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
                    <div class="text-[11px] mono-tabular mt-0.5 wrap-anywhere" style="color: var(--muted);">
                      {d.config_path}
                    </div>
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">{d.upstream}</td>
                  <td class="py-3 px-4 whitespace-nowrap">
                    <span
                      class="inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium"
                      style={sslBadgeStyle(d.ssl_mode)}
                    >
                      {sslBadgeLabel(d.ssl_mode)}
                    </span>
                    {#if d.ssl_cert_path && d.ssl_mode === 'custom'}
                      <div class="text-[10px] mono-tabular mt-0.5 max-w-52 truncate" title={d.ssl_cert_path} style="color: var(--muted);">
                        {d.ssl_cert_path}
                      </div>
                    {/if}
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap text-[11px] mono-tabular" style="color: var(--muted);">
                    {d.websocket ? 'WS' : 'HTTP'} · {d.client_max_body_size ?? 'default'} · {d.proxy_read_timeout_secs}s
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap text-right">
                    <div class="inline-flex items-center gap-1.5">
                      <button
                        type="button"
                        class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                        onclick={() => startEditDomain(d)}
                      >
                        Edit
                      </button>
                      {#if d.ssl_mode !== 'custom'}
                        <button
                          type="button"
                          class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                          disabled={issuingDomainId === d.id}
                          onclick={() => handleIssueSsl(d)}
                        >
                          {issuingDomainId === d.id ? 'Issuing…' : d.ssl_mode === 'certbot' ? 'Renew SSL' : 'Certbot SSL'}
                        </button>
                      {/if}
                      {#if confirmDeleteId === d.id}
                        <button
                          type="button"
                          class="rounded border px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                          style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                          disabled={deletingDomainId === d.id}
                          onclick={() => handleDeleteDomain(d)}
                        >
                          {deletingDomainId === d.id ? 'Removing…' : 'Confirm'}
                        </button>
                        <button
                          type="button"
                          class="btn-secondary rounded px-2 py-1 text-xs"
                          onclick={() => (confirmDeleteId = null)}
                        >
                          Cancel
                        </button>
                      {:else}
                        <button
                          type="button"
                          class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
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
  {:else if activeTab === 'defaults'}
    <form class="panel-card p-6 space-y-5" onsubmit={handleSaveSettings}>
      <div class="space-y-1">
        <h2 class="text-base font-semibold">Auto-Subdomain & Wildcard SSL Defaults</h2>
        <p class="text-xs leading-relaxed" style="color: var(--muted);">
          When enabled, every deployed project with a port automatically gets <code class="mono-tabular">&lt;slug&gt;.&lt;base-domain&gt;</code> provisioned in Nginx.
          Point a wildcard DNS record (<code class="mono-tabular">*.yourdomain.com → VPS IP</code>) and use a Wildcard / Cloudflare Origin certificate for instant HTTPS with zero Certbot wait.
        </p>
      </div>

      <label class="inline-flex items-center gap-2.5 text-sm font-medium cursor-pointer">
        <input type="checkbox" bind:checked={cfgAutoEnabled} />
        <span>Automatically assign a subdomain on every project deployment</span>
      </label>

      <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
        <div>
          <label for="cfg-base-domain" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Base Domain
          </label>
          <input
            id="cfg-base-domain"
            type="text"
            placeholder="l8py.com"
            bind:value={cfgBaseDomain}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
            style="background-color: var(--bg); color: var(--text);"
          />
          {#if cfgBaseDomain.trim()}
            <p class="text-[11px] mono-tabular mt-1" style="color: var(--ok);">
              Preview: my-app → {cfgSslMode === 'http' ? 'http' : 'https'}://my-app.{cfgBaseDomain.trim().replace(/^\*\./, '')}
            </p>
          {/if}
        </div>

        <div>
          <label for="cfg-ssl-mode" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Default SSL Mode
          </label>
          <select
            id="cfg-ssl-mode"
            bind:value={cfgSslMode}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
            style="background-color: var(--bg); color: var(--text);"
          >
            <option value="custom">Wildcard / Cloudflare Origin Certificate (Instant HTTPS)</option>
            <option value="certbot">Certbot HTTP-01 (Auto Let's Encrypt per subdomain)</option>
            <option value="http">HTTP Only</option>
          </select>
        </div>

        <div>
          <label for="cfg-cert-path" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Wildcard / Custom Certificate Path
          </label>
          <input
            id="cfg-cert-path"
            type="text"
            placeholder="/etc/ssl/certs/l8py.crt"
            bind:value={cfgCertPath}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>

        <div>
          <label for="cfg-key-path" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Wildcard / Custom Private Key Path
          </label>
          <input
            id="cfg-key-path"
            type="text"
            placeholder="/etc/ssl/private/l8py.key"
            bind:value={cfgKeyPath}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>

        <div>
          <label for="cfg-email" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Certbot Email (optional)
          </label>
          <input
            id="cfg-email"
            type="email"
            placeholder="admin@l8py.com"
            bind:value={cfgCertbotEmail}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>

        <div class="grid grid-cols-2 gap-3">
          <div>
            <label for="cfg-body-size" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Default Max Body
            </label>
            <input
              id="cfg-body-size"
              type="text"
              placeholder="20m"
              bind:value={cfgMaxBodySize}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
          <div>
            <label for="cfg-timeout" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Proxy Timeout (s)
            </label>
            <input
              id="cfg-timeout"
              type="number"
              min="5"
              max="3600"
              bind:value={cfgReadTimeout}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-5 text-xs">
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={cfgForceHttps} />
          <span>Force HTTP → HTTPS redirect (keeps ACME challenge open)</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={cfgWebsocket} />
          <span>Enable WebSocket Upgrade headers</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={cfgDisableBuffering} />
          <span>Disable proxy buffering (recommended for bots/SSE)</span>
        </label>
      </div>

      <div class="flex justify-end">
        <button
          type="submit"
          class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
          disabled={savingSettings}
        >
          {savingSettings ? 'Saving…' : 'Save Auto-Subdomain Settings'}
        </button>
      </div>
    </form>
  {:else}
    <div class="space-y-5">
      <div class="panel-card p-5 flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 class="text-sm font-semibold">Legacy Nginx Config Migration</h2>
          <p class="text-xs mt-0.5" style="color: var(--muted);">
            Parses <code class="mono-tabular">/etc/nginx/sites-enabled</code> and <code class="mono-tabular">/etc/nginx/conf.d</code> (including <code class="mono-tabular">map $host</code> blocks). Every migration backs up the original file, validates with <code class="mono-tabular">nginx -t</code>, and rolls back atomically on any error.
          </p>
        </div>
        <button
          type="button"
          class="btn-secondary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
          disabled={scanningLegacy}
          onclick={handleRescanLegacy}
        >
          {scanningLegacy ? 'Scanning…' : 'Rescan /etc/nginx'}
        </button>
      </div>

      {#if legacyCandidates.length === 0}
        <div class="panel-card p-8 text-center space-y-2">
          <h3 class="text-base font-medium">No unmigrated legacy Nginx configs found</h3>
          <p class="text-sm" style="color: var(--muted);">
            All active proxy configs in <code class="mono-tabular">/etc/nginx</code> are either already managed by RustOps or system defaults.
          </p>
        </div>
      {:else}
        {#each legacyCandidates as file (file.path)}
          {@const drafts = migrationDrafts[file.path] ?? []}
          {@const selectedCount = drafts.filter((d) => d.selected).length}
          <article class="panel-card p-5 space-y-4">
            <div class="flex flex-wrap items-start justify-between gap-3">
              <div class="space-y-1">
                <div class="flex flex-wrap items-center gap-2">
                  <h3 class="text-sm font-semibold mono-tabular wrap-anywhere">{file.path}</h3>
                  {#if file.is_symlink}
                    <span class="rounded-full border px-2 py-0.5 text-[10px]" style="color: var(--muted);">
                      symlink → {file.canonical_path}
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

              <button
                type="button"
                class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
                disabled={migratingFile === file.path || selectedCount === 0}
                onclick={() => handleMigrateFile(file)}
              >
                {migratingFile === file.path
                  ? 'Migrating & Testing…'
                  : `Migrate Selected (${selectedCount})`}
              </button>
            </div>

            <div class="table-scroll-region rounded-md border" role="region" aria-label="Parsed legacy sites">
              <table class="w-full text-left border-collapse text-xs">
                <thead>
                  <tr class="border-b uppercase tracking-wider text-[11px]" style="color: var(--muted); background-color: var(--surface-elevated);">
                    <th class="py-2.5 px-3 font-medium">Use</th>
                    <th class="py-2.5 px-3 font-medium">Domain</th>
                    <th class="py-2.5 px-3 font-medium">Upstream</th>
                    <th class="py-2.5 px-3 font-medium">SSL Mode & Certs</th>
                  </tr>
                </thead>
                <tbody class="divide-y">
                  {#each drafts as item, idx (item.domain)}
                    <tr class="table-row align-top">
                      <td class="py-2.5 px-3">
                        <input type="checkbox" bind:checked={item.selected} aria-label={`Select ${item.domain}`} />
                      </td>
                      <td class="py-2.5 px-3 space-y-1">
                        <div class="font-medium mono-tabular">{item.domain}</div>
                        {#if item.cert_expired}
                          <span
                            class="inline-flex rounded-full border px-1.5 py-0.5 text-[10px] font-medium"
                            style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                          >
                            Cert EXPIRED
                          </span>
                        {/if}
                        {#each item.notes as note (note)}
                          <div class="text-[11px] max-w-64" style="color: var(--muted);">{note}</div>
                        {/each}
                      </td>
                      <td class="py-2.5 px-3">
                        <input
                          type="text"
                          bind:value={item.upstream}
                          aria-label={`Upstream for ${item.domain}`}
                          class="w-44 rounded border px-2 py-1 text-xs mono-tabular"
                          style="background-color: var(--bg); color: var(--text);"
                        />
                      </td>
                      <td class="py-2.5 px-3 space-y-1.5">
                        <div class="flex flex-wrap items-center gap-2">
                          <select
                            bind:value={item.ssl_mode}
                            aria-label={`SSL mode for ${item.domain}`}
                            class="rounded border px-2 py-1 text-xs"
                            style="background-color: var(--bg); color: var(--text);"
                          >
                            <option value="custom">Custom / Wildcard</option>
                            <option value="certbot">Certbot</option>
                            <option value="http">HTTP Only</option>
                          </select>
                          {#if (settings?.default_ssl_cert_path || cfgCertPath) && (settings?.default_ssl_key_path || cfgKeyPath)}
                            <button
                              type="button"
                              class="btn-secondary rounded px-2 py-1 text-[11px]"
                              onclick={() => applyWildcardToDraft(file.path, idx)}
                            >
                              Use Default Wildcard Cert
                            </button>
                          {/if}
                        </div>
                        {#if item.ssl_mode === 'custom'}
                          <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
                            <input
                              type="text"
                              placeholder="Cert path"
                              bind:value={item.ssl_cert_path}
                              class="rounded border px-2 py-1 text-[11px] mono-tabular"
                              style="background-color: var(--bg); color: var(--text);"
                            />
                            <input
                              type="text"
                              placeholder="Key path"
                              bind:value={item.ssl_key_path}
                              class="rounded border px-2 py-1 text-[11px] mono-tabular"
                              style="background-color: var(--bg); color: var(--text);"
                            />
                          </div>
                        {/if}
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>

            <label class="inline-flex items-center gap-2 text-xs cursor-pointer">
              <input type="checkbox" bind:checked={disableSourceByFile[file.path]} />
              <span>
                Back up and disable <code class="mono-tabular">{file.path}</code> once <code class="mono-tabular">nginx -t</code> succeeds (prevents duplicate <code class="mono-tabular">server_name</code> conflicts)
              </span>
            </label>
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
          <div class="table-scroll-region">
            <table class="w-full text-left border-collapse text-xs">
              <thead>
                <tr class="border-b" style="color: var(--muted);">
                  <th class="py-2.5 px-4 font-medium">Name</th>
                  <th class="py-2.5 px-4 font-medium">Status</th>
                  <th class="py-2.5 px-4 font-medium">Expiry</th>
                  <th class="py-2.5 px-4 font-medium">Certificate Path</th>
                </tr>
              </thead>
              <tbody class="divide-y">
                {#each legacyScan.certbot_certs as cert (cert.name)}
                  <tr class="table-row">
                    <td class="py-2.5 px-4 font-medium mono-tabular">{cert.name}</td>
                    <td class="py-2.5 px-4">
                      <span
                        class="inline-flex rounded-full border px-2 py-0.5 text-[10px] font-medium"
                        style={cert.expired
                          ? 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'
                          : 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'}
                      >
                        {cert.expired ? 'EXPIRED' : 'VALID'}
                      </span>
                    </td>
                    <td class="py-2.5 px-4 mono-tabular" style="color: var(--muted);">{cert.expiry ?? '—'}</td>
                    <td class="py-2.5 px-4 mono-tabular wrap-anywhere" style="color: var(--muted);">{cert.cert_path ?? '—'}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        </div>
      {/if}
    </div>
  {/if}
</section>
