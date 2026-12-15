<script lang="ts">
  import { onMount } from 'svelte';
  import ActionMenu, { type ActionMenuItem } from '../lib/ActionMenu.svelte';
  import SlideDrawer from '../lib/SlideDrawer.svelte';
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
  let searchQuery = $state('');

  let selectedServiceId = $state<string | null>(null);
  let logLines = $state<Array<{ stream: string; line: string }>>([]);
  let logSearch = $state('');
  let logsLoading = $state(false);
  let metricsMem = $state<number | null>(null);
  let metricsPids = $state<number | null>(null);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  let selectedService = $derived(
    selectedServiceId ? (services.find((s) => s.id === selectedServiceId) ?? null) : null,
  );

  let filteredServices = $derived.by(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return services;
    return services.filter((s) =>
      [s.name, s.external_id, s.runtime, s.ownership, s.status].join(' ').toLowerCase().includes(q),
    );
  });

  function statusDotColor(status: string): string {
    const normalized = status.toLowerCase();
    if (normalized.includes('run') || normalized.includes('active') || normalized.includes('up')) {
      return 'var(--ok)';
    }
    if (normalized.includes('fail') || normalized.includes('dead') || normalized.includes('err')) {
      return 'var(--err)';
    }
    if (normalized.includes('start') || normalized.includes('warn') || normalized.includes('degrad')) {
      return 'var(--warn)';
    }
    return 'var(--muted)';
  }

  function buildServiceMenu(svc: ServiceRecordView): ActionMenuItem[] {
    const items: ActionMenuItem[] = [
      {
        id: 'logs',
        label: 'Inspect logs & metrics',
        onSelect: () => void inspectLogsAndMetrics(svc),
      },
    ];

    if (svc.ownership === 'discovered') {
      items.push({
        id: 'adopt',
        label: 'Adopt service',
        dividerBefore: true,
        disabled: Boolean(busyIds[svc.id]),
        onSelect: () => void handleAdopt(svc),
      });
    } else if (canControl(svc)) {
      items.push(
        {
          id: 'start',
          label: 'Start',
          dividerBefore: true,
          disabled: Boolean(busyIds[svc.id]),
          onSelect: () => void handleAction(svc, 'start'),
        },
        {
          id: 'restart',
          label: 'Restart',
          disabled: Boolean(busyIds[svc.id]),
          onSelect: () => void handleAction(svc, 'restart'),
        },
        {
          id: 'stop',
          label: 'Stop',
          tone: 'danger',
          dividerBefore: true,
          disabled: Boolean(busyIds[svc.id]),
          onSelect: () => void handleAction(svc, 'stop'),
        },
      );
    }

    return items;
  }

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
    selectedServiceId = svc.id;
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

    <div class="flex items-center gap-2">
      {#if services.length > 0}
        <input
          type="search"
          bind:value={searchQuery}
          placeholder="Search services…"
          aria-label="Search host services"
          class="field-input h-8 w-48 sm:w-56 !py-1 text-xs"
        />
      {/if}
      <button
        type="button"
        class="btn-secondary h-8 rounded-md px-3 text-xs font-medium whitespace-nowrap"
        onclick={() => loadServices()}
        disabled={viewState === 'loading'}
      >
        Refresh
      </button>
    </div>
  </header>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-xl border px-4 py-3 text-xs flex items-center justify-between gap-3"
      style={feedback.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
        : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
    >
      <span>{feedback.text}</span>
      <button type="button" class="underline text-xs shrink-0" onclick={() => (feedback = null)}>
        Dismiss
      </button>
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true" aria-label="Loading services">
      {#each [1, 2, 3] as row (row)}
        <div class="h-9 rounded" style="background-color: var(--surface-elevated);"></div>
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
      {#if filteredServices.length === 0}
        <div class="p-8 text-center space-y-2 text-xs">
          <div class="font-medium">No services match "{searchQuery}"</div>
          <button
            type="button"
            class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
            onclick={() => (searchQuery = '')}
          >
            Clear search
          </button>
        </div>
      {:else}
        <div class="table-scroll-region" role="region" aria-label="Services table">
          <table class="w-full text-left border-collapse text-sm">
            <thead>
              <tr class="border-b text-[11px] uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
                <th class="py-2.5 px-4 font-medium">Service</th>
                <th class="py-2.5 px-4 font-medium">Runtime</th>
                <th class="py-2.5 px-4 font-medium">Ownership</th>
                <th class="py-2.5 px-4 font-medium">Status</th>
                <th class="py-2.5 px-4 font-medium">Seen</th>
                <th class="py-2.5 px-4 font-medium text-right">Actions</th>
              </tr>
            </thead>
            <tbody class="divide-y">
              {#each filteredServices as svc (svc.id)}
                <tr class="table-row">
                  <td class="py-3 px-4">
                    <button
                      type="button"
                      class="text-left group min-w-0"
                      onclick={() => inspectLogsAndMetrics(svc)}
                    >
                      <div class="font-medium text-xs group-hover:underline">{svc.name}</div>
                      <div class="mono-tabular text-[11px] wrap-anywhere" style="color: var(--muted);">
                        {svc.external_id}
                      </div>
                    </button>
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">{svc.runtime}</td>
                  <td class="py-3 px-4 whitespace-nowrap text-xs capitalize">{svc.ownership}</td>
                  <td class="py-3 px-4 whitespace-nowrap text-xs">
                    <span class="inline-flex items-center gap-1.5 capitalize">
                      <span
                        class="h-2 w-2 rounded-full shrink-0"
                        style={`background-color: ${statusDotColor(svc.status)};`}
                        aria-hidden="true"
                      ></span>
                      {svc.status}
                    </span>
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                    {formatTimestamp(svc.last_seen_at)}
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap text-right">
                    <div class="inline-flex items-center gap-1.5">
                      {#if svc.ownership === 'discovered'}
                        <button
                          type="button"
                          class="btn-primary h-7 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
                          disabled={Boolean(busyIds[svc.id])}
                          onclick={() => handleAdopt(svc)}
                        >
                          Adopt
                        </button>
                      {:else}
                        <button
                          type="button"
                          class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium"
                          onclick={() => inspectLogsAndMetrics(svc)}
                        >
                          Logs
                        </button>
                      {/if}
                      <ActionMenu
                        label={`Actions for ${svc.name}`}
                        items={buildServiceMenu(svc)}
                        disabled={Boolean(busyIds[svc.id])}
                        compact
                      />
                    </div>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </div>
  {/if}
</section>

<!-- Railway Slide-Over Service Inspector & Logs Drawer -->
<SlideDrawer
  open={Boolean(selectedService)}
  onClose={() => (selectedServiceId = null)}
  title={selectedService?.name ?? ''}
  subtitle={selectedService?.external_id ?? null}
  statusColor={selectedService ? statusDotColor(selectedService.status) : null}
  badge={selectedService?.runtime ?? null}
  ariaLabel={selectedService ? `Logs and controls for ${selectedService.name}` : 'Service details'}
>
  {#snippet headerActions()}
    {#if selectedService}
      <button
        type="button"
        class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium"
        onclick={() => selectedService && inspectLogsAndMetrics(selectedService)}
      >
        Reload
      </button>
    {/if}
  {/snippet}

  {#if selectedService}
    <div class="grid grid-cols-2 gap-3">
      <div class="rounded-xl border p-3.5" style="background-color: var(--bg); border-color: var(--border);">
        <div class="text-[11px]" style="color: var(--muted);">Memory</div>
        <div class="text-base font-semibold mono-tabular mt-1">
          {metricsMem !== null ? formatBytes(metricsMem) : '—'}
        </div>
      </div>
      <div class="rounded-xl border p-3.5" style="background-color: var(--bg); border-color: var(--border);">
        <div class="text-[11px]" style="color: var(--muted);">PIDs</div>
        <div class="text-base font-semibold mono-tabular mt-1">
          {metricsPids ?? '—'}
        </div>
      </div>
    </div>

    {#if canControl(selectedService)}
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="btn-primary h-8 rounded-lg px-3 text-xs font-medium disabled:opacity-50"
          disabled={Boolean(busyIds[selectedService.id])}
          onclick={() => selectedService && handleAction(selectedService, 'restart')}
        >
          Restart
        </button>
        <button
          type="button"
          class="btn-secondary h-8 rounded-lg px-3 text-xs font-medium disabled:opacity-50"
          disabled={Boolean(busyIds[selectedService.id])}
          onclick={() => selectedService && handleAction(selectedService, 'start')}
        >
          Start
        </button>
        <button
          type="button"
          class="btn-secondary h-8 rounded-lg px-3 text-xs font-medium ml-auto disabled:opacity-50"
          style="border-color: var(--err-border); color: var(--err);"
          disabled={Boolean(busyIds[selectedService.id])}
          onclick={() => selectedService && handleAction(selectedService, 'stop')}
        >
          Stop
        </button>
      </div>
    {/if}

    <div class="space-y-2">
      <div class="flex items-center justify-between gap-2">
        <span class="text-[11px] font-medium" style="color: var(--muted);">Redacted Logs</span>
        <input
          type="search"
          bind:value={logSearch}
          placeholder="Filter log lines…"
          class="field-input h-7 w-44 !py-0.5 text-xs"
        />
      </div>

      {#if logsLoading}
        <div class="text-xs py-4" style="color: var(--muted);">Loading bounded logs…</div>
      {:else if filteredLogs().length === 0}
        <div
          class="rounded-xl border p-4 text-xs"
          style="background-color: var(--bg); border-color: var(--border); color: var(--muted);"
        >
          No matching log lines.
        </div>
      {:else}
        <pre
          class="mono-tabular text-[11px] leading-relaxed rounded-xl border p-3.5 max-h-[60vh] overflow-auto whitespace-pre-wrap wrap-anywhere"
          style="background-color: var(--bg); border-color: var(--border);"
        >{filteredLogs().map((l) => `[${l.stream}] ${l.line}`).join('\n')}</pre>
      {/if}
    </div>
  {/if}
</SlideDrawer>
