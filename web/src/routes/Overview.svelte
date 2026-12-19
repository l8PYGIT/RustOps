<script lang="ts">
  import { onMount } from 'svelte';
  import ActionMenu from '../lib/ActionMenu.svelte';
  import {
    ApiClientError,
    applySystemUpdate,
    checkForUpdates,
    checkHealth,
    closeAllEventStreams,
    formatBytes,
    formatPercent,
    formatTimestamp,
    formatUptime,
    getSystemInfo,
    isAbortError,
    optimizeSystem,
    runSystemCheck,
    type HostInfoSnapshot,
    type SseSubscribe,
    type SystemInfoResponse,
    type SystemOptimizeResponse,
    type UpdateCheckResponse,
  } from '../lib/api';

  interface Props {
    onNavigate: (
      route:
        | 'overview'
        | 'projects'
        | 'credentials'
        | 'discovery'
        | 'services'
        | 'deployments'
        | 'backups'
        | 'domains'
        | 'jobs'
        | 'audit',
    ) => void;
    subscribeSse: SseSubscribe;
    updateInfo?: UpdateCheckResponse | null;
    onUpdateInfo?: (next: UpdateCheckResponse) => void;
  }

  let { onNavigate, subscribeSse, updateInfo = null, onUpdateInfo }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  let viewState = $state<ViewState>('loading');
  let info = $state<SystemInfoResponse | null>(null);
  let errorMessage = $state<string | null>(null);

  let checking = $state(false);
  let checkMessage = $state<{ kind: 'ok' | 'err'; text: string; jobId?: string } | null>(null);

  let optimizing = $state(false);
  let optDropCaches = $state(true);
  let optClearSwap = $state(true);
  let optVacuumJournal = $state(true);
  let optPruneDockerCache = $state(false);
  let optPruneUnusedImages = $state(false);
  let confirmUnusedImages = $state(false);
  let optSwapMb = $state<string>('');
  let optSwappiness = $state<string>('');
  let confirmSwapChange = $state(false);
  let optimizeResult = $state<SystemOptimizeResponse | null>(null);
  let optimizeError = $state<string | null>(null);

  let localUpdateInfo = $state<UpdateCheckResponse | null>(null);
  let effectiveUpdate = $derived(localUpdateInfo ?? updateInfo);
  let checkingUpdates = $state(false);
  let confirmUpdate = $state(false);
  let applyingUpdate = $state(false);
  let updateFeedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  async function handleCheckUpdates() {
    if (checkingUpdates) return;
    checkingUpdates = true;
    updateFeedback = null;
    confirmUpdate = false;
    try {
      const res = await checkForUpdates();
      localUpdateInfo = res;
      onUpdateInfo?.(res);
      updateFeedback = {
        kind: 'ok',
        text: res.update_available
          ? `New version ${res.latest_tag} is available (current: v${res.current_version}).`
          : `RustOps v${res.current_version} is up to date.`,
      };
    } catch (err) {
      updateFeedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to check for updates.',
      };
    } finally {
      checkingUpdates = false;
    }
  }

  async function waitForReconnectAndReload(targetTag: string) {
    const expectedVersion = targetTag.replace(/^v/i, '');
    let sawRestartGap = false;
    await new Promise((r) => setTimeout(r, 2500));
    for (let i = 0; i < 40; i += 1) {
      try {
        const res = await checkHealth();
        if (res.status === 'ok') {
          if (res.version === expectedVersion || (sawRestartGap && res.version)) {
            window.location.reload();
            return;
          }
        }
      } catch {
        sawRestartGap = true;
      }
      await new Promise((r) => setTimeout(r, 1500));
    }
    updateFeedback = {
      kind: 'err',
      text: `Update installed, but the server did not switch to ${targetTag} yet. Run: sudo systemctl restart rustops-agent.service rustops.service`,
    };
  }

  async function handleApplyUpdate() {
    if (!effectiveUpdate || applyingUpdate) return;
    applyingUpdate = true;
    confirmUpdate = false;
    updateFeedback = null;
    try {
      const res = await applySystemUpdate(effectiveUpdate.latest_tag);
      updateFeedback = {
        kind: 'ok',
        text: res.restarted
          ? `${res.message} Waiting for ${res.target_tag} to come online…`
          : res.message,
      };
      if (res.restarted) {
        closeAllEventStreams();
        void waitForReconnectAndReload(res.target_tag);
      }
    } catch (err) {
      updateFeedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Update failed.',
      };
    } finally {
      applyingUpdate = false;
    }
  }

  async function loadSystemInfo(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const data = await getSystemInfo(controller.signal);
      if (seq !== loadSeq) return;
      info = data;
      viewState = data.host === null && !data.agent.connected ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) {
        return;
      }
      errorMessage = err instanceof Error ? err.message : 'Failed to load system status.';
      viewState = 'error';
    }
  }

  async function handleQuickOptimize() {
    if (optimizing) return;
    if (optPruneUnusedImages && !confirmUnusedImages) {
      confirmUnusedImages = true;
      return;
    }
    optimizing = true;
    optimizeError = null;
    confirmSwapChange = false;
    confirmUnusedImages = false;
    try {
      const res = await optimizeSystem({
        drop_caches: optDropCaches,
        clear_swap: optClearSwap,
        vacuum_journal: optVacuumJournal,
        prune_docker_cache: optPruneDockerCache,
        prune_unused_images: optPruneUnusedImages,
      });
      optimizeResult = res;
      if (info) {
        info = {
          ...info,
          host: res.report.after,
          last_seen_at: new Date().toISOString(),
        };
      }
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) return;
      optimizeError = err instanceof Error ? err.message : 'System optimization failed.';
    } finally {
      optimizing = false;
    }
  }

  async function handleApplySwapAndVm() {
    if (optimizing) return;
    const swapVal = optSwapMb !== '' ? Number.parseInt(optSwapMb, 10) : null;
    const swappinessVal = optSwappiness !== '' ? Number.parseInt(optSwappiness, 10) : null;
    if (swapVal === null && swappinessVal === null) {
      optimizeError = 'Select a Swap File size or Swappiness value first.';
      return;
    }
    optimizing = true;
    optimizeError = null;
    confirmSwapChange = false;
    try {
      const res = await optimizeSystem({
        drop_caches: true,
        clear_swap: false,
        vacuum_journal: false,
        target_swap_mb: swapVal,
        swappiness: swappinessVal,
      });
      optimizeResult = res;
      optSwapMb = '';
      optSwappiness = '';
      if (info) {
        info = {
          ...info,
          host: res.report.after,
          last_seen_at: new Date().toISOString(),
        };
      }
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) return;
      optimizeError = err instanceof Error ? err.message : 'Failed to apply swap/VM settings.';
    } finally {
      optimizing = false;
    }
  }

  async function handleRunSystemCheck() {
    if (checking) return;
    checking = true;
    checkMessage = null;

    try {
      const res = await runSystemCheck();
      checkMessage = {
        kind: 'ok',
        text: `System check queued (job ${res.job_id}).`,
        jobId: res.job_id,
      };
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) {
        return;
      }
      checkMessage = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to enqueue system check.',
      };
    } finally {
      checking = false;
    }
  }

  onMount(() => {
    void loadSystemInfo();

    const unsubMetrics = subscribeSse('host.metrics', (rawData) => {
      try {
        const parsed = JSON.parse(rawData) as {
          host?: (Partial<HostInfoSnapshot> & { snapshot?: Partial<HostInfoSnapshot> }) | null;
          last_seen_at?: string | null;
        } & Partial<HostInfoSnapshot>;
        const rawHost = parsed.host ?? (typeof parsed.cpu_count === 'number' ? parsed : undefined);
        const candidate =
          rawHost && 'snapshot' in rawHost && rawHost.snapshot ? rawHost.snapshot : rawHost;
        if (
          info &&
          candidate &&
          typeof candidate.hostname === 'string' &&
          typeof candidate.cpu_count === 'number' &&
          typeof candidate.mem_total_bytes === 'number'
        ) {
          info = {
            ...info,
            host: candidate as HostInfoSnapshot,
            last_seen_at: parsed.last_seen_at ?? new Date().toISOString(),
          };
          viewState = 'synced';
        } else {
          void loadSystemInfo(true);
        }
      } catch {
        void loadSystemInfo(true);
      }
    });

    const unsubJobs = subscribeSse('job.updated', (rawData) => {
      try {
        const parsed = JSON.parse(rawData) as {
          kind?: string;
          state?: string;
          job?: { kind?: string; state?: string };
        };
        const kind = parsed.job?.kind ?? parsed.kind;
        const state = parsed.job?.state ?? parsed.state;
        if (kind === 'system.check' && state === 'succeeded') {
          void loadSystemInfo(true);
        }
      } catch {
        // Ignore malformed event payloads.
      }
    });

    return () => {
      activeController?.abort();
      unsubMetrics();
      unsubJobs();
    };
  });

  function memUsedBytes(host: HostInfoSnapshot): number {
    return Math.max(0, host.mem_total_bytes - host.mem_available_bytes);
  }
</script>

<section class="space-y-6" aria-labelledby="overview-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="overview-heading" class="text-xl font-semibold tracking-tight">System Overview</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Host telemetry, agent connectivity, and root policy posture.
      </p>
    </div>

    <div class="flex items-center gap-2">
      <button
        type="button"
        class="btn-primary h-8 rounded-md px-3.5 text-xs font-medium disabled:opacity-60 whitespace-nowrap"
        onclick={handleRunSystemCheck}
        disabled={checking}
      >
        {checking ? 'Starting check…' : 'Run System Check'}
      </button>
      <ActionMenu
        label="More overview actions"
        items={[
          {
            id: 'optimize',
            label: optimizing ? 'Optimizing…' : 'Optimize RAM & Swap',
            disabled: optimizing || !info?.agent.connected,
            onSelect: () => void handleQuickOptimize(),
          },
          {
            id: 'refresh',
            label: 'Refresh telemetry',
            dividerBefore: true,
            disabled: viewState === 'loading',
            onSelect: () => void loadSystemInfo(),
          },
        ]}
      />
    </div>
  </header>

  {#if checkMessage}
    <div
      role={checkMessage.kind === 'err' ? 'alert' : 'status'}
      class="rounded-md border px-4 py-3 text-sm flex flex-wrap items-center justify-between gap-3"
      style={checkMessage.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
        : 'background-color: var(--err-bg); border-color: var(--err-border);'}
    >
      <span class="tabular-nums">{checkMessage.text}</span>
      {#if checkMessage.jobId}
        <button
          type="button"
          class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
          onclick={() => onNavigate('jobs')}
        >
          View Jobs →
        </button>
      {/if}
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="grid grid-cols-1 md:grid-cols-2 gap-4" aria-busy="true" aria-label="Loading overview">
      {#each [1, 2, 3, 4] as item (item)}
        <div class="panel-card p-5 animate-pulse space-y-3">
          <div class="h-4 w-28 rounded" style="background-color: var(--surface-elevated);"></div>
          <div class="h-7 w-40 rounded" style="background-color: var(--surface-elevated);"></div>
          <div class="h-2 w-full rounded" style="background-color: var(--surface-elevated);"></div>
        </div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div
      role="alert"
      class="panel-card p-6 border"
      style="border-color: var(--err-border); background-color: var(--err-bg);"
    >
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load system overview</h2>
      <p class="mt-1 text-sm" style="color: var(--text);">{errorMessage}</p>
      <button
        type="button"
        class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium"
        onclick={() => loadSystemInfo()}
      >
        Retry
      </button>
    </div>
  {:else if info}
    <!-- Agent & Policy Status Row -->
    <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
      <div class="panel-card p-5 space-y-3">
        <div class="flex items-center justify-between gap-2">
          <h2 class="text-xs font-semibold uppercase tracking-wider" style="color: var(--muted);">
            Privileged Agent
          </h2>
          {#if info.agent.connected}
            <span
              class="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
              style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
            >
              <span class="h-1.5 w-1.5 rounded-full shrink-0" style="background-color: var(--ok);"></span>
              Agent Online
            </span>
          {:else}
            <span
              class="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
              style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
            >
              <span class="h-1.5 w-1.5 rounded-full shrink-0" style="background-color: var(--err);"></span>
              Agent Offline
            </span>
          {/if}
        </div>

        <dl class="grid grid-cols-2 gap-3 text-sm pt-1">
          <div>
            <dt class="text-xs" style="color: var(--muted);">Version</dt>
            <dd class="mono-tabular mt-0.5 font-medium">{info.agent.version ?? '—'}</dd>
          </div>
          <div>
            <dt class="text-xs" style="color: var(--muted);">Uptime</dt>
            <dd class="mono-tabular mt-0.5 font-medium">{formatUptime(info.agent.uptime_secs)}</dd>
          </div>
          <div class="col-span-2">
            <dt class="text-xs" style="color: var(--muted);">Last Snapshot</dt>
            <dd class="mono-tabular mt-0.5 text-xs">{formatTimestamp(info.last_seen_at)}</dd>
          </div>
        </dl>

        {#if !info.agent.connected && info.agent.error}
          <p
            class="rounded border px-3 py-2 text-xs"
            style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
          >
            {info.agent.error}
          </p>
        {/if}
      </div>

      <div class="panel-card p-5 space-y-3">
        <div class="flex items-center justify-between gap-2">
          <h2 class="text-xs font-semibold uppercase tracking-wider" style="color: var(--muted);">
            Security Policy
          </h2>
          {#if info.policy}
            {#if info.policy.strict_deny_mode}
              <span
                class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
                style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
              >
                Strict Deny
              </span>
            {:else}
              <span
                class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
                style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
              >
                Policy-Bounded
              </span>
            {/if}
          {:else}
            <span
              class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
              style="background-color: var(--surface-elevated); color: var(--muted);"
            >
              Unavailable
            </span>
          {/if}
        </div>

        {#if info.policy}
          <dl class="grid grid-cols-2 gap-3 text-sm pt-1">
            <div>
              <dt class="text-xs" style="color: var(--muted);">Allowed Systemd Patterns</dt>
              <dd class="tabular-nums mt-0.5 font-medium">{info.policy.allow_systemd_count}</dd>
            </div>
            <div>
              <dt class="text-xs" style="color: var(--muted);">On-Host Build</dt>
              <dd class="mt-0.5 font-medium">
                {info.policy.build_enabled_on_host ? 'Enabled' : 'Disabled'}
              </dd>
            </div>
            <div class="col-span-2">
              <dt class="text-xs" style="color: var(--muted);">Loaded From</dt>
              <dd class="mono-tabular mt-0.5 text-xs wrap-anywhere">{info.policy.loaded_from}</dd>
            </div>
          </dl>
        {:else}
          <p class="text-sm" style="color: var(--muted);">
            Connect <code class="mono-tabular text-xs">rustops-agent</code> to inspect active host policy boundaries.
          </p>
        {/if}
      </div>
    </div>

    {#if viewState === 'empty' || !info.host}
      <div class="panel-card p-8 text-center space-y-3">
        <h2 class="text-base font-medium">No host metrics recorded yet</h2>
        <p class="text-sm max-w-md mx-auto" style="color: var(--muted);">
          Start <code class="mono-tabular text-xs">rustops-agent</code> and run a system check to capture the initial host snapshot.
        </p>
        <div class="pt-1 flex justify-center gap-2">
          <button
            type="button"
            class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium"
            onclick={handleRunSystemCheck}
            disabled={checking}
          >
            {checking ? 'Starting check…' : 'Run System Check'}
          </button>
          <button
            type="button"
            class="btn-secondary rounded-md px-3.5 py-2 text-xs font-medium"
            onclick={() => loadSystemInfo()}
          >
            Retry
          </button>
        </div>
      </div>
    {:else}
      {@const host = info.host}
      {@const memUsed = memUsedBytes(host)}
      {@const memPct = formatPercent(memUsed, host.mem_total_bytes)}
      {@const swapPct = formatPercent(host.swap_used_bytes, host.swap_total_bytes)}
      {@const diskPct = formatPercent(host.disk_root_used_bytes, host.disk_root_total_bytes)}

      <!-- Host Identity Banner -->
      <div class="panel-card px-5 py-3.5 flex flex-wrap items-center gap-x-6 gap-y-2 text-xs">
        <div class="min-w-0">
          <span style="color: var(--muted);">Host:</span>
          <span class="mono-tabular font-medium ml-1 wrap-anywhere">{host.hostname}</span>
        </div>
        <div class="min-w-0">
          <span style="color: var(--muted);">OS:</span>
          <span class="font-medium ml-1 wrap-anywhere">{host.os_pretty}</span>
        </div>
        <div class="min-w-0">
          <span style="color: var(--muted);">Kernel:</span>
          <span class="mono-tabular font-medium ml-1 wrap-anywhere">{host.kernel}</span>
        </div>
        <div class="min-w-0">
          <span style="color: var(--muted);">Arch:</span>
          <span class="mono-tabular font-medium ml-1">{host.arch}</span>
        </div>
      </div>

      <!-- CPU / RAM / Swap / Disk Metric Cards -->
      <div class="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-4 gap-4">
        <div class="panel-card p-5 space-y-2">
          <div class="text-xs font-medium" style="color: var(--muted);">Host CPU</div>
          <div class="text-2xl font-semibold tabular-nums">
            {host.cpu_count} {host.cpu_count === 1 ? 'vCPU' : 'vCPUs'}
          </div>
          <div class="text-xs mono-tabular" style="color: var(--muted);">
            Architecture: {host.arch}
          </div>
        </div>

        <div class="panel-card p-5 space-y-2.5">
          <div class="flex items-center justify-between text-xs">
            <span class="font-medium" style="color: var(--muted);">Memory (RAM)</span>
            <span class="tabular-nums font-semibold">{memPct}%</span>
          </div>
          <div class="text-xl font-semibold tabular-nums">
            {formatBytes(memUsed)}
            <span class="text-xs font-normal" style="color: var(--muted);">
              / {formatBytes(host.mem_total_bytes)}
            </span>
          </div>
          <div class="h-1.5 w-full rounded-full overflow-hidden" style="background-color: var(--surface-elevated);">
            <div
              class="h-full w-full rounded-full meter-fill"
              style={`transform: scaleX(${memPct / 100}); background-color: ${memPct >= 90 ? 'var(--err)' : memPct >= 75 ? 'var(--warn)' : 'var(--accent)'};`}
            ></div>
          </div>
          <div class="text-xs tabular-nums" style="color: var(--muted);">
            {formatBytes(host.mem_available_bytes)} available
          </div>
        </div>

        <div class="panel-card p-5 space-y-2.5">
          <div class="flex items-center justify-between text-xs">
            <span class="font-medium" style="color: var(--muted);">Swap</span>
            <span class="tabular-nums font-semibold">
              {host.swap_total_bytes > 0 ? `${swapPct}%` : '—'}
            </span>
          </div>
          {#if host.swap_total_bytes > 0}
            <div class="text-xl font-semibold tabular-nums">
              {formatBytes(host.swap_used_bytes)}
              <span class="text-xs font-normal" style="color: var(--muted);">
                / {formatBytes(host.swap_total_bytes)}
              </span>
            </div>
            <div class="h-1.5 w-full rounded-full overflow-hidden" style="background-color: var(--surface-elevated);">
              <div
                class="h-full w-full rounded-full meter-fill"
                style={`transform: scaleX(${swapPct / 100}); background-color: ${swapPct >= 80 ? 'var(--warn)' : 'var(--accent)'};`}
              ></div>
            </div>
          {:else}
            <div class="text-xl font-semibold tabular-nums">0 B</div>
            <div class="text-xs" style="color: var(--muted);">No swap configured</div>
          {/if}
        </div>

        <div class="panel-card p-5 space-y-2.5">
          <div class="flex items-center justify-between text-xs">
            <span class="font-medium" style="color: var(--muted);">Root Disk (/)</span>
            <span class="tabular-nums font-semibold">{diskPct}%</span>
          </div>
          <div class="text-xl font-semibold tabular-nums">
            {formatBytes(host.disk_root_used_bytes)}
            <span class="text-xs font-normal" style="color: var(--muted);">
              / {formatBytes(host.disk_root_total_bytes)}
            </span>
          </div>
          <div class="h-1.5 w-full rounded-full overflow-hidden" style="background-color: var(--surface-elevated);">
            <div
              class="h-full w-full rounded-full meter-fill"
              style={`transform: scaleX(${diskPct / 100}); background-color: ${diskPct >= 90 ? 'var(--err)' : diskPct >= 80 ? 'var(--warn)' : 'var(--accent)'};`}
            ></div>
          </div>
          <div class="text-xs tabular-nums" style="color: var(--muted);">
            {formatBytes(Math.max(0, host.disk_root_total_bytes - host.disk_root_used_bytes))} free
          </div>
        </div>
      </div>

      <!-- System Optimizer Card -->
      <div class="panel-card p-5 space-y-4">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 class="text-sm font-semibold">System Optimizer (RAM, Swap, Journal &amp; Docker)</h2>
            <p class="text-xs mt-0.5" style="color: var(--muted);">
              Reclaim Linux page caches, safely drain swap into RAM (OOM-guarded), prune unneeded Docker cache/images (volumes &amp; databases untouched), or tune <code class="mono-tabular">/swapfile</code>.
            </p>
          </div>
          <div class="flex items-center gap-2">
            {#if confirmUnusedImages}
              <button
                type="button"
                class="btn-primary rounded-md px-3.5 py-1.5 text-xs font-medium disabled:opacity-60"
                onclick={handleQuickOptimize}
                disabled={optimizing}
              >
                {optimizing ? 'Cleaning…' : 'Confirm Prune'}
              </button>
              <button
                type="button"
                class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium"
                onclick={() => (confirmUnusedImages = false)}
                disabled={optimizing}
              >
                Cancel
              </button>
            {:else}
              <button
                type="button"
                class="btn-primary rounded-md px-3.5 py-1.5 text-xs font-medium disabled:opacity-60"
                onclick={handleQuickOptimize}
                disabled={optimizing || !info.agent.connected || (!optDropCaches && !optClearSwap && !optVacuumJournal && !optPruneDockerCache && !optPruneUnusedImages)}
              >
                {optimizing ? 'Optimizing…' : 'Optimize Now'}
              </button>
            {/if}
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-x-5 gap-y-2.5 text-xs">
          <label class="inline-flex items-center gap-2 cursor-pointer">
            <input type="checkbox" bind:checked={optDropCaches} />
            <span>Reclaim RAM page cache</span>
          </label>
          <label class="inline-flex items-center gap-2 cursor-pointer">
            <input type="checkbox" bind:checked={optClearSwap} />
            <span>Flush Swap to RAM (OOM-safe)</span>
          </label>
          <label class="inline-flex items-center gap-2 cursor-pointer">
            <input type="checkbox" bind:checked={optVacuumJournal} />
            <span>Trim Journal logs (100 MiB cap)</span>
            <span
              class="inline-flex items-center rounded-full border px-2 py-0.5 text-[10px] font-medium whitespace-nowrap"
              style="background-color: var(--surface-elevated); color: var(--muted);"
            >
              Logs
            </span>
          </label>
          <label class="inline-flex items-center gap-2 cursor-pointer">
            <input type="checkbox" bind:checked={optPruneDockerCache} />
            <span>Prune Docker build cache &amp; dangling layers</span>
            <span
              class="inline-flex items-center rounded-full border px-2 py-0.5 text-[10px] font-medium whitespace-nowrap"
              style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
            >
              Safe
            </span>
          </label>
          <label class="inline-flex items-center gap-2 cursor-pointer">
            <input
              type="checkbox"
              bind:checked={optPruneUnusedImages}
              onchange={() => (confirmUnusedImages = false)}
            />
            <span>Remove unused Docker images</span>
            <span
              class="inline-flex items-center rounded-full border px-2 py-0.5 text-[10px] font-medium whitespace-nowrap"
              style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
            >
              Caution
            </span>
          </label>
        </div>

        {#if optVacuumJournal || optPruneUnusedImages}
          <div
            role={optPruneUnusedImages ? 'alert' : 'note'}
            class="rounded-md border px-3.5 py-2.5 text-xs space-y-1.5"
            style={optPruneUnusedImages
              ? 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);'
              : 'background-color: var(--surface-elevated); color: var(--muted);'}
          >
            {#if optPruneUnusedImages}
              <p>
                <strong>Warning (unused Docker images):</strong> Deletes every image not attached to an existing container (running or stopped) — including digest-pinned rollback images and pre-pulled base/cron images. Rollbacks or rebuilds may fail if a registry is unreachable or an old image tag was removed. Active containers, Docker volumes, and databases are <strong>not</strong> deleted.
              </p>
              {#if confirmUnusedImages}
                <p class="font-medium">Click <strong>Confirm Prune</strong> above to proceed, or Cancel to keep unused images.</p>
              {/if}
            {/if}
            {#if optVacuumJournal}
              <p>
                <strong>Note (journal logs):</strong> Older systemd/SSH/service journal entries beyond the 100 MiB cap will be permanently deleted. Application data and databases are not affected.
              </p>
            {/if}
          </div>
        {/if}

        {#if optSwapMb === '0' || (optSwapMb !== '' && confirmSwapChange)}
          <p
            role="alert"
            class="rounded-md border px-3.5 py-2 text-xs"
            style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
          >
            {#if optSwapMb === '0'}
              <strong>Warning (/swapfile):</strong> Disabling swap removes OOM safety margin under heavy Docker builds or memory spikes. Active swap will only be drained if free RAM headroom is safe.
            {:else}
              <strong>Confirm swap resize:</strong> Existing <code class="mono-tabular">/swapfile</code> will be temporarily turned off and recreated at {optSwapMb} MiB (requires 2 GiB free disk reserve and safe RAM headroom).
            {/if}
          </p>
        {/if}

        <div class="border-t pt-4 grid grid-cols-1 md:grid-cols-3 gap-3 items-end">
          <div>
            <label for="opt-swap-size" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Swap File Size (<code class="mono-tabular">/swapfile</code>)
            </label>
            <select
              id="opt-swap-size"
              bind:value={optSwapMb}
              onchange={() => (confirmSwapChange = false)}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
              style="background-color: var(--bg); color: var(--text);"
            >
              <option value="">Keep current ({host.swap_total_bytes > 0 ? formatBytes(host.swap_total_bytes) : 'None'})</option>
              <option value="1024">1 GiB (1024 MiB)</option>
              <option value="2048">2 GiB (2048 MiB — Recommended for 2-4G VPS)</option>
              <option value="4096">4 GiB (4096 MiB — Heavy Docker builds)</option>
              <option value="8192">8 GiB (8192 MiB)</option>
              <option value="0">Disable &amp; remove /swapfile</option>
            </select>
          </div>

          <div>
            <label for="opt-swappiness" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Swappiness (<code class="mono-tabular">vm.swappiness</code>)
            </label>
            <select
              id="opt-swappiness"
              bind:value={optSwappiness}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
              style="background-color: var(--bg); color: var(--text);"
            >
              <option value="">Keep current</option>
              <option value="10">10 — Server Recommended (prefer RAM)</option>
              <option value="30">30 — Balanced</option>
              <option value="60">60 — Ubuntu Default</option>
            </select>
          </div>

          <div class="flex items-center gap-2">
            {#if optSwapMb !== '' && !confirmSwapChange}
              <button
                type="button"
                class="btn-secondary w-full rounded-md px-3 py-2 text-xs font-medium disabled:opacity-60"
                onclick={() => (confirmSwapChange = true)}
                disabled={optimizing || !info.agent.connected}
              >
                Apply Swap &amp; VM Settings
              </button>
            {:else if confirmSwapChange}
              <button
                type="button"
                class="btn-primary flex-1 rounded-md px-3 py-2 text-xs font-medium disabled:opacity-60"
                onclick={handleApplySwapAndVm}
                disabled={optimizing}
              >
                {optimizing ? 'Applying…' : 'Confirm Swap Change'}
              </button>
              <button
                type="button"
                class="btn-secondary rounded-md px-2.5 py-2 text-xs font-medium"
                onclick={() => (confirmSwapChange = false)}
                disabled={optimizing}
              >
                Cancel
              </button>
            {:else}
              <button
                type="button"
                class="btn-secondary w-full rounded-md px-3 py-2 text-xs font-medium disabled:opacity-60"
                onclick={handleApplySwapAndVm}
                disabled={optimizing || !info.agent.connected || (optSwapMb === '' && optSwappiness === '')}
              >
                {optimizing ? 'Applying…' : 'Apply Swap & VM Settings'}
              </button>
            {/if}
          </div>
        </div>

        {#if optimizeError}
          <div
            role="alert"
            class="rounded-md border px-3.5 py-2.5 text-xs"
            style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
          >
            {optimizeError}
          </div>
        {/if}

        {#if optimizeResult}
          <div
            role="status"
            class="rounded-md border px-4 py-3 text-xs space-y-2"
            style="background-color: var(--ok-bg); border-color: var(--ok-border);"
          >
            <div class="flex flex-wrap items-center gap-x-4 gap-y-1 font-medium mono-tabular">
              <span>RAM Reclaimed: +{formatBytes(optimizeResult.ram_reclaimed_bytes)}</span>
              <span>Swap Freed: {formatBytes(optimizeResult.swap_freed_bytes)}</span>
              {#if (optimizeResult.disk_reclaimed_bytes ?? 0) > 0}
                <span>Disk Freed: {formatBytes(optimizeResult.disk_reclaimed_bytes ?? 0)}</span>
              {/if}
              <span>Swap Total: {formatBytes(optimizeResult.report.after.swap_total_bytes)}</span>
              {#if optimizeResult.report.swappiness !== null}
                <span>Swappiness: {optimizeResult.report.swappiness}</span>
              {/if}
            </div>
            {#if optimizeResult.report.actions.length > 0}
              <ul class="list-disc list-inside space-y-0.5" style="color: var(--muted);">
                {#each optimizeResult.report.actions as act (act)}
                  <li>{act}</li>
                {/each}
              </ul>
            {/if}
            {#if optimizeResult.report.warnings.length > 0}
              <ul class="list-disc list-inside space-y-0.5" style="color: var(--warn, var(--err));">
                {#each optimizeResult.report.warnings as warn (warn)}
                  <li>{warn}</li>
                {/each}
              </ul>
            {/if}
          </div>
        {/if}
      </div>
    {/if}

    <div class="panel-card p-5 space-y-3.5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <h2 class="text-sm font-semibold">Panel Updates</h2>
            {#if effectiveUpdate}
              <span
                class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-[11px] font-medium"
                style={effectiveUpdate.update_available
                  ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                  : 'background-color: var(--surface-elevated); color: var(--muted);'}
              >
                {effectiveUpdate.update_available
                  ? `Update available: ${effectiveUpdate.latest_tag}`
                  : `Up to date (v${effectiveUpdate.current_version})`}
              </span>
            {/if}
          </div>
          <p class="text-xs" style="color: var(--muted);">
            {#if effectiveUpdate}
              Current <span class="mono-tabular">v{effectiveUpdate.current_version}</span>
              · Latest <span class="mono-tabular">{effectiveUpdate.latest_tag}</span>
              · Verified with SHA-256 before replacing binaries.
              <a
                href={effectiveUpdate.release_url}
                target="_blank"
                rel="noopener noreferrer"
                class="underline ml-1"
              >
                Release notes ↗
              </a>
            {:else}
              Check GitHub Releases for newer RustOps versions and apply verified one-click updates.
            {/if}
          </p>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-60"
            onclick={handleCheckUpdates}
            disabled={checkingUpdates || applyingUpdate}
          >
            {checkingUpdates ? 'Checking…' : 'Check for Updates'}
          </button>

          {#if effectiveUpdate?.update_available}
            {#if !confirmUpdate}
              <button
                type="button"
                class="btn-primary rounded-md px-3.5 py-1.5 text-xs font-medium disabled:opacity-60"
                onclick={() => (confirmUpdate = true)}
                disabled={applyingUpdate}
              >
                {applyingUpdate ? 'Updating…' : `Update to ${effectiveUpdate.latest_tag}`}
              </button>
            {:else}
              <button
                type="button"
                class="btn-primary rounded-md px-3.5 py-1.5 text-xs font-medium disabled:opacity-60"
                onclick={handleApplyUpdate}
                disabled={applyingUpdate}
              >
                {applyingUpdate ? 'Downloading & Installing…' : 'Confirm Update & Restart'}
              </button>
              <button
                type="button"
                class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium"
                onclick={() => (confirmUpdate = false)}
                disabled={applyingUpdate}
              >
                Cancel
              </button>
            {/if}
          {/if}
        </div>
      </div>

      {#if updateFeedback}
        <div
          role={updateFeedback.kind === 'err' ? 'alert' : 'status'}
          class="rounded-md border px-3.5 py-2.5 text-xs"
          style={updateFeedback.kind === 'ok'
            ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
            : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
        >
          {updateFeedback.text}
        </div>
      {/if}
    </div>
  {/if}
</section>
