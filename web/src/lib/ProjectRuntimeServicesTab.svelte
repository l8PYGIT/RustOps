<script lang="ts">
  import { onMount } from 'svelte';
  import type { ActionMenuItem } from './ActionMenu.svelte';
  import SlideDrawer from './SlideDrawer.svelte';
  import SpatialServiceBoard from './SpatialServiceBoard.svelte';
  import {
    formatBytes,
    formatCount,
    formatUptime,
    getProjectRuntimeServices,
    inspectProjectService,
    isAbortError,
    listDomains,
    previewProjectEffectiveConfig,
    runProjectServiceAction,
    type DomainView,
    type EffectiveConfigPreview,
    type ProjectRuntimeService,
    type ProjectRuntimeSnapshot,
    type ProjectServiceActionKind,
    type ProjectView,
    type SanitizedServiceInspect,
    type ServiceOrigin,
    type ServiceReconcileState,
  } from './api';

  interface Props {
    project: ProjectView;
    onOpenLogsForService?: (serviceName: string) => void;
    onFeedback?: (kind: 'ok' | 'err', text: string) => void;
  }

  let { project, onOpenLogsForService, onFeedback }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';
  type DrawerTab = 'runtime' | 'storage' | 'metrics' | 'actions';

  let viewState = $state<ViewState>('loading');
  let snapshot = $state<ProjectRuntimeSnapshot | null>(null);
  let allDomains = $state<DomainView[]>([]);
  let errorMessage = $state<string | null>(null);
  let busyKey = $state<string | null>(null);
  let refreshing = $state(false);
  let loadController: AbortController | null = null;

  const PAGE_SIZE = 50;
  let currentPage = $state(1);

  let selectedServiceKey = $state<string | null>(null);
  let drawerTab = $state<DrawerTab>('runtime');

  let totalPages = $derived(
    snapshot ? Math.max(1, Math.ceil(snapshot.services.length / PAGE_SIZE)) : 1,
  );
  let visibleServices = $derived(
    snapshot
      ? snapshot.services.slice((currentPage - 1) * PAGE_SIZE, currentPage * PAGE_SIZE)
      : [],
  );

  function serviceKey(svc: ProjectRuntimeService): string {
    return `${svc.service_name}:${svc.container_id ?? 'missing'}`;
  }

  let activeService = $derived(
    selectedServiceKey && snapshot
      ? (snapshot.services.find((s) => serviceKey(s) === selectedServiceKey) ?? null)
      : null,
  );

  // Inspect modal state (native <dialog>)
  let inspectDialog = $state<HTMLDialogElement | null>(null);
  let inspectLoading = $state(false);
  let inspectError = $state<string | null>(null);
  let inspectData = $state<SanitizedServiceInspect | null>(null);

  // Metrics modal state (native <dialog>)
  let metricsDialog = $state<HTMLDialogElement | null>(null);
  let metricsTarget = $state<ProjectRuntimeService | null>(null);

  // Manifest / Effective Config Preview modal state
  let configDialog = $state<HTMLDialogElement | null>(null);
  let configLoading = $state(false);
  let configError = $state<string | null>(null);
  let configPreview = $state<EffectiveConfigPreview | null>(null);

  function extractPortFromUpstream(upstream: string): number | null {
    const match = upstream.match(/:(\d+)(?:\/|$)/);
    if (!match) return null;
    const port = Number.parseInt(match[1], 10);
    return Number.isFinite(port) ? port : null;
  }

  function domainsForService(svc: ProjectRuntimeService): DomainView[] {
    if (allDomains.length === 0) return [];
    const hostPorts = new Set(
      svc.ports.map((p) => p.host_port).filter((p): p is number => typeof p === 'number'),
    );
    const matched: DomainView[] = [];
    const seen = new Set<string>();

    for (const d of allDomains) {
      const upstreamPort = extractPortFromUpstream(d.upstream);
      const portMatch = upstreamPort !== null && hostPorts.has(upstreamPort);
      const projectPrimaryMatch =
        svc.is_primary && d.project_id !== null && d.project_id === project.id;
      const upstreamHostMatch =
        d.upstream.toLowerCase().includes(`://${svc.service_name.toLowerCase()}:`) ||
        d.upstream.toLowerCase().includes(`://${svc.service_name.toLowerCase()}/`);

      if ((portMatch || projectPrimaryMatch || upstreamHostMatch) && !seen.has(d.id)) {
        seen.add(d.id);
        matched.push(d);
      }
    }
    return matched;
  }

  function internalAddressesForService(svc: ProjectRuntimeService): string[] {
    const addrs: string[] = [];
    const pushUnique = (addr: string) => {
      if (addr && !addrs.includes(addr)) addrs.push(addr);
    };

    const containerPorts = svc.ports.map((p) => p.container_port);
    if (containerPorts.length > 0) {
      for (const cport of containerPorts) {
        pushUnique(`${svc.service_name}:${cport}`);
        if (svc.is_primary && project.network_alias && project.network_alias !== svc.service_name) {
          pushUnique(`${project.network_alias}:${cport}`);
        }
      }
    } else if (svc.is_primary && project.port) {
      pushUnique(`${svc.service_name}:${project.port}`);
      if (project.network_alias && project.network_alias !== svc.service_name) {
        pushUnique(`${project.network_alias}:${project.port}`);
      }
    } else if (svc.is_redis) {
      const socketVol = svc.volumes.find((v) => v.destination.includes('/run/'));
      if (socketVol) {
        pushUnique(`unix://${socketVol.destination}`);
      }
      pushUnique(`${svc.service_name}:6379`);
    } else if (svc.networks.length > 0) {
      pushUnique(svc.service_name);
    }

    for (const p of svc.ports) {
      if (p.host_port) {
        pushUnique(`${p.host_ip ?? '127.0.0.1'}:${p.host_port}`);
      }
    }

    return addrs;
  }

  function originLabel(origin: ServiceOrigin): string {
    switch (origin) {
      case 'repository_managed':
        return 'Repo';
      case 'rustops_managed':
        return 'Managed';
      case 'ui_managed':
        return 'UI';
      case 'external':
        return 'External';
    }
  }

  function stateDotColor(st: ServiceReconcileState): string {
    switch (st) {
      case 'running':
        return 'var(--ok)';
      case 'degraded':
      case 'drift':
      case 'starting':
      case 'restarting':
      case 'orphaned':
        return 'var(--warn)';
      case 'missing':
      case 'failed':
        return 'var(--err)';
      default:
        return 'var(--muted)';
    }
  }

  function stateBadgeStyle(st: ServiceReconcileState): string {
    switch (st) {
      case 'running':
        return 'background-color: var(--ok-bg); color: var(--ok);';
      case 'degraded':
      case 'drift':
      case 'starting':
      case 'restarting':
      case 'orphaned':
        return 'background-color: var(--warn-bg); color: var(--warn);';
      case 'missing':
      case 'failed':
        return 'background-color: var(--err-bg); color: var(--err);';
      default:
        return 'background-color: var(--surface-elevated); color: var(--muted);';
    }
  }

  function shortDigest(digest: string | null): string {
    if (!digest) return '—';
    const clean = digest.replace(/^sha256:/, '');
    return `sha256:${clean.slice(0, 12)}`;
  }

  function shortVolumeName(source: string): string {
    if (source.startsWith('/')) return source;
    const idx = source.indexOf('_');
    return idx > 0 ? source.slice(idx + 1) : source;
  }

  function memPercent(svc: ProjectRuntimeService): number | null {
    if (svc.stats.memory_bytes === null || !svc.stats.memory_limit_bytes) return null;
    return Math.min(100, Math.round((svc.stats.memory_bytes / svc.stats.memory_limit_bytes) * 100));
  }

  function isServiceStopped(svc: ProjectRuntimeService): boolean {
    return svc.state === 'stopped' || svc.state === 'missing' || svc.state === 'failed';
  }

  function selectTile(svc: ProjectRuntimeService) {
    const key = serviceKey(svc);
    if (selectedServiceKey === key) {
      selectedServiceKey = null;
      return;
    }
    selectedServiceKey = key;
    drawerTab = 'runtime';
  }

  function closeDrawer() {
    selectedServiceKey = null;
  }

  async function copyValue(label: string, value: string) {
    try {
      await navigator.clipboard.writeText(value);
      onFeedback?.('ok', `${label} copied to clipboard`);
    } catch {
      onFeedback?.('err', `Could not copy ${label}`);
    }
  }

  function buildTileMenu(svc: ProjectRuntimeService): ActionMenuItem[] {
    const stopped = isServiceStopped(svc);
    const items: ActionMenuItem[] = [
      {
        id: 'logs',
        label: 'View logs',
        onSelect: () => onOpenLogsForService?.(svc.service_name),
      },
      {
        id: 'restart',
        label: stopped ? 'Start service' : 'Restart',
        disabled: busyKey !== null,
        onSelect: () => void handleAction(svc, stopped ? 'start' : 'restart'),
      },
      {
        id: 'inspect',
        label: 'Sanitized inspect',
        disabled: !svc.container_id,
        onSelect: () => void openInspect(svc),
      },
      {
        id: 'metrics',
        label: 'Live metrics',
        onSelect: () => openMetrics(svc),
      },
    ];

    if (svc.origin !== 'rustops_managed') {
      items.push(
        {
          id: 'pull',
          label: 'Pull latest image',
          dividerBefore: true,
          disabled: busyKey !== null,
          onSelect: () => void handleAction(svc, 'pull'),
        },
        {
          id: 'recreate',
          label: 'Recreate container',
          disabled: busyKey !== null,
          onSelect: () => void handleAction(svc, 'recreate'),
        },
        {
          id: 'rebuild',
          label: 'Rebuild from source',
          disabled: busyKey !== null,
          onSelect: () => void handleAction(svc, 'rebuild'),
        },
      );
    }

    if (!stopped) {
      items.push({
        id: 'stop',
        label: 'Stop service',
        tone: 'danger',
        dividerBefore: true,
        disabled: busyKey !== null,
        onSelect: () => void handleAction(svc, 'stop'),
      });
    }

    return items;
  }

  async function loadServices(silent = false) {
    loadController?.abort();
    const ctrl = new AbortController();
    loadController = ctrl;
    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    } else {
      refreshing = true;
    }

    try {
      const [snap, domainsRes] = await Promise.all([
        getProjectRuntimeServices(project.slug, true, ctrl.signal),
        listDomains(ctrl.signal).catch(() => ({ domains: [] as DomainView[] })),
      ]);
      if (ctrl.signal.aborted) return;
      snapshot = snap;
      allDomains = Array.isArray(domainsRes?.domains) ? domainsRes.domains : [];
      if (!silent) {
        currentPage = 1;
      }
      viewState = snap.services.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err)) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to inspect runtime services';
      if (!silent) viewState = 'error';
    } finally {
      if (loadController === ctrl) {
        refreshing = false;
      }
    }
  }

  async function handleAction(svc: ProjectRuntimeService, action: ProjectServiceActionKind) {
    const key = `${svc.service_name}:${action}`;
    if (busyKey) return;
    busyKey = key;
    try {
      const res = await runProjectServiceAction(project.slug, svc.service_name, action, {
        container_name: svc.container_name,
      });
      onFeedback?.('ok', res.message);
      await loadServices(true);
    } catch (err) {
      onFeedback?.(
        'err',
        err instanceof Error ? err.message : `Failed to ${action} ${svc.service_name}`,
      );
    } finally {
      busyKey = null;
    }
  }

  async function openInspect(svc: ProjectRuntimeService) {
    inspectData = null;
    inspectError = null;
    inspectLoading = true;
    inspectDialog?.showModal();
    try {
      inspectData = await inspectProjectService(
        project.slug,
        svc.service_name,
        svc.container_name,
      );
    } catch (err) {
      inspectError = err instanceof Error ? err.message : 'Failed to inspect container';
    } finally {
      inspectLoading = false;
    }
  }

  function openMetrics(svc: ProjectRuntimeService) {
    metricsTarget = svc;
    metricsDialog?.showModal();
  }

  async function openConfigPreview() {
    configPreview = null;
    configError = null;
    configLoading = true;
    configDialog?.showModal();
    try {
      configPreview = await previewProjectEffectiveConfig(project.slug, {});
    } catch (err) {
      configError = err instanceof Error ? err.message : 'Failed to load effective config preview';
    } finally {
      configLoading = false;
    }
  }

  $effect(() => {
    const slug = project.slug;
    if (slug) {
      selectedServiceKey = null;
      void loadServices(false);
    }
  });

  onMount(() => {
    return () => {
      loadController?.abort();
    };
  });
</script>

<section class="space-y-4" aria-label="Project runtime services">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div class="space-y-0.5 min-w-0">
      <div class="flex flex-wrap items-center gap-2">
        <h2 class="text-sm font-semibold">Runtime Services</h2>
        {#if snapshot && snapshot.services.length > 0}
          <span
            class="rounded-full border px-2 py-0.5 text-[11px] mono-tabular whitespace-nowrap"
            style="background-color: var(--surface); border-color: var(--border); color: var(--muted);"
          >
            {formatCount(snapshot.services.length)}
            {snapshot.services.length === 1 ? 'service' : 'services'}
          </span>
        {/if}
      </div>
      <p class="text-xs" style="color: var(--muted);">
        Freeform magnetic canvas (<span class="mono-tabular">--no-deps</span> isolated actions). Drag
        services and sticky notes freely, pan &amp; zoom, or click any node to inspect.
      </p>
    </div>

    <div class="flex items-center gap-2 shrink-0">
      <button
        type="button"
        class="btn-secondary h-8 rounded-md px-3 text-xs font-medium whitespace-nowrap"
        onclick={openConfigPreview}
      >
        Effective Config &amp; Drift
      </button>
      <button
        type="button"
        class="btn-secondary h-8 rounded-md px-3 text-xs font-medium whitespace-nowrap disabled:opacity-60"
        disabled={refreshing || viewState === 'loading'}
        onclick={() => loadServices(true)}
      >
        {refreshing ? 'Refreshing…' : 'Refresh'}
      </button>
    </div>
  </div>

  {#if viewState === 'loading'}
    <div class="rw-canvas p-5 sm:p-6">
      <div class="rw-grid">
        {#each [1, 2, 3] as idx (idx)}
          <div class="rw-tile p-4 space-y-4 animate-pulse">
            <div class="flex items-center gap-3">
              <div class="h-9 w-9 rounded-lg" style="background-color: var(--surface-elevated);"></div>
              <div class="space-y-1.5 flex-1">
                <div class="h-3.5 w-28 rounded" style="background-color: var(--surface-elevated);"></div>
                <div class="h-2.5 w-40 rounded" style="background-color: var(--surface-elevated);"></div>
              </div>
            </div>
            <div class="h-3 w-full rounded" style="background-color: var(--surface-elevated);"></div>
          </div>
        {/each}
      </div>
    </div>
  {:else if viewState === 'error'}
    <div
      role="alert"
      class="panel-card p-5 space-y-2.5"
      style="border-color: var(--err-border); background-color: var(--err-bg);"
    >
      <div class="text-xs font-semibold" style="color: var(--err);">
        Unable to load runtime services
      </div>
      <p class="text-xs wrap-anywhere">{errorMessage}</p>
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
        onclick={() => loadServices(false)}
      >
        Retry
      </button>
    </div>
  {:else if viewState === 'empty' || !snapshot}
    <div class="rw-canvas p-10 text-center space-y-2">
      <h3 class="text-sm font-medium">No runtime services discovered</h3>
      <p class="text-xs max-w-md mx-auto" style="color: var(--muted);">
        Deploy this project or configure Compose / multi-part components to manage individual services here.
      </p>
    </div>
  {:else}
    <SpatialServiceBoard
      projectSlug={project.slug}
      branchLabel={project.branch || 'runtime'}
      services={visibleServices}
      {selectedServiceKey}
      {busyKey}
      getServiceKey={serviceKey}
      getDomains={domainsForService}
      getInternalAddresses={internalAddressesForService}
      getMenuItems={buildTileMenu}
      onSelectService={selectTile}
    />

    {#if totalPages > 1}
      <div
        class="flex flex-wrap items-center justify-between gap-2 text-xs pt-1"
        style="color: var(--muted);"
      >
        <span class="mono-tabular">
          Showing {formatCount((currentPage - 1) * PAGE_SIZE + 1)}–{formatCount(Math.min(currentPage * PAGE_SIZE, snapshot.services.length))} of {formatCount(snapshot.services.length)} services
        </span>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="btn-secondary rounded px-2.5 py-1 text-xs disabled:opacity-50"
            disabled={currentPage <= 1}
            onclick={() => (currentPage = Math.max(1, currentPage - 1))}
          >
            Previous
          </button>
          <span class="mono-tabular">Page {currentPage} / {totalPages}</span>
          <button
            type="button"
            class="btn-secondary rounded px-2.5 py-1 text-xs disabled:opacity-50"
            disabled={currentPage >= totalPages}
            onclick={() => (currentPage = Math.min(totalPages, currentPage + 1))}
          >
            Next
          </button>
        </div>
      </div>
    {/if}
  {/if}
</section>

<!-- Railway Slide-Over Service Inspector Drawer -->
<SlideDrawer
  open={Boolean(activeService)}
  onClose={closeDrawer}
  title={activeService?.service_name ?? ''}
  subtitle={activeService?.image ?? null}
  statusColor={activeService ? stateDotColor(activeService.state) : null}
  badge={activeService ? originLabel(activeService.origin) : null}
  ariaLabel={activeService ? `${activeService.service_name} service details` : 'Service details'}
>
  {#snippet headerActions()}
    {#if activeService}
      <button
        type="button"
        class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium whitespace-nowrap"
        onclick={() => onOpenLogsForService?.(activeService.service_name)}
      >
        Logs
      </button>
    {/if}
  {/snippet}

  {#snippet tabs()}
    {#if activeService}
      <div class="ro-tablist border-b-0" role="tablist" aria-label="Service inspector sections">
        <button
          type="button"
          role="tab"
          class="ro-tab"
          aria-selected={drawerTab === 'runtime'}
          onclick={() => (drawerTab = 'runtime')}
        >
          Runtime
        </button>
        <button
          type="button"
          role="tab"
          class="ro-tab"
          aria-selected={drawerTab === 'storage'}
          onclick={() => (drawerTab = 'storage')}
        >
          Mounts &amp; Net
        </button>
        <button
          type="button"
          role="tab"
          class="ro-tab"
          aria-selected={drawerTab === 'metrics'}
          onclick={() => (drawerTab = 'metrics')}
        >
          Metrics
        </button>
        <button
          type="button"
          role="tab"
          class="ro-tab"
          aria-selected={drawerTab === 'actions'}
          onclick={() => (drawerTab = 'actions')}
        >
          Actions
        </button>
      </div>
    {/if}
  {/snippet}

  {#if activeService}
    {@const pct = memPercent(activeService)}
    {@const stopped = isServiceStopped(activeService)}
    {@const activeDomains = domainsForService(activeService)}
    {@const activeInternals = internalAddressesForService(activeService)}

    {#if activeService.last_failure_reason || activeService.drift_reasons.length > 0}
      <div
        class="rounded-lg border px-3.5 py-2.5 space-y-1 wrap-anywhere"
        style="border-color: var(--warn-border); background-color: var(--warn-bg);"
      >
        {#if activeService.last_failure_reason}
          <div style="color: var(--warn);">{activeService.last_failure_reason}</div>
        {/if}
        {#each activeService.drift_reasons as reason (reason)}
          <div style="color: var(--muted);">
            <strong style="color: var(--warn);">Drift:</strong> {reason}
          </div>
        {/each}
      </div>
    {/if}

    {#if drawerTab === 'runtime'}
      <!-- Public Domains & Internal Addresses -->
      {#if activeDomains.length > 0 || activeInternals.length > 0}
        <div
          class="rounded-xl border p-4 space-y-3"
          style="background-color: var(--bg); border-color: var(--border);"
        >
          <div class="text-[11px] font-medium" style="color: var(--muted);">
            Domains &amp; Internal Addresses
          </div>

          {#if activeDomains.length > 0}
            <div class="space-y-1.5">
              {#each activeDomains as dom (dom.id)}
                {@const fullUrl = `${dom.ssl_enabled ? 'https' : 'http'}://${dom.domain}`}
                <div
                  class="flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5"
                  style="background-color: var(--surface); border-color: var(--border);"
                >
                  <a
                    href={fullUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                    class="mono-tabular text-[11px] truncate hover:underline"
                    style="color: var(--accent);"
                    title={fullUrl}
                  >
                    {fullUrl}
                  </a>
                  <button
                    type="button"
                    class="text-[10px] px-1.5 py-0.5 rounded btn-secondary shrink-0"
                    onclick={() => copyValue('Domain URL', fullUrl)}
                  >
                    Copy
                  </button>
                </div>
              {/each}
            </div>
          {/if}

          {#if activeInternals.length > 0}
            <div class="space-y-1.5">
              <div class="text-[10px] uppercase tracking-wider" style="color: var(--muted);">
                Internal
              </div>
              <div class="flex flex-wrap gap-1.5">
                {#each activeInternals as addr (addr)}
                  <button
                    type="button"
                    class="rounded-md border px-2 py-1 mono-tabular text-[11px] btn-secondary max-w-full truncate"
                    title={`Copy internal address (${addr})`}
                    onclick={() => copyValue('Internal address', addr)}
                  >
                    {addr}
                  </button>
                {/each}
              </div>
            </div>
          {/if}
        </div>
      {/if}

      <!-- Active Release & Runtime Identity -->
      <div
        class="rounded-xl border p-4 space-y-3"
        style="background-color: var(--bg); border-color: var(--border);"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-2 min-w-0">
            <span
              class="rounded-full px-2 py-0.5 text-[11px] font-medium capitalize whitespace-nowrap"
              style={stateBadgeStyle(activeService.state)}
            >
              {activeService.state === 'running' ? 'Active' : activeService.state}
            </span>
            {#if activeService.active_release}
              <span class="mono-tabular font-medium truncate">{activeService.active_release}</span>
            {/if}
          </div>
          <span class="mono-tabular whitespace-nowrap" style="color: var(--muted);">
            Up {formatUptime(activeService.uptime_secs)}
          </span>
        </div>

        <dl class="space-y-2 pt-2 border-t" style="border-color: var(--border-subtle);">
          <div class="flex items-baseline justify-between gap-3">
            <dt class="shrink-0" style="color: var(--muted);">Container</dt>
            <dd
              class="mono-tabular truncate text-right"
              title={activeService.container_name ?? undefined}
            >
              {activeService.container_name ?? 'missing'}
            </dd>
          </div>
          <div class="flex items-baseline justify-between gap-3">
            <dt class="shrink-0" style="color: var(--muted);">Container ID</dt>
            <dd class="min-w-0 truncate text-right">
              {#if activeService.container_id}
                <button
                  type="button"
                  class="mono-tabular underline decoration-dotted underline-offset-2"
                  title="Copy container ID"
                  onclick={() => copyValue('Container ID', activeService.container_id!)}
                >
                  {activeService.container_id}
                </button>
              {:else}
                <span class="mono-tabular">—</span>
              {/if}
            </dd>
          </div>
          <div class="flex items-baseline justify-between gap-3">
            <dt class="shrink-0" style="color: var(--muted);">Digest</dt>
            <dd class="min-w-0 truncate text-right">
              {#if activeService.image_digest}
                <button
                  type="button"
                  class="mono-tabular underline decoration-dotted underline-offset-2"
                  title={`Copy full digest (${activeService.image_digest})`}
                  onclick={() => copyValue('Image digest', activeService.image_digest!)}
                >
                  {shortDigest(activeService.image_digest)}
                </button>
              {:else}
                <span class="mono-tabular">—</span>
              {/if}
            </dd>
          </div>
          <div class="flex items-baseline justify-between gap-3">
            <dt class="shrink-0" style="color: var(--muted);">Health</dt>
            <dd class="capitalize">{activeService.health_status ?? 'none'}</dd>
          </div>
        </dl>
      </div>

      <!-- CPU & Memory Glance -->
      <div class="grid grid-cols-2 gap-3">
        <div
          class="rounded-xl border p-3.5"
          style="background-color: var(--bg); border-color: var(--border);"
        >
          <div class="text-[11px]" style="color: var(--muted);">CPU Usage</div>
          <div class="text-base font-semibold mono-tabular mt-1">
            {activeService.stats.cpu_percent !== null
              ? `${activeService.stats.cpu_percent.toFixed(1)}%`
              : '—'}
          </div>
        </div>
        <div
          class="rounded-xl border p-3.5 space-y-1.5"
          style="background-color: var(--bg); border-color: var(--border);"
        >
          <div class="flex items-baseline justify-between text-[11px]" style="color: var(--muted);">
            <span>Memory</span>
            {#if pct !== null}
              <span class="mono-tabular">{pct}%</span>
            {/if}
          </div>
          <div class="text-base font-semibold mono-tabular">
            {activeService.stats.memory_bytes !== null
              ? formatBytes(activeService.stats.memory_bytes)
              : '—'}
          </div>
          {#if pct !== null}
            <div
              class="h-1 w-full rounded-full overflow-hidden"
              style="background-color: var(--surface-elevated);"
            >
              <div
                class="h-full rounded-full meter-fill"
                style={`width: ${pct}%; background-color: ${pct >= 85 ? 'var(--err)' : pct >= 65 ? 'var(--warn)' : 'var(--accent)'};`}
              ></div>
            </div>
          {/if}
        </div>
      </div>
    {:else if drawerTab === 'storage'}
      <div class="space-y-4">
        <div class="space-y-2">
          <div class="text-[11px] font-medium" style="color: var(--muted);">
            Volumes ({formatCount(activeService.volumes.length)})
          </div>
          {#if activeService.volumes.length === 0}
            <div
              class="rounded-xl border p-3.5"
              style="background-color: var(--bg); border-color: var(--border); color: var(--muted);"
            >
              No volumes mounted.
            </div>
          {:else}
            <div class="space-y-2">
              {#each activeService.volumes as vol (`${vol.source}:${vol.destination}`)}
                <div
                  class="rounded-xl border p-3 flex items-center justify-between gap-3 mono-tabular"
                  style="background-color: var(--bg); border-color: var(--border);"
                >
                  <div class="min-w-0 flex-1">
                    <div class="font-medium truncate" title={vol.destination}>
                      {vol.destination}
                    </div>
                    <div
                      class="text-[11px] truncate mt-0.5"
                      style="color: var(--muted);"
                      title={vol.source}
                    >
                      {shortVolumeName(vol.source)}
                    </div>
                  </div>
                  <span
                    class="rounded px-1.5 py-0.5 text-[10px] shrink-0"
                    style="background-color: var(--surface-elevated); color: var(--muted);"
                  >
                    {vol.read_only ? 'RO' : 'RW'}
                  </span>
                </div>
              {/each}
            </div>
          {/if}
        </div>

        {#if activeService.ports.length > 0}
          <div class="space-y-2">
            <div class="text-[11px] font-medium" style="color: var(--muted);">
              Published Ports ({formatCount(activeService.ports.length)})
            </div>
            <div class="space-y-1.5">
              {#each activeService.ports as p (`${p.host_port ?? 'int'}:${p.container_port}/${p.protocol}`)}
                <div
                  class="rounded-xl border px-3 py-2 mono-tabular wrap-anywhere"
                  style="background-color: var(--bg); border-color: var(--border);"
                >
                  {p.host_port
                    ? `${p.host_ip ?? '127.0.0.1'}:${p.host_port} → ${p.container_port}/${p.protocol}`
                    : `${p.container_port}/${p.protocol}`}
                </div>
              {/each}
            </div>
          </div>
        {/if}

        <div class="space-y-2">
          <div class="text-[11px] font-medium" style="color: var(--muted);">
            Docker Networks ({formatCount(activeService.networks.length)})
          </div>
          {#if activeService.networks.length === 0}
            <div
              class="rounded-xl border p-3.5"
              style="background-color: var(--bg); border-color: var(--border); color: var(--muted);"
            >
              No networks attached.
            </div>
          {:else}
            <div class="flex flex-wrap gap-1.5">
              {#each activeService.networks as net (net)}
                <span
                  class="rounded-lg border px-2.5 py-1 mono-tabular text-[11px] wrap-anywhere"
                  style="background-color: var(--bg); border-color: var(--border);"
                >
                  {net}
                </span>
              {/each}
            </div>
          {/if}
        </div>

        {#if activeService.depends_on.length > 0}
          <div class="space-y-1.5">
            <div class="text-[11px] font-medium" style="color: var(--muted);">Depends On</div>
            <div class="mono-tabular wrap-anywhere">{activeService.depends_on.join(', ')}</div>
          </div>
        {/if}
      </div>
    {:else if drawerTab === 'metrics'}
      <div class="space-y-3">
        <div
          class="rounded-xl border p-4 space-y-2"
          style="background-color: var(--bg); border-color: var(--border);"
        >
          <div class="flex items-baseline justify-between gap-2">
            <span style="color: var(--muted);">Memory Allocation</span>
            <span class="mono-tabular font-medium">
              {activeService.stats.memory_bytes !== null
                ? formatBytes(activeService.stats.memory_bytes)
                : '—'}
              {#if activeService.stats.memory_limit_bytes}
                <span style="color: var(--muted);">
                  / {formatBytes(activeService.stats.memory_limit_bytes)}
                </span>
              {/if}
            </span>
          </div>
          {#if pct !== null}
            <div
              class="h-1.5 w-full rounded-full overflow-hidden"
              style="background-color: var(--surface-elevated);"
            >
              <div
                class="h-full rounded-full meter-fill"
                style={`width: ${pct}%; background-color: ${pct >= 85 ? 'var(--err)' : pct >= 65 ? 'var(--warn)' : 'var(--accent)'};`}
              ></div>
            </div>
          {/if}
        </div>

        <div class="grid grid-cols-2 gap-3">
          <div
            class="rounded-xl border p-3.5"
            style="background-color: var(--bg); border-color: var(--border);"
          >
            <div class="text-[11px]" style="color: var(--muted);">Network RX / TX</div>
            <div class="mono-tabular font-semibold mt-1">
              {activeService.stats.net_rx_bytes !== null
                ? `${formatBytes(activeService.stats.net_rx_bytes)} / ${formatBytes(activeService.stats.net_tx_bytes ?? 0)}`
                : '—'}
            </div>
          </div>
          <div
            class="rounded-xl border p-3.5"
            style="background-color: var(--bg); border-color: var(--border);"
          >
            <div class="text-[11px]" style="color: var(--muted);">Disk Read / Write</div>
            <div class="mono-tabular font-semibold mt-1">
              {activeService.stats.block_read_bytes !== null
                ? `${formatBytes(activeService.stats.block_read_bytes)} / ${formatBytes(activeService.stats.block_write_bytes ?? 0)}`
                : '—'}
            </div>
          </div>
          <div
            class="rounded-xl border p-3.5"
            style="background-color: var(--bg); border-color: var(--border);"
          >
            <div class="text-[11px]" style="color: var(--muted);">Active PIDs</div>
            <div class="mono-tabular font-semibold mt-1">
              {formatCount(activeService.stats.pids)}
            </div>
          </div>
          <div
            class="rounded-xl border p-3.5"
            style="background-color: var(--bg); border-color: var(--border);"
          >
            <div class="text-[11px]" style="color: var(--muted);">Restarts / Exit</div>
            <div class="mono-tabular font-semibold mt-1">
              {formatCount(activeService.restart_count)} / {activeService.last_exit_code ?? '—'}
              {#if activeService.oom_killed}
                <span class="ml-1" style="color: var(--err);">OOM</span>
              {/if}
            </div>
          </div>
        </div>

        <button
          type="button"
          class="btn-secondary w-full h-8 rounded-lg text-xs font-medium"
          onclick={() => openMetrics(activeService)}
        >
          Open metrics dialog
        </button>
      </div>
    {:else}
      <div class="space-y-4">
        <div
          class="rounded-xl border p-4 space-y-3"
          style="background-color: var(--bg); border-color: var(--border);"
        >
          <div class="font-medium">Lifecycle &amp; Diagnostics</div>
          <div class="grid grid-cols-2 gap-2">
            {#if stopped}
              <button
                type="button"
                class="btn-primary h-8 rounded-lg text-xs font-medium disabled:opacity-50"
                disabled={busyKey !== null}
                onclick={() => handleAction(activeService, 'start')}
              >
                {busyKey === `${activeService.service_name}:start` ? 'Starting…' : 'Start service'}
              </button>
            {:else}
              <button
                type="button"
                class="btn-primary h-8 rounded-lg text-xs font-medium disabled:opacity-50"
                disabled={busyKey !== null}
                onclick={() => handleAction(activeService, 'restart')}
              >
                {busyKey === `${activeService.service_name}:restart` ? 'Restarting…' : 'Restart'}
              </button>
            {/if}
            <button
              type="button"
              class="btn-secondary h-8 rounded-lg text-xs font-medium disabled:opacity-50"
              disabled={!activeService.container_id}
              onclick={() => openInspect(activeService)}
            >
              Sanitized Inspect
            </button>
          </div>
        </div>

        {#if activeService.origin !== 'rustops_managed'}
          <div
            class="rounded-xl border p-4 space-y-3"
            style="background-color: var(--bg); border-color: var(--border);"
          >
            <div class="space-y-0.5">
              <div class="font-medium">Maintenance</div>
              <p class="text-[11px]" style="color: var(--muted);">
                Runs isolated (<span class="mono-tabular">--no-deps</span>) without restarting sibling services.
              </p>
            </div>
            <div class="flex flex-wrap gap-2">
              <button
                type="button"
                class="btn-secondary h-8 rounded-lg px-3 text-xs font-medium disabled:opacity-50"
                disabled={busyKey !== null}
                onclick={() => handleAction(activeService, 'pull')}
              >
                {busyKey === `${activeService.service_name}:pull` ? 'Pulling…' : 'Pull image'}
              </button>
              <button
                type="button"
                class="btn-secondary h-8 rounded-lg px-3 text-xs font-medium disabled:opacity-50"
                disabled={busyKey !== null}
                onclick={() => handleAction(activeService, 'recreate')}
              >
                {busyKey === `${activeService.service_name}:recreate` ? 'Recreating…' : 'Recreate'}
              </button>
              <button
                type="button"
                class="btn-secondary h-8 rounded-lg px-3 text-xs font-medium disabled:opacity-50"
                disabled={busyKey !== null}
                onclick={() => handleAction(activeService, 'rebuild')}
              >
                {busyKey === `${activeService.service_name}:rebuild` ? 'Rebuilding…' : 'Rebuild'}
              </button>
            </div>
          </div>
        {/if}

        {#if !stopped}
          <div
            class="rounded-xl border p-4 flex items-center justify-between gap-3"
            style="border-color: var(--err-border); background-color: var(--err-bg);"
          >
            <div class="space-y-0.5 min-w-0">
              <div class="font-medium" style="color: var(--err);">Stop service</div>
              <div class="text-[11px] wrap-anywhere" style="color: var(--muted);">
                Stops only <span class="mono-tabular">{activeService.service_name}</span>.
              </div>
            </div>
            <button
              type="button"
              class="btn-secondary h-8 rounded-lg px-3 text-xs font-medium shrink-0 disabled:opacity-50"
              style="border-color: var(--err-border); color: var(--err);"
              disabled={busyKey !== null}
              onclick={() => handleAction(activeService, 'stop')}
            >
              {busyKey === `${activeService.service_name}:stop` ? 'Stopping…' : 'Stop'}
            </button>
          </div>
        {/if}
      </div>
    {/if}
  {/if}
</SlideDrawer>

<!-- Sanitized Container Inspect Dialog -->
<dialog bind:this={inspectDialog} class="ro-modal" aria-labelledby="inspect-modal-title">
  <div class="flex items-center justify-between gap-3 px-5 py-3.5 border-b shrink-0">
    <h1 id="inspect-modal-title" class="text-sm font-semibold">
      Sanitized Service Inspect
      {#if inspectData}
        <span class="mono-tabular font-normal" style="color: var(--muted);">
          — {inspectData.service_name}
        </span>
      {/if}
    </h1>
    <form method="dialog">
      <button type="submit" class="btn-secondary rounded px-2.5 py-1 text-xs">Close</button>
    </form>
  </div>
  <div class="p-5 overflow-y-auto space-y-4 text-xs">
    {#if inspectLoading}
      <p style="color: var(--muted);">Inspecting container runtime…</p>
    {:else if inspectError}
      <p style="color: var(--err);">{inspectError}</p>
    {:else if inspectData}
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div>
          <span style="color: var(--muted);">Container:</span>
          <div class="mono-tabular font-medium wrap-anywhere">{inspectData.container_name}</div>
        </div>
        <div>
          <span style="color: var(--muted);">Image Digest:</span>
          <div class="mono-tabular font-medium wrap-anywhere">{inspectData.image_digest ?? '—'}</div>
        </div>
        <div>
          <span style="color: var(--muted);">State / Health:</span>
          <div class="mono-tabular font-medium">
            {inspectData.state} ({inspectData.health_status ?? 'none'})
          </div>
        </div>
        <div>
          <span style="color: var(--muted);">Command:</span>
          <div class="mono-tabular wrap-anywhere">
            {inspectData.command.length > 0 ? inspectData.command.join(' ') : '—'}
          </div>
        </div>
      </div>

      <div class="space-y-1.5">
        <div class="font-medium">Sanitized Environment Variables (secrets redacted)</div>
        <div class="rounded-md border p-3 max-h-60 overflow-y-auto space-y-1 mono-tabular" style="background-color: var(--bg);">
          {#each inspectData.env_redacted as [k, v] (k)}
            <div class="wrap-anywhere">
              <span style="color: var(--accent);">{k}</span>={v}
            </div>
          {:else}
            <div style="color: var(--muted);">No environment variables reported.</div>
          {/each}
        </div>
      </div>
    {/if}
  </div>
</dialog>

<!-- Service Metrics Dialog -->
<dialog bind:this={metricsDialog} class="ro-modal" aria-labelledby="metrics-modal-title">
  <div class="flex items-center justify-between gap-3 px-5 py-3.5 border-b shrink-0">
    <h1 id="metrics-modal-title" class="text-sm font-semibold">
      Service Metrics
      {#if metricsTarget}
        <span class="mono-tabular font-normal" style="color: var(--muted);">
          — {metricsTarget.service_name}
        </span>
      {/if}
    </h1>
    <form method="dialog">
      <button type="submit" class="btn-secondary rounded px-2.5 py-1 text-xs">Close</button>
    </form>
  </div>
  {#if metricsTarget}
    <div class="p-5 grid grid-cols-2 gap-3 text-xs">
      <div class="panel-card p-3">
        <div style="color: var(--muted);">CPU Usage</div>
        <div class="text-base font-semibold mono-tabular mt-1">
          {metricsTarget.stats.cpu_percent !== null
            ? `${metricsTarget.stats.cpu_percent.toFixed(2)}%`
            : '—'}
        </div>
      </div>
      <div class="panel-card p-3">
        <div style="color: var(--muted);">Memory / Limit</div>
        <div class="text-base font-semibold mono-tabular mt-1">
          {metricsTarget.stats.memory_bytes !== null
            ? formatBytes(metricsTarget.stats.memory_bytes)
            : '—'}
          {#if metricsTarget.stats.memory_limit_bytes}
            <span class="text-xs font-normal" style="color: var(--muted);">
              / {formatBytes(metricsTarget.stats.memory_limit_bytes)}
            </span>
          {/if}
        </div>
      </div>
      <div class="panel-card p-3">
        <div style="color: var(--muted);">Network RX / TX</div>
        <div class="text-sm font-semibold mono-tabular mt-1">
          {formatBytes(metricsTarget.stats.net_rx_bytes ?? 0)} /
          {formatBytes(metricsTarget.stats.net_tx_bytes ?? 0)}
        </div>
      </div>
      <div class="panel-card p-3">
        <div style="color: var(--muted);">Block Read / Write</div>
        <div class="text-sm font-semibold mono-tabular mt-1">
          {formatBytes(metricsTarget.stats.block_read_bytes ?? 0)} /
          {formatBytes(metricsTarget.stats.block_write_bytes ?? 0)}
        </div>
      </div>
      <div class="panel-card p-3">
        <div style="color: var(--muted);">PIDs</div>
        <div class="text-sm font-semibold mono-tabular mt-1">
          {formatCount(metricsTarget.stats.pids)}
        </div>
      </div>
      <div class="panel-card p-3">
        <div style="color: var(--muted);">Restarts / Uptime</div>
        <div class="text-sm font-semibold mono-tabular mt-1">
          {formatCount(metricsTarget.restart_count)} / {formatUptime(metricsTarget.uptime_secs)}
        </div>
      </div>
    </div>
  {/if}
</dialog>

<!-- Effective Manifest & Config Provenance Dialog -->
<dialog bind:this={configDialog} class="ro-modal" aria-labelledby="config-preview-title">
  <div class="flex items-center justify-between gap-3 px-5 py-3.5 border-b shrink-0">
    <h1 id="config-preview-title" class="text-sm font-semibold">
      Effective Configuration &amp; Provenance
    </h1>
    <form method="dialog">
      <button type="submit" class="btn-secondary rounded px-2.5 py-1 text-xs">Close</button>
    </form>
  </div>
  <div class="p-5 overflow-y-auto space-y-4 text-xs">
    {#if configLoading}
      <p style="color: var(--muted);">Evaluating rustops.toml, Compose, stack, and UI overrides…</p>
    {:else if configError}
      <p style="color: var(--err);">{configError}</p>
    {:else if configPreview}
      {#if !configPreview.validation.valid}
        <div class="rounded-md border p-3 space-y-1" style="border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);">
          {#each configPreview.validation.errors as err (err)}
            <div>{err}</div>
          {/each}
        </div>
      {/if}
      {#if configPreview.validation.warnings.length > 0}
        <div class="rounded-md border p-3 space-y-1" style="border-color: var(--warn-border); background-color: var(--warn-bg); color: var(--warn);">
          {#each configPreview.validation.warnings as warn (warn)}
            <div>{warn}</div>
          {/each}
        </div>
      {/if}

      <div class="sm:hidden space-y-2">
        {#each configPreview.fields as field (field.key)}
          <div class="rounded-md border p-2.5 space-y-1">
            <div class="flex flex-wrap items-center justify-between gap-1.5">
              <span class="mono-tabular font-medium wrap-anywhere">{field.key}</span>
              <span class="rounded border px-1.5 py-0.5 text-[10px] uppercase tracking-wide whitespace-nowrap shrink-0" style="background-color: var(--surface-elevated); color: var(--muted);">
                {field.source.replace('_', ' ')}
              </span>
            </div>
            <div class="mono-tabular wrap-anywhere">
              {typeof field.value === 'object' && field.value !== null
                ? JSON.stringify(field.value)
                : String(field.value ?? '—')}
            </div>
            {#if field.note}
              <div class="text-[11px] font-sans wrap-anywhere" style="color: var(--muted);">{field.note}</div>
            {/if}
          </div>
        {/each}
      </div>

      <div class="hidden sm:block table-scroll-region rounded-md border">
        <table class="w-full text-left border-collapse text-xs">
          <thead>
            <tr class="border-b" style="background-color: var(--surface-elevated);">
              <th class="px-3 py-2 font-medium">Setting</th>
              <th class="px-3 py-2 font-medium">Effective Value</th>
              <th class="px-3 py-2 font-medium">Origin</th>
            </tr>
          </thead>
          <tbody>
            {#each configPreview.fields as field (field.key)}
              <tr class="table-row border-b last:border-b-0">
                <td class="px-3 py-2 mono-tabular font-medium wrap-anywhere">{field.key}</td>
                <td class="px-3 py-2 mono-tabular wrap-anywhere">
                  {typeof field.value === 'object' && field.value !== null
                    ? JSON.stringify(field.value)
                    : String(field.value ?? '—')}
                  {#if field.note}
                    <div class="text-[11px] font-sans wrap-anywhere" style="color: var(--muted);">{field.note}</div>
                  {/if}
                </td>
                <td class="px-3 py-2 whitespace-nowrap">
                  <span class="rounded border px-1.5 py-0.5 text-[10px] uppercase tracking-wide whitespace-nowrap" style="background-color: var(--surface-elevated); color: var(--muted);">
                    {field.source.replace('_', ' ')}
                  </span>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </div>
</dialog>
