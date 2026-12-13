<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    formatTimestamp,
    getDiscoveryResults,
    isAbortError,
    triggerDiscoveryScan,
    type DependencyEdge,
    type DiscoveryItem,
    type SseSubscribe,
  } from '../lib/api';

  interface Props {
    subscribeSse: SseSubscribe;
  }

  let { subscribeSse }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  let viewState = $state<ViewState>('loading');
  let items = $state<DiscoveryItem[]>([]);
  let dependencies = $state<DependencyEdge[]>([]);
  let lastScanAt = $state<string | null>(null);
  let runtimeFilter = $state<string>('');
  let errorMessage = $state<string | null>(null);
  let scanning = $state(false);
  let scanNotice = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  async function loadResults(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const data = await getDiscoveryResults(runtimeFilter || undefined, controller.signal);
      if (seq !== loadSeq) return;
      items = data.items;
      dependencies = data.dependencies;
      lastScanAt = data.last_scan_at ?? null;
      viewState = data.items.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load discovery inventory.';
      viewState = 'error';
    }
  }

  async function handleTriggerScan() {
    if (scanning) return;
    scanning = true;
    scanNotice = null;
    try {
      const res = await triggerDiscoveryScan();
      scanNotice = { kind: 'ok', text: `Read-only discovery scan queued (job ${res.job_id}).` };
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) return;
      scanNotice = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to enqueue discovery scan.',
      };
    } finally {
      scanning = false;
    }
  }

  function statusStyle(status: string): string {
    if (status === 'running') {
      return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
    }
    if (status === 'failed') {
      return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
    }
    if (status === 'degraded') {
      return 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);';
    }
    return 'background-color: var(--surface-elevated); color: var(--muted);';
  }

  function confidenceStyle(conf: string): string {
    if (conf === 'high') {
      return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
    }
    if (conf === 'medium') {
      return 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);';
    }
    return 'background-color: var(--surface-elevated); color: var(--muted);';
  }

  onMount(() => {
    void loadResults();
    const unsub = subscribeSse('discovery.updated', () => {
      void loadResults(true);
    });
    return () => {
      activeController?.abort();
      unsub();
    };
  });
</script>

<section class="space-y-6" aria-labelledby="discovery-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="discovery-heading" class="text-xl font-semibold tracking-tight">Discovery</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Read-only host inventory with deterministic IDs, evidence, and correlation confidence.
        {#if lastScanAt}
          <span class="mono-tabular text-xs ml-1">Last scan: {formatTimestamp(lastScanAt)}</span>
        {/if}
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2.5">
      <select
        aria-label="Filter by runtime"
        bind:value={runtimeFilter}
        onchange={() => loadResults()}
        class="btn-secondary rounded-md px-2.5 py-2 text-xs font-medium"
      >
        <option value="">All runtimes</option>
        <option value="compose">Compose</option>
        <option value="docker">Docker</option>
        <option value="systemd">Systemd</option>
        <option value="supervisor">Supervisor</option>
      </select>
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
        onclick={() => loadResults()}
        disabled={viewState === 'loading'}
      >
        Refresh
      </button>
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
        onclick={handleTriggerScan}
        disabled={scanning}
      >
        {scanning ? 'Scanning…' : 'Run Discovery Scan'}
      </button>
    </div>
  </header>

  {#if scanNotice}
    <div
      role={scanNotice.kind === 'err' ? 'alert' : 'status'}
      class="rounded-md border px-4 py-3 text-sm tabular-nums"
      style={scanNotice.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
        : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
    >
      {scanNotice.text}
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true" aria-label="Loading discovery">
      {#each [1, 2, 3, 4] as row (row)}
        <div class="h-8 rounded" style="background-color: var(--surface-elevated);"></div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div
      role="alert"
      class="panel-card p-6 border"
      style="border-color: var(--err-border); background-color: var(--err-bg);"
    >
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load discovery results</h2>
      <p class="mt-1 text-sm">{errorMessage}</p>
      <button
        type="button"
        class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium"
        onclick={() => loadResults()}
      >
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center space-y-3">
      <h2 class="text-base font-medium">No discovered services yet</h2>
      <p class="text-sm max-w-md mx-auto" style="color: var(--muted);">
        Run a read-only discovery scan to inspect Docker, Compose, Systemd, Supervisor, ports, and Nginx without altering host state.
      </p>
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium"
        onclick={handleTriggerScan}
        disabled={scanning}
      >
        {scanning ? 'Scanning…' : 'Run Discovery Scan'}
      </button>
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Discovery inventory table">
        <table class="w-full text-left border-collapse text-sm">
          <thead>
            <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
              <th class="py-3 px-4 font-medium">Service</th>
              <th class="py-3 px-4 font-medium">Runtime</th>
              <th class="py-3 px-4 font-medium">Status</th>
              <th class="py-3 px-4 font-medium">Ownership</th>
              <th class="py-3 px-4 font-medium">Confidence</th>
              <th class="py-3 px-4 font-medium">Evidence</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            {#each items as item (item.external_id)}
              <tr class="table-row">
                <td class="py-3 px-4">
                  <div class="font-medium text-xs">{item.name}</div>
                  <div class="mono-tabular text-[11px] wrap-anywhere" style="color: var(--muted);">
                    {item.external_id}
                  </div>
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">{item.runtime}</td>
                <td class="py-3 px-4 whitespace-nowrap">
                  <span
                    class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
                    style={statusStyle(item.status)}
                  >
                    {item.status}
                  </span>
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-xs">{item.ownership}</td>
                <td class="py-3 px-4 whitespace-nowrap">
                  <span
                    class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
                    style={confidenceStyle(item.confidence)}
                  >
                    {item.confidence}
                  </span>
                </td>
                <td class="py-3 px-4 text-xs max-w-sm">
                  <ul class="space-y-0.5 list-disc list-inside" style="color: var(--muted);">
                    {#each item.evidence.slice(0, 3) as ev}
                      <li class="wrap-anywhere">{ev}</li>
                    {/each}
                  </ul>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </div>

    {#if dependencies.length > 0}
      <div class="panel-card p-5 space-y-3">
        <h2 class="text-xs font-semibold uppercase tracking-wider" style="color: var(--muted);">
          Correlated Dependencies ({dependencies.length})
        </h2>
        <div class="space-y-2">
          {#each dependencies as dep (dep.id)}
            <div class="rounded-md border px-3 py-2 text-xs flex flex-wrap items-center justify-between gap-2">
              <div class="mono-tabular wrap-anywhere">
                <span>{dep.source_id}</span>
                <span class="mx-2 font-sans" style="color: var(--muted);">→ {dep.relation} →</span>
                <span>{dep.target_id}</span>
              </div>
              <span
                class="inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap shrink-0"
                style={confidenceStyle(dep.confidence)}
              >
                {dep.confidence}
              </span>
            </div>
          {/each}
        </div>
      </div>
    {/if}
  {/if}
</section>
