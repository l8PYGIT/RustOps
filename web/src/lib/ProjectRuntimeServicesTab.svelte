<script lang="ts">
  import { onMount } from 'svelte';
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
  let viewState = $state<ViewState>('loading');
  let snapshot = $state<ProjectRuntimeSnapshot | null>(null);
  let errorMessage = $state<string | null>(null);
  let busyKey = $state<string | null>(null);
  let refreshing = $state(false);
  let loadController: AbortController | null = null;
  const PAGE_SIZE = 50;
  let currentPage = $state(1);

  let totalPages = $derived(
    snapshot ? Math.max(1, Math.ceil(snapshot.services.length / PAGE_SIZE)) : 1,
  );
  let visibleServices = $derived(
    snapshot
      ? snapshot.services.slice((currentPage - 1) * PAGE_SIZE, currentPage * PAGE_SIZE)
      : [],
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
        return 'Repo managed';
      case 'rustops_managed':
        return 'RustOps managed';
      case 'ui_managed':
        return 'UI managed';
      case 'external':
        return 'External';
    }
  }

  function stateBadgeStyle(st: ServiceReconcileState): string {
    switch (st) {
      case 'running':
        return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
      case 'degraded':
      case 'drift':
      case 'starting':
      case 'restarting':
      case 'orphaned':
        return 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);';
      case 'missing':
      case 'failed':
        return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
      default:
        return 'background-color: var(--surface-elevated); border-color: var(--border); color: var(--muted);';
    }
  }

  function shortDigest(digest: string | null): string {
    if (!digest) return '—';
    const clean = digest.replace(/^sha256:/, '');
    return `sha256:${clean.slice(0, 12)}`;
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
      currentPage = 1;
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
    <div class="space-y-0.5">
      <h2 class="text-sm font-semibold">Runtime Services</h2>
      <p class="text-xs" style="color: var(--muted);">
        Reconciled from repository Compose, <span class="mono-tabular">rustops.toml</span>, UI
        components, managed infrastructure, and live Docker containers. Service actions run isolated
        (<span class="mono-tabular">--no-deps</span>) without restarting siblings.
      </p>
    </div>

    <div class="flex items-center gap-2">
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
        onclick={openConfigPreview}
      >
        Effective Config &amp; Drift
      </button>
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-60"
        disabled={refreshing || viewState === 'loading'}
        onclick={() => loadServices(true)}
      >
        {refreshing ? 'Refreshing…' : 'Refresh'}
      </button>
    </div>
  </div>

  {#if viewState === 'loading'}
    <div class="panel-card p-6 text-xs" style="color: var(--muted);">
      Inspecting live Docker containers and Compose services…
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
    <div class="panel-card p-8 text-center space-y-2">
      <h3 class="text-sm font-medium">No runtime services discovered</h3>
      <p class="text-xs" style="color: var(--muted);">
        Deploy this project or configure Compose / multi-part components to manage individual services here.
      </p>
    </div>
  {:else}
    <div class="space-y-3">
      {#each visibleServices as svc (svc.service_name + ':' + (svc.container_id ?? 'missing'))}
        <article class="panel-card p-4 space-y-3">
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="space-y-1 min-w-0 flex-1">
              <div class="flex flex-wrap items-center gap-2">
                <span class="text-sm font-semibold mono-tabular wrap-anywhere">{svc.service_name}</span>
                <span
                  class="inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium capitalize whitespace-nowrap shrink-0"
                  style={stateBadgeStyle(svc.state)}
                >
                  {svc.state}
                </span>
                <span
                  class="rounded border px-1.5 py-0.5 text-[10px] font-medium whitespace-nowrap shrink-0"
                  style="background-color: var(--surface-elevated); color: var(--muted);"
                >
                  {originLabel(svc.origin)}
                </span>
                {#if svc.is_primary}
                  <span
                    class="rounded border px-1.5 py-0.5 text-[10px] font-medium whitespace-nowrap shrink-0"
                    style="background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--accent);"
                  >
                    Primary
                  </span>
                {/if}
                {#if svc.is_redis}
                  <span
                    class="rounded border px-1.5 py-0.5 text-[10px] font-medium whitespace-nowrap shrink-0"
                    style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
                  >
                    Redis / Cache
                  </span>
                {/if}
                {#if !svc.required}
                  <span
                    class="rounded border px-1.5 py-0.5 text-[10px] whitespace-nowrap shrink-0"
                    style="color: var(--muted);"
                  >
                    Optional
                  </span>
                {/if}
                {#if svc.health_status}
                  <span
                    class="rounded border px-1.5 py-0.5 text-[10px] mono-tabular wrap-anywhere"
                    style="color: var(--muted);"
                  >
                    health: {svc.health_status}
                  </span>
                {/if}
              </div>

              <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs min-w-0" style="color: var(--muted);">
                <span class="min-w-0 wrap-anywhere">
                  Container:
                  <span class="mono-tabular wrap-anywhere" style="color: var(--text);">
                    {svc.container_name ?? 'missing'}
                  </span>
                  {#if svc.container_id}
                    <span class="mono-tabular wrap-anywhere">({svc.container_id})</span>
                  {/if}
                </span>
                <span class="min-w-0 wrap-anywhere">
                  Image:
                  <span class="mono-tabular wrap-anywhere" style="color: var(--text);">
                    {svc.image ?? '—'}
                  </span>
                </span>
                <span class="min-w-0 wrap-anywhere" title={svc.image_digest ?? undefined}>
                  Digest: <span class="mono-tabular">{shortDigest(svc.image_digest)}</span>
                </span>
                {#if svc.active_release}
                  <span class="min-w-0 wrap-anywhere">Release: <span class="mono-tabular wrap-anywhere">{svc.active_release}</span></span>
                {/if}
              </div>
            </div>

            <!-- Independent per-service lifecycle controls -->
            <div class="flex flex-wrap items-center gap-1.5">
              {#if svc.state === 'stopped' || svc.state === 'missing' || svc.state === 'failed'}
                <button
                  type="button"
                  class="btn-primary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                  disabled={busyKey !== null}
                  onclick={() => handleAction(svc, 'start')}
                >
                  {busyKey === `${svc.service_name}:start` ? 'Starting…' : 'Start'}
                </button>
              {:else}
                <button
                  type="button"
                  class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                  disabled={busyKey !== null}
                  onclick={() => handleAction(svc, 'restart')}
                >
                  {busyKey === `${svc.service_name}:restart` ? 'Restarting…' : 'Restart'}
                </button>
                <button
                  type="button"
                  class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                  style="border-color: var(--err-border); color: var(--err);"
                  disabled={busyKey !== null}
                  onclick={() => handleAction(svc, 'stop')}
                >
                  {busyKey === `${svc.service_name}:stop` ? 'Stopping…' : 'Stop'}
                </button>
              {/if}

              {#if svc.origin !== 'rustops_managed'}
                <button
                  type="button"
                  class="btn-secondary rounded px-2 py-1 text-xs font-medium disabled:opacity-60"
                  disabled={busyKey !== null}
                  onclick={() => handleAction(svc, 'recreate')}
                >
                  {busyKey === `${svc.service_name}:recreate` ? 'Recreating…' : 'Recreate'}
                </button>
                <button
                  type="button"
                  class="btn-secondary rounded px-2 py-1 text-xs font-medium disabled:opacity-60"
                  disabled={busyKey !== null}
                  onclick={() => handleAction(svc, 'pull')}
                >
                  {busyKey === `${svc.service_name}:pull` ? 'Pulling…' : 'Pull'}
                </button>
                <button
                  type="button"
                  class="btn-secondary rounded px-2 py-1 text-xs font-medium disabled:opacity-60"
                  disabled={busyKey !== null}
                  onclick={() => handleAction(svc, 'rebuild')}
                >
                  {busyKey === `${svc.service_name}:rebuild` ? 'Rebuilding…' : 'Rebuild'}
                </button>
              {/if}

              <button
                type="button"
                class="btn-secondary rounded px-2 py-1 text-xs font-medium"
                onclick={() => onOpenLogsForService?.(svc.service_name)}
              >
                Logs
              </button>
              <button
                type="button"
                class="btn-secondary rounded px-2 py-1 text-xs font-medium disabled:opacity-50"
                disabled={!svc.container_id}
                onclick={() => openInspect(svc)}
              >
                Inspect
              </button>
              <button
                type="button"
                class="btn-secondary rounded px-2 py-1 text-xs font-medium"
                onclick={() => openMetrics(svc)}
              >
                Metrics
              </button>
            </div>
          </div>

          <!-- Telemetry & runtime details strip -->
          <div class="grid grid-cols-2 sm:grid-cols-4 lg:grid-cols-6 gap-2.5 text-xs pt-2 border-t">
            <div>
              <div class="text-[10px] uppercase tracking-wider" style="color: var(--muted);">Uptime</div>
              <div class="mono-tabular font-medium">{formatUptime(svc.uptime_secs)}</div>
            </div>
            <div>
              <div class="text-[10px] uppercase tracking-wider" style="color: var(--muted);">CPU</div>
              <div class="mono-tabular font-medium">
                {svc.stats.cpu_percent !== null ? `${svc.stats.cpu_percent.toFixed(1)}%` : '—'}
              </div>
            </div>
            <div>
              <div class="text-[10px] uppercase tracking-wider" style="color: var(--muted);">Memory</div>
              <div class="mono-tabular font-medium">
                {svc.stats.memory_bytes !== null ? formatBytes(svc.stats.memory_bytes) : '—'}
              </div>
            </div>
            <div>
              <div class="text-[10px] uppercase tracking-wider" style="color: var(--muted);">Net I/O</div>
              <div class="mono-tabular font-medium">
                {svc.stats.net_rx_bytes !== null
                  ? `${formatBytes(svc.stats.net_rx_bytes)} / ${formatBytes(svc.stats.net_tx_bytes ?? 0)}`
                  : '—'}
              </div>
            </div>
            <div>
              <div class="text-[10px] uppercase tracking-wider" style="color: var(--muted);">Disk I/O</div>
              <div class="mono-tabular font-medium">
                {svc.stats.block_read_bytes !== null
                  ? `${formatBytes(svc.stats.block_read_bytes)} / ${formatBytes(svc.stats.block_write_bytes ?? 0)}`
                  : '—'}
              </div>
            </div>
            <div>
              <div class="text-[10px] uppercase tracking-wider" style="color: var(--muted);">
                Restarts / Exit
              </div>
              <div class="mono-tabular font-medium">
                {formatCount(svc.restart_count)} / {svc.last_exit_code ?? '—'}
                {#if svc.oom_killed}
                  <span style="color: var(--err);"> OOM</span>
                {/if}
              </div>
            </div>
          </div>

          <!-- Networks, Ports, Volumes, Dependencies -->
          <div class="flex flex-wrap gap-x-5 gap-y-1.5 text-[11px] min-w-0" style="color: var(--muted);">
            {#if svc.networks.length > 0}
              <span class="min-w-0 wrap-anywhere">
                Networks: <span class="mono-tabular wrap-anywhere" style="color: var(--text);">{svc.networks.join(', ')}</span>
              </span>
            {/if}
            {#if svc.ports.length > 0}
              <span class="min-w-0 wrap-anywhere">
                Ports:
                <span class="mono-tabular wrap-anywhere" style="color: var(--text);">
                  {svc.ports
                    .map((p) =>
                      p.host_port
                        ? `${p.host_ip ?? '127.0.0.1'}:${p.host_port}->${p.container_port}/${p.protocol}`
                        : `${p.container_port}/${p.protocol}`,
                    )
                    .join(', ')}
                </span>
              </span>
            {/if}
            {#if svc.volumes.length > 0}
              <span class="min-w-0 wrap-anywhere">
                Volumes:
                <span class="mono-tabular wrap-anywhere" style="color: var(--text);">
                  {svc.volumes
                    .map((v) => `${v.source}:${v.destination}${v.read_only ? ':ro' : ''}`)
                    .join(', ')}
                </span>
              </span>
            {/if}
            {#if svc.depends_on.length > 0}
              <span class="min-w-0 wrap-anywhere">
                Depends on:
                <span class="mono-tabular wrap-anywhere" style="color: var(--text);">{svc.depends_on.join(', ')}</span>
              </span>
            {/if}
          </div>

          {#if svc.last_failure_reason || svc.drift_reasons.length > 0}
            <div
              class="rounded-md border px-3 py-2 text-xs space-y-1 wrap-anywhere"
              style="border-color: var(--warn-border); background-color: var(--warn-bg);"
            >
              {#if svc.last_failure_reason}
                <div class="wrap-anywhere" style="color: var(--warn);">Last failure: {svc.last_failure_reason}</div>
              {/if}
              {#each svc.drift_reasons as reason (reason)}
                <div class="wrap-anywhere" style="color: var(--warn);">Drift: {reason}</div>
              {/each}
            </div>
          {/if}
        </article>
      {/each}

      {#if totalPages > 1}
        <div class="flex flex-wrap items-center justify-between gap-2 text-xs pt-1" style="color: var(--muted);">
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
