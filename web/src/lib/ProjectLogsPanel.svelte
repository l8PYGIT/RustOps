<script lang="ts">
  import { onMount } from 'svelte';
  import {
    formatTimestamp,
    getProjectLogs,
    isAbortError,
    openProjectLogsStream,
    type CrashTimelineEvent,
    type ProjectLogEntry,
    type ProjectView,
  } from './api';

  interface Props {
    project: ProjectView;
    initialService?: string;
  }

  let { project, initialService = 'all' }: Props = $props();

  let selectedService = $state('all');
  let selectedLevel = $state('all');
  let searchQuery = $state('');
  let sinceInput = $state('');
  let previousLogs = $state(false);
  let liveStreaming = $state(false);
  let paused = $state(false);

  let loading = $state(true);
  let errorMessage = $state<string | null>(null);
  let entries = $state<ProjectLogEntry[]>([]);
  let services = $state<string[]>([]);
  let crashTimeline = $state<CrashTimelineEvent[]>([]);

  let fetchController: AbortController | null = null;
  let logStream: EventSource | null = null;

  function levelColor(level: string): string {
    switch (level.toLowerCase()) {
      case 'error':
        return 'color: var(--err);';
      case 'warn':
        return 'color: var(--warn);';
      case 'debug':
        return 'color: var(--muted);';
      default:
        return 'color: var(--text);';
    }
  }

  function stopStream() {
    if (logStream) {
      logStream.close();
      logStream = null;
    }
    liveStreaming = false;
  }

  function startStream() {
    stopStream();
    paused = false;
    liveStreaming = true;
    const es = openProjectLogsStream(project.slug, {
      service: selectedService,
      level: selectedLevel,
      search: searchQuery,
      since: sinceInput,
      previous: previousLogs,
    });
    logStream = es;
    es.addEventListener('log.batch', (ev) => {
      if (paused) return;
      try {
        const parsed = JSON.parse((ev as MessageEvent<string>).data);
        if (Array.isArray(parsed.services) && parsed.services.length > 0) {
          services = parsed.services;
        }
        if (Array.isArray(parsed.crash_timeline)) {
          crashTimeline = parsed.crash_timeline;
        }
        if (Array.isArray(parsed.entries) && parsed.entries.length > 0) {
          entries = [...entries, ...parsed.entries].slice(-1000);
        }
      } catch {
        // Ignore malformed frame
      }
    });
    es.addEventListener('log.error', (ev) => {
      try {
        const parsed = JSON.parse((ev as MessageEvent<string>).data);
        errorMessage = parsed.error ?? 'Log stream error';
      } catch {
        errorMessage = 'Log stream interrupted';
      }
    });
  }

  async function loadLogs() {
    fetchController?.abort();
    const ctrl = new AbortController();
    fetchController = ctrl;
    loading = true;
    errorMessage = null;
    try {
      const page = await getProjectLogs(
        project.slug,
        {
          service: selectedService,
          level: selectedLevel,
          search: searchQuery,
          since: sinceInput,
          previous: previousLogs,
          limit: 300,
        },
        ctrl.signal,
      );
      if (ctrl.signal.aborted) return;
      entries = page.entries;
      services = page.services;
      crashTimeline = page.crash_timeline;
    } catch (err) {
      if (isAbortError(err)) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load logs';
    } finally {
      if (fetchController === ctrl) {
        loading = false;
      }
    }
  }

  function downloadUrl(): string {
    const sp = new URLSearchParams({ download: 'true' });
    if (selectedService !== 'all') sp.set('service', selectedService);
    if (selectedLevel !== 'all') sp.set('level', selectedLevel);
    if (searchQuery.trim()) sp.set('search', searchQuery.trim());
    if (sinceInput.trim()) sp.set('since', sinceInput.trim());
    if (previousLogs) sp.set('previous', 'true');
    return `/api/v1/projects/${encodeURIComponent(project.slug)}/logs?${sp.toString()}`;
  }

  $effect(() => {
    selectedService = initialService || 'all';
    void loadLogs();
  });

  onMount(() => {
    return () => {
      fetchController?.abort();
      stopStream();
    };
  });
</script>

<section class="space-y-4" aria-label="Centralized project logs">
  <div class="panel-card p-4 space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <h2 class="text-sm font-semibold">Centralized Project Logs</h2>
        <p class="text-xs" style="color: var(--muted);">
          Combined and per-service logs with secret redaction, deployment correlation, and crash timeline.
        </p>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        {#if liveStreaming}
          <button
            type="button"
            class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
            onclick={() => (paused = !paused)}
          >
            {paused ? 'Resume Stream' : 'Pause Stream'}
          </button>
          <button
            type="button"
            class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
            style="border-color: var(--err-border); color: var(--err);"
            onclick={stopStream}
          >
            Stop Live
          </button>
        {:else}
          <button
            type="button"
            class="btn-primary rounded px-2.5 py-1 text-xs font-medium"
            onclick={startStream}
          >
            Start Live Stream
          </button>
        {/if}
        <a
          href={downloadUrl()}
          download={`${project.slug}-logs.txt`}
          class="btn-secondary rounded px-2.5 py-1 text-xs font-medium inline-flex items-center"
        >
          Download Sanitized
        </a>
      </div>
    </div>

    <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-2.5 text-xs">
      <label class="space-y-1">
        <span style="color: var(--muted);">Service</span>
        <select class="field-input" bind:value={selectedService} onchange={() => void loadLogs()}>
          <option value="all">All services</option>
          {#each services as svc (svc)}
            <option value={svc}>{svc}</option>
          {/each}
        </select>
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Level</span>
        <select class="field-input" bind:value={selectedLevel} onchange={() => void loadLogs()}>
          <option value="all">All levels</option>
          <option value="error">Error</option>
          <option value="warn">Warn</option>
          <option value="info">Info</option>
          <option value="debug">Debug</option>
        </select>
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Search</span>
        <input
          type="search"
          class="field-input"
          placeholder="Filter message…"
          bind:value={searchQuery}
          onkeydown={(e) => {
            if (e.key === 'Enter') void loadLogs();
          }}
        />
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Since (e.g. 15m, 1h, ISO)</span>
        <input
          type="text"
          class="field-input mono-tabular"
          placeholder="1h"
          bind:value={sinceInput}
          onkeydown={(e) => {
            if (e.key === 'Enter') void loadLogs();
          }}
        />
      </label>

      <div class="flex items-end gap-2">
        <label class="inline-flex items-center gap-1.5 text-xs pb-2">
          <input type="checkbox" bind:checked={previousLogs} onchange={() => void loadLogs()} />
          <span>Previous</span>
        </label>
        <button
          type="button"
          class="btn-secondary rounded-md px-3 py-2 text-xs font-medium ml-auto"
          onclick={() => void loadLogs()}
        >
          Apply
        </button>
      </div>
    </div>
  </div>

  {#if crashTimeline.length > 0}
    <div
      class="panel-card p-3.5 space-y-2"
      style="border-color: var(--err-border); background-color: var(--err-bg);"
    >
      <div class="text-xs font-semibold" style="color: var(--err);">Crash Timeline</div>
      <div class="space-y-1 text-xs">
        {#each crashTimeline as ev (ev.service + ev.timestamp)}
          <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 mono-tabular min-w-0 wrap-anywhere">
            <span class="shrink-0" style="color: var(--muted);">{formatTimestamp(ev.timestamp)}</span>
            <span class="font-semibold wrap-anywhere">{ev.service}</span>
            <span class="min-w-0 wrap-anywhere">{ev.reason}</span>
          </div>
        {/each}
      </div>
    </div>
  {/if}

  {#if errorMessage}
    <div
      role="alert"
      class="panel-card p-4 text-xs"
      style="border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);"
    >
      {errorMessage}
    </div>
  {:else if loading}
    <div class="panel-card p-6 text-xs" style="color: var(--muted);">Loading project logs…</div>
  {:else if entries.length === 0}
    <div class="panel-card p-6 text-center text-xs" style="color: var(--muted);">
      No log entries matched the current filters.
    </div>
  {:else}
    <div
      class="panel-card p-3 max-h-[32rem] overflow-y-auto mono-tabular text-[11px] leading-relaxed space-y-1.5"
      style="background-color: var(--bg);"
    >
      {#each entries as entry, idx (idx)}
        <div class="flex flex-wrap sm:flex-nowrap items-start gap-x-2 gap-y-0.5 min-w-0">
          <span class="shrink-0 whitespace-nowrap" style="color: var(--muted);">
            {entry.timestamp ? formatTimestamp(entry.timestamp) : '—'}
          </span>
          <span
            class="shrink-0 max-w-44 truncate rounded px-1.5 py-0.2 border text-[10px]"
            title={entry.service}
            style="background-color: var(--surface-elevated); color: var(--accent);"
          >
            {entry.service}
          </span>
          <span class="shrink-0 whitespace-nowrap uppercase text-[10px]" style={levelColor(entry.level)}>
            {entry.level}
          </span>
          <span class="min-w-0 flex-1 basis-full sm:basis-0 wrap-anywhere" style={levelColor(entry.level)}>
            {entry.line}
          </span>
        </div>
      {/each}
    </div>
  {/if}
</section>
