<script lang="ts">
  import { onMount } from 'svelte';
  import ActionMenu, { type ActionMenuItem } from './ActionMenu.svelte';
  import SlideDrawer from './SlideDrawer.svelte';
  import {
    formatBytes,
    formatCount,
    formatUptime,
    getProjectRuntimeServices,
    inspectProjectService,
    isAbortError,
    previewProjectEffectiveConfig,
    runProjectServiceAction,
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
  let onlineCount = $derived(
    snapshot ? snapshot.services.filter((s) => s.state === 'running').length : 0,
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

  function stateTextStyle(st: ServiceReconcileState): string {
    return `color: ${stateDotColor(st)};`;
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

  function shortImageLabel(image: string | null): string {
    if (!image) return '—';
    const parts = image.split('/');
    return parts[parts.length - 1] || image;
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

  function serviceKindLabel(svc: ProjectRuntimeService): string {
    if (svc.is_redis) return 'Cache';
    if (svc.is_primary) return 'Primary';
    if (!svc.required) return 'Optional';
    return 'Service';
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
      const snap = await getProjectRuntimeServices(project.slug, true, ctrl.signal);
      if (ctrl.signal.aborted) return;
      snapshot = snap;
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
    const _slug = project.slug;
    if (_slug) {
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
        Isolated per-service controls (<span class="mono-tabular">--no-deps</span>) across Compose,
        <span class="mono-tabular">rustops.toml</span>, and managed sidecars.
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
    <!-- Railway-style Dot-Grid Service Canvas -->
    <div class="rw-canvas p-4 sm:p-6 space-y-4">
      <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
        <div class="flex flex-wrap items-center gap-2 min-w-0">
          <span
            class="inline-flex items-center gap-1.5 rounded-md border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap"
            style="background-color: var(--surface); border-color: var(--border); color: var(--text);"
          >
            <span
              class="h-1.5 w-1.5 rounded-full shrink-0"
              style={`background-color: ${onlineCount > 0 ? 'var(--ok)' : 'var(--muted)'};`}
              aria-hidden="true"
            ></span>
            {project.branch || 'runtime'}
          </span>
          <span class="text-[11px]" style="color: var(--muted);">
            Select a service tile to inspect mounts, metrics, and actions
          </span>
        </div>

        <span class="text-[11px] mono-tabular whitespace-nowrap" style="color: var(--muted);">
          {formatCount(onlineCount)}/{formatCount(snapshot.services.length)} online
        </span>
      </div>

      <div class="rw-grid">
        {#each visibleServices as svc (serviceKey(svc))}
          {@const key = serviceKey(svc)}
          {@const isSelected = selectedServiceKey === key}
          {@const pct = memPercent(svc)}
          {@const hasAttention = Boolean(svc.last_failure_reason || svc.drift_reasons.length > 0 || svc.oom_killed)}

          <article
            class="rw-tile p-4 flex flex-col justify-between gap-4 min-w-0"
            data-selected={isSelected ? 'true' : 'false'}
          >
            <!-- Tile Header: Icon + Name + Short Image + Overflow Menu -->
            <div class="flex items-start justify-between gap-2 min-w-0">
              <button
                type="button"
                class="flex items-center gap-3 min-w-0 flex-1 text-left"
                onclick={() => selectTile(svc)}
              >
                <span
                  class="h-9 w-9 rounded-lg border inline-flex items-center justify-center shrink-0"
                  style={svc.is_primary
                    ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--accent);'
                    : svc.is_redis
                      ? 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);'
                      : 'background-color: var(--surface-elevated); border-color: var(--border); color: var(--muted);'}
                  aria-hidden="true"
                >
                  {#if svc.is_redis}
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                      <ellipse cx="12" cy="5" rx="9" ry="3" />
                      <path d="M3 5v14a9 3 0 0 0 18 0V5" />
                      <path d="M3 12a9 3 0 0 0 18 0" />
                    </svg>
                  {:else if svc.is_primary}
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                      <rect x="3" y="4" width="18" height="16" rx="3" />
                      <path d="M8 10l2.5 2-2.5 2" />
                      <path d="M13 14h3" />
                    </svg>
                  {:else}
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                      <circle cx="12" cy="12" r="3" />
                      <path d="M12 2v3m0 14v3M4.93 4.93l2.12 2.12m9.9 9.9 2.12 2.12M2 12h3m14 0h3M4.93 19.07l2.12-2.12m9.9-9.9 2.12-2.12" />
                    </svg>
                  {/if}
                </span>

                <div class="min-w-0 flex-1">
                  <div
                    class="text-sm font-semibold mono-tabular truncate"
                    title={svc.service_name}
                  >
                    {svc.service_name}
                  </div>
                  <div
                    class="text-[11px] mono-tabular truncate"
                    style="color: var(--muted);"
                    title={svc.image ?? undefined}
                  >
                    {shortImageLabel(svc.image)}
                  </div>
                </div>
              </button>

              <ActionMenu
                label={`Actions for ${svc.service_name}`}
                items={buildTileMenu(svc)}
                disabled={busyKey !== null}
                compact
              />
            </div>

            <!-- Tile Metadata & Railway Status Footer -->
            <button
              type="button"
              class="text-left space-y-2.5 min-w-0 w-full"
              onclick={() => selectTile(svc)}
            >
              <div
                class="flex flex-wrap items-center gap-1.5 text-[11px] mono-tabular min-w-0"
                style="color: var(--muted);"
              >
                {#if svc.ports.length > 0 && svc.ports[0].host_port}
                  <span
                    class="rounded px-1.5 py-0.5 border whitespace-nowrap shrink-0"
                    style="background-color: var(--bg); border-color: var(--border);"
                  >
                    :{svc.ports[0].host_port}
                  </span>
                {:else}
                  <span
                    class="rounded px-1.5 py-0.5 border whitespace-nowrap shrink-0"
                    style="background-color: var(--bg); border-color: var(--border);"
                  >
                    {serviceKindLabel(svc)}
                  </span>
                {/if}

                {#if svc.depends_on.length > 0}
                  <span class="truncate max-w-[11rem]" title={`Depends on: ${svc.depends_on.join(', ')}`}>
                    → {svc.depends_on.join(', ')}
                  </span>
                {:else if svc.volumes.length > 0}
                  <span class="whitespace-nowrap">
                    {formatCount(svc.volumes.length)} {svc.volumes.length === 1 ? 'vol' : 'vols'}
                  </span>
                {/if}

                {#if hasAttention}
                  <span
                    class="rounded px-1.5 py-0.5 text-[10px] font-sans font-medium whitespace-nowrap shrink-0"
                    style="background-color: var(--warn-bg); color: var(--warn);"
                  >
                    {svc.oom_killed ? 'OOM' : 'Attention'}
                  </span>
                {/if}
              </div>

              <div
                class="pt-3 border-t flex items-center justify-between gap-2 text-xs min-w-0"
                style="border-color: var(--border-subtle);"
              >
                <span
                  class="inline-flex items-center gap-1.5 font-medium capitalize min-w-0 truncate"
                  style={stateTextStyle(svc.state)}
                >
                  <span
                    class="h-2 w-2 rounded-full shrink-0"
                    style={`background-color: ${stateDotColor(svc.state)};`}
                    aria-hidden="true"
                  ></span>
                  <span class="shrink-0">{svc.state === 'running' ? 'Online' : svc.state}</span>
                  <span class="font-normal mono-tabular truncate" style="color: var(--muted);">
                    · {formatUptime(svc.uptime_secs)}
                  </span>
                </span>

                <span
                  class="text-[11px] mono-tabular whitespace-nowrap shrink-0"
                  style={pct !== null && pct >= 85 ? 'color: var(--err);' : 'color: var(--muted);'}
                >
                  {svc.stats.memory_bytes !== null ? formatBytes(svc.stats.memory_bytes) : '—'}
                </span>
              </div>
            </button>
          </article>
        {/each}
      </div>

      {#if totalPages > 1}
        <div
          class="flex flex-wrap items-center justify-between gap-2 text-xs pt-2 border-t"
          style="border-color: var(--border-subtle); color: var(--muted);"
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
    </div>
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

      {#if activeService.ports.length > 0}
        <div
          class="rounded-xl border p-3.5 space-y-2"
          style="background-color: var(--bg); border-color: var(--border);"
        >
          <div class="text-[11px] font-medium" style="color: var(--muted);">Published Ports</div>
          <div class="space-y-1">
            {#each activeService.ports as p (`${p.host_port ?? 'int'}:${p.container_port}/${p.protocol}`)}
              <div class="mono-tabular wrap-anywhere">
                {p.host_port
                  ? `${p.host_ip ?? '127.0.0.1'}:${p.host_port} → ${p.container_port}/${p.protocol}`
                  : `${p.container_port}/${p.protocol}`}
              </div>
            {/each}
          </div>
        </div>
      {/if}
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
