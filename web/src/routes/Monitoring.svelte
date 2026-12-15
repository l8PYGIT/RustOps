<script lang="ts">
  import { onMount } from 'svelte';
  import {
    formatBytes,
    formatCount,
    formatTimestamp,
    getHistoricalMetrics,
    isAbortError,
    type MetricSamplePoint,
    type MetricsRange,
    type RecoveryHistoryEntry,
  } from '../lib/api';

  const RANGES: MetricsRange[] = ['5m', '1h', '6h', '24h', '7d', '30d'];
  const SCOPES = ['host', 'project', 'stack', 'container', 'postgres', 'redis'];

  let range = $state<MetricsRange>('1h');
  let scope = $state('host');
  let entityId = $state('local');
  let loading = $state(true);
  let errorMessage = $state<string | null>(null);
  let points = $state<MetricSamplePoint[]>([]);
  let recoveries = $state<RecoveryHistoryEntry[]>([]);
  let controller: AbortController | null = null;
  const PAGE_SIZE = 50;
  let recoveryPage = $state(1);

  let latest = $derived(points.length > 0 ? points[points.length - 1] : null);
  let totalRecoveryPages = $derived(Math.max(1, Math.ceil(recoveries.length / PAGE_SIZE)));
  let visibleRecoveries = $derived(
    recoveries.slice((recoveryPage - 1) * PAGE_SIZE, recoveryPage * PAGE_SIZE),
  );

  function clampPct(v: number): number {
    if (!Number.isFinite(v)) return 0;
    return Math.max(0, Math.min(100, v));
  }

  function sparklinePath(values: number[], maxFloor = 1): string {
    if (values.length === 0) return '';
    const clamped = values.map((v) => (Number.isFinite(v) ? Math.max(0, v) : 0));
    const maxVal = Math.max(maxFloor, ...clamped);
    const w = 240;
    const h = 48;
    const pad = 4;
    const yFor = (v: number) => h - pad - (Math.min(v, maxVal) / maxVal) * (h - pad * 2);
    if (clamped.length === 1) {
      const y = yFor(clamped[0]);
      return `M 0 ${y.toFixed(1)} L ${w} ${y.toFixed(1)}`;
    }
    return clamped
      .map((v, idx) => {
        const x = (idx / (clamped.length - 1)) * w;
        const y = yFor(v);
        return `${idx === 0 ? 'M' : 'L'} ${x.toFixed(1)} ${y.toFixed(1)}`;
      })
      .join(' ');
  }

  async function loadMetrics() {
    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    loading = true;
    errorMessage = null;
    try {
      const res = await getHistoricalMetrics(
        { scope, entity_id: entityId || 'local', range },
        ctrl.signal,
      );
      if (ctrl.signal.aborted) return;
      points = res.points;
      recoveries = res.recent_recoveries;
      recoveryPage = 1;
    } catch (err) {
      if (isAbortError(err)) return;
      errorMessage = err instanceof Error ? err.message : 'Failed loading historical metrics';
    } finally {
      if (controller === ctrl) loading = false;
    }
  }

  onMount(() => {
    void loadMetrics();
    return () => controller?.abort();
  });
</script>

<div class="space-y-6">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div>
      <h1 class="text-xl font-semibold tracking-tight">Monitoring &amp; Observability</h1>
      <p class="text-xs mt-1" style="color: var(--muted);">
        Lightweight SQLite-backed historical telemetry with bounded retention and downsampling,
        optimized for 2 vCPU / 4 GB VPS hosts.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <div class="ro-tablist" role="tablist" aria-label="Time range">
        {#each RANGES as r (r)}
          <button
            type="button"
            role="tab"
            aria-selected={range === r}
            class="ro-tab mono-tabular"
            onclick={() => {
              range = r;
              void loadMetrics();
            }}
          >
            {r}
          </button>
        {/each}
      </div>
    </div>
  </div>

  <div class="panel-card p-4 flex flex-wrap items-end gap-3 text-xs">
    <label class="space-y-1">
      <span style="color: var(--muted);">Scope</span>
      <select class="field-input" bind:value={scope} onchange={() => void loadMetrics()}>
        {#each SCOPES as s (s)}
          <option value={s}>{s}</option>
        {/each}
      </select>
    </label>
    <label class="space-y-1">
      <span style="color: var(--muted);">Entity ID / Slug</span>
      <input
        type="text"
        class="field-input mono-tabular"
        bind:value={entityId}
        placeholder="local"
      />
    </label>
    <button
      type="button"
      class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
      onclick={() => void loadMetrics()}
    >
      Refresh
    </button>
  </div>

  {#if errorMessage}
    <div role="alert" class="panel-card p-4 text-xs" style="border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);">
      {errorMessage}
    </div>
  {:else if loading}
    <div class="panel-card p-6 text-xs" style="color: var(--muted);">Loading historical metrics…</div>
  {:else}
    <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
      {#each [
        {
          label: 'CPU Utilization',
          value: latest ? `${latest.cpu_pct.toFixed(1)}%` : '0.0%',
          series: points.map((p) => p.cpu_pct),
          max: 100,
        },
        {
          label: 'Memory Consumption',
          value: latest ? formatBytes(latest.mem_bytes) : '0 B',
          series: points.map((p) => p.mem_bytes),
          max: 1,
        },
        {
          label: 'Swap Usage',
          value: latest ? formatBytes(latest.swap_bytes) : '0 B',
          series: points.map((p) => p.swap_bytes),
          max: 1,
        },
        {
          label: 'Disk Utilization',
          value: latest ? `${clampPct(latest.disk_pct).toFixed(1)}%` : '0.0%',
          series: points.map((p) => clampPct(p.disk_pct)),
          max: 100,
        },
        {
          label: 'Network Throughput (RX+TX)',
          value: latest ? `${formatBytes(latest.net_rx_bytes)} / ${formatBytes(latest.net_tx_bytes)}` : '0 B',
          series: points.map((p) => p.net_rx_bytes + p.net_tx_bytes),
          max: 1,
        },
        {
          label: 'Service Availability',
          value: latest ? `${clampPct(latest.availability_pct).toFixed(1)}%` : '100.0%',
          series: points.map((p) => clampPct(p.availability_pct)),
          max: 100,
        },
        {
          label: 'Restart Frequency',
          value: latest ? formatCount(latest.restarts) : '0',
          series: points.map((p) => p.restarts),
          max: 5,
        },
        {
          label: 'Database Connections',
          value: latest ? formatCount(latest.db_connections) : '0',
          series: points.map((p) => p.db_connections),
          max: 10,
        },
        {
          label: 'Redis Cache Hit Rate',
          value: latest ? `${clampPct(latest.redis_hit_rate).toFixed(1)}%` : '0.0%',
          series: points.map((p) => clampPct(p.redis_hit_rate)),
          max: 100,
        },
      ] as card (card.label)}
        <article class="panel-card p-4 space-y-2.5 min-w-0">
          <div class="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-0.5 min-w-0">
            <span class="text-xs font-medium" style="color: var(--muted);">{card.label}</span>
            <span class="text-sm font-semibold mono-tabular whitespace-nowrap">{card.value}</span>
          </div>
          <svg viewBox="0 0 240 48" class="w-full h-12 overflow-hidden" aria-hidden="true">
            <path
              d={sparklinePath(card.series, card.max)}
              fill="none"
              stroke="var(--accent)"
              stroke-width="2"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
        </article>
      {/each}
    </div>

    <div class="panel-card p-4 space-y-3">
      <h2 class="text-sm font-semibold">Self-Healing &amp; Recovery History</h2>
      {#if recoveries.length === 0}
        <p class="text-xs" style="color: var(--muted);">
          No automatic or manual recovery events recorded yet.
        </p>
      {:else}
        <div class="space-y-2 text-xs">
          {#each visibleRecoveries as rec (rec.id)}
            <div class="flex flex-wrap items-start justify-between gap-2 rounded border px-3 py-2 min-w-0">
              <div class="space-y-0.5 min-w-0 flex-1">
                <div class="font-medium mono-tabular wrap-anywhere">
                  {rec.service_name} — {rec.action_taken} (attempt #{formatCount(rec.attempt_number)})
                  {#if rec.oom_detected}<span class="whitespace-nowrap" style="color: var(--err);"> [OOM]</span>{/if}
                  {#if rec.crash_loop_detected}<span class="whitespace-nowrap" style="color: var(--warn);"> [Crash Loop]</span>{/if}
                </div>
                <div class="wrap-anywhere" style="color: var(--muted);">{rec.trigger_reason}: {rec.detail}</div>
              </div>
              <span class="mono-tabular shrink-0 whitespace-nowrap" style="color: var(--muted);">
                {formatTimestamp(rec.created_at)}
              </span>
            </div>
          {/each}
        </div>
        {#if totalRecoveryPages > 1}
          <div class="flex flex-wrap items-center justify-between gap-2 pt-2 border-t text-xs" style="color: var(--muted);">
            <span class="mono-tabular">
              Showing {formatCount((recoveryPage - 1) * PAGE_SIZE + 1)}–{formatCount(Math.min(recoveryPage * PAGE_SIZE, recoveries.length))} of {formatCount(recoveries.length)} events
            </span>
            <div class="flex items-center gap-1.5">
              <button
                type="button"
                class="btn-secondary rounded px-2.5 py-1 text-xs disabled:opacity-50"
                disabled={recoveryPage <= 1}
                onclick={() => (recoveryPage = Math.max(1, recoveryPage - 1))}
              >
                Previous
              </button>
              <span class="mono-tabular">Page {recoveryPage} / {totalRecoveryPages}</span>
              <button
                type="button"
                class="btn-secondary rounded px-2.5 py-1 text-xs disabled:opacity-50"
                disabled={recoveryPage >= totalRecoveryPages}
                onclick={() => (recoveryPage = Math.min(totalRecoveryPages, recoveryPage + 1))}
              >
                Next
              </button>
            </div>
          </div>
        {/if}
      {/if}
    </div>
  {/if}
</div>
