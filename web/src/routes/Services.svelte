<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    adoptService,
    formatBytes,
    formatTimestamp,
    getServiceLogs,
    getServiceMetrics,
    isAbortError,
    listServices,
    serviceAction,
    type ServiceRecordView,
    type SseSubscribe,
  } from '../lib/api';

  interface Props {
    subscribeSse: SseSubscribe;
  }

  let { subscribeSse }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  let viewState = $state<ViewState>('loading');
  let services = $state<ServiceRecordView[]>([]);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);
  let busyIds = $state<Record<string, boolean>>({});

  let selectedService = $state<ServiceRecordView | null>(null);
  let logLines = $state<Array<{ stream: string; line: string }>>([]);
  let logSearch = $state('');
  let logsLoading = $state(false);
  let metricsMem = $state<number | null>(null);
  let metricsPids = $state<number | null>(null);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  async function loadServices(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const data = await listServices(controller.signal);
      if (seq !== loadSeq) return;
      services = data.services;
      viewState = data.services.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load services.';
      viewState = 'error';
    }
  }

  async function handleAdopt(svc: ServiceRecordView) {
    if (busyIds[svc.id]) return;
    busyIds = { ...busyIds, [svc.id]: true };
    feedback = null;
    try {
      const res = await adoptService(svc.id);
      services = services.map((s) => (s.id === svc.id ? res.service : s));
      feedback = { kind: 'ok', text: `Adopted ${svc.name}. Lifecycle actions enabled.` };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to adopt ${svc.name}.`,
      };
    } finally {
      const next = { ...busyIds };
      delete next[svc.id];
      busyIds = next;
    }
  }

  async function handleAction(svc: ServiceRecordView, action: 'start' | 'stop' | 'restart') {
    if (busyIds[svc.id]) return;
    busyIds = { ...busyIds, [svc.id]: true };
    feedback = null;
    try {
      const res = await serviceAction(svc.id, action);
      services = services.map((s) => (s.id === svc.id ? res.service : s));
      feedback = { kind: 'ok', text: res.message };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to ${action} ${svc.name}.`,
      };
    } finally {
      const next = { ...busyIds };
      delete next[svc.id];
      busyIds = next;
    }
  }

  async function inspectLogsAndMetrics(svc: ServiceRecordView) {
    selectedService = svc;
    logsLoading = true;
    logLines = [];
    metricsMem = null;
    metricsPids = null;
    try {
      const [logsRes, metricsRes] = await Promise.all([
        getServiceLogs(svc.id, 150),
        getServiceMetrics(svc.id).catch(() => null),
      ]);
      logLines = logsRes.logs.entries.map((e) => ({ stream: e.stream, line: e.line }));
      metricsMem = metricsRes?.metrics.memory_bytes ?? null;
      metricsPids = metricsRes?.metrics.pids ?? null;
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed loading service logs.',
      };
    } finally {
      logsLoading = false;
    }
  }

  function canControl(svc: ServiceRecordView): boolean {
    return svc.ownership === 'adopted' || svc.ownership === 'managed';
  }

  function filteredLogs() {
    const q = logSearch.trim().toLowerCase();
    if (!q) return logLines;
    return logLines.filter((l) => l.line.toLowerCase().includes(q));
  }

  onMount(() => {
    void loadServices();
    const unsub = subscribeSse('service.updated', () => {
      void loadServices(true);
    });
    return () => {
      activeController?.abort();
      unsub();
    };
  });
</script>

<section class="space-y-6" aria-labelledby="services-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="services-heading" class="text-xl font-semibold tracking-tight">Services</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Policy-bounded adoption, audited lifecycle controls, and redacted log inspection.
      </p>
    </div>

    <button
      type="button"
      class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
      onclick={() => loadServices()}
      disabled={viewState === 'loading'}
    >
      Refresh
    </button>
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

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true" aria-label="Loading services">
      {#each [1, 2, 3] as row (row)}
        <div class="h-8 rounded" style="background-color: var(--surface-elevated);"></div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load services</h2>
      <p class="mt-1 text-sm">{errorMessage}</p>
      <button type="button" class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium" onclick={() => loadServices()}>
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center space-y-2">
      <h2 class="text-base font-medium">No services discovered yet</h2>
      <p class="text-sm" style="color: var(--muted);">
        Run a Discovery scan first to populate host services.
      </p>
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Services table">
        <table class="w-full text-left border-collapse text-sm">
          <thead>
            <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
              <th class="py-3 px-4 font-medium">Service</th>
              <th class="py-3 px-4 font-medium">Runtime</th>
              <th class="py-3 px-4 font-medium">Ownership</th>
              <th class="py-3 px-4 font-medium">Status</th>
              <th class="py-3 px-4 font-medium">Seen</th>
              <th class="py-3 px-4 font-medium text-right">Controls</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            {#each services as svc (svc.id)}
              <tr class="table-row">
                <td class="py-3 px-4">
                  <div class="font-medium text-xs">{svc.name}</div>
                  <div class="mono-tabular text-[11px] wrap-anywhere" style="color: var(--muted);">{svc.external_id}</div>
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">{svc.runtime}</td>
                <td class="py-3 px-4 whitespace-nowrap text-xs">{svc.ownership}</td>
                <td class="py-3 px-4 whitespace-nowrap text-xs">{svc.status}</td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTimestamp(svc.last_seen_at)}
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-right">
                  <div class="inline-flex items-center gap-1.5">
                    {#if svc.ownership === 'discovered'}
                      <button
                        type="button"
                        class="btn-primary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                        disabled={Boolean(busyIds[svc.id])}
                        onclick={() => handleAdopt(svc)}
                      >
                        Adopt
                      </button>
                    {:else if canControl(svc)}
                      <button
                        type="button"
                        class="btn-secondary rounded px-2 py-1 text-xs font-medium disabled:opacity-60"
                        disabled={Boolean(busyIds[svc.id])}
                        onclick={() => handleAction(svc, 'start')}
                      >
                        Start
                      </button>
                      <button
                        type="button"
                        class="btn-secondary rounded px-2 py-1 text-xs font-medium disabled:opacity-60"
                        disabled={Boolean(busyIds[svc.id])}
                        onclick={() => handleAction(svc, 'stop')}
                      >
                        Stop
                      </button>
                      <button
                        type="button"
                        class="btn-secondary rounded px-2 py-1 text-xs font-medium disabled:opacity-60"
                        disabled={Boolean(busyIds[svc.id])}
                        onclick={() => handleAction(svc, 'restart')}
                      >
                        Restart
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="btn-secondary rounded px-2 py-1 text-xs font-medium"
                      onclick={() => inspectLogsAndMetrics(svc)}
                    >
                      Logs
                    </button>
                  </div>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </div>

    {#if selectedService}
      <div class="panel-card p-5 space-y-3">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 class="text-sm font-semibold">Redacted Logs · {selectedService.name}</h2>
            <div class="text-xs mono-tabular mt-0.5" style="color: var(--muted);">
              Memory: {metricsMem !== null ? formatBytes(metricsMem) : '—'} · PIDs: {metricsPids ?? '—'}
            </div>
          </div>
          <div class="flex items-center gap-2">
            <input
              type="search"
              bind:value={logSearch}
              placeholder="Filter log lines…"
              class="rounded-md border px-2.5 py-1 text-xs"
              style="background-color: var(--bg); color: var(--text);"
            />
            <button
              type="button"
              class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
              onclick={() => selectedService && inspectLogsAndMetrics(selectedService)}
            >
              Reload
            </button>
            <button
              type="button"
              class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
              onclick={() => (selectedService = null)}
            >
              Close
            </button>
          </div>
        </div>

        {#if logsLoading}
          <div class="text-xs" style="color: var(--muted);">Loading bounded logs…</div>
        {:else if filteredLogs().length === 0}
          <div class="text-xs" style="color: var(--muted);">No matching log lines.</div>
        {:else}
          <pre
            class="mono-tabular text-xs rounded-md border p-3 max-h-80 overflow-auto whitespace-pre-wrap wrap-anywhere"
            style="background-color: var(--bg);"
          >{filteredLogs().map((l) => `[${l.stream}] ${l.line}`).join('\n')}</pre>
        {/if}
      </div>
    {/if}
  {/if}
</section>
