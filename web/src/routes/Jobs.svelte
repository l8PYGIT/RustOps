<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    cancelJob,
    formatTimestamp,
    isAbortError,
    listJobs,
    runSystemCheck,
    type JobRecord,
    type JobState,
    type SseStatus,
    type SseSubscribe,
  } from '../lib/api';

  interface Props {
    sseStatus: SseStatus;
    subscribeSse: SseSubscribe;
  }

  let { sseStatus, subscribeSse }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  const LIMIT = 50;

  let viewState = $state<ViewState>('loading');
  let jobs = $state<JobRecord[]>([]);
  let total = $state(0);
  let offset = $state(0);
  let errorMessage = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let cancellingIds = $state<Record<string, boolean>>({});
  let expandedSummaryIds = $state<Record<string, boolean>>({});
  let triggeringCheck = $state(false);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  async function loadJobs(nextOffset = offset, silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const data = await listJobs(LIMIT, nextOffset, controller.signal);
      if (seq !== loadSeq) return;
      jobs = data.jobs;
      total = data.total;
      offset = nextOffset;
      viewState = data.jobs.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) {
        return;
      }
      errorMessage = err instanceof Error ? err.message : 'Failed to load jobs.';
      viewState = 'error';
    }
  }

  function toggleSummary(jobId: string) {
    expandedSummaryIds = {
      ...expandedSummaryIds,
      [jobId]: !expandedSummaryIds[jobId],
    };
  }

  function isCancellable(state: JobState): boolean {
    return state === 'queued' || state === 'leased' || state === 'running';
  }

  async function handleCancel(jobId: string) {
    if (cancellingIds[jobId]) return;
    cancellingIds = { ...cancellingIds, [jobId]: true };
    actionError = null;

    try {
      const res = await cancelJob(jobId);
      if (res?.job) {
        mergeJobUpdate(res.job);
      } else {
        await loadJobs(offset, true);
      }
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) {
        return;
      }
      actionError = err instanceof Error ? err.message : `Failed to cancel job ${jobId}.`;
    } finally {
      const next = { ...cancellingIds };
      delete next[jobId];
      cancellingIds = next;
    }
  }

  async function handleRunCheck() {
    if (triggeringCheck) return;
    triggeringCheck = true;
    actionError = null;
    try {
      await runSystemCheck();
      if (offset !== 0) {
        await loadJobs(0, false);
      } else {
        await loadJobs(0, true);
      }
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) {
        return;
      }
      actionError = err instanceof Error ? err.message : 'Failed to enqueue system check.';
    } finally {
      triggeringCheck = false;
    }
  }

  function mergeJobUpdate(incoming: JobRecord) {
    const idx = jobs.findIndex((j) => j.id === incoming.id);
    if (idx !== -1) {
      const copy = [...jobs];
      copy[idx] = incoming;
      jobs = copy;
      viewState = 'synced';
    } else if (offset === 0) {
      jobs = [incoming, ...jobs].slice(0, LIMIT);
      total = total + 1;
      viewState = 'synced';
    } else {
      void loadJobs(offset, true);
    }
  }

  function badgeStyle(state: JobState): string {
    switch (state) {
      case 'succeeded':
        return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
      case 'failed':
        return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
      case 'running':
      case 'leased':
      case 'reconciling':
        return 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);';
      case 'queued':
      case 'cancelled':
      default:
        return 'background-color: var(--surface-elevated); color: var(--muted);';
    }
  }

  function formatSummary(job: JobRecord): string {
    if (job.error_message) return job.error_message;
    if (job.result_json === null || job.result_json === undefined) return '—';
    try {
      const parsed =
        typeof job.result_json === 'string'
          ? (JSON.parse(job.result_json) as Record<string, unknown>)
          : (job.result_json as Record<string, unknown>);
      if (parsed && typeof parsed === 'object') {
        const version = parsed.agent_version;
        const host = parsed.host as { hostname?: string } | undefined;
        if (typeof version === 'string' && host?.hostname) {
          return `agent ${version} · ${host.hostname}`;
        }
        return JSON.stringify(parsed);
      }
      return String(job.result_json);
    } catch {
      return String(job.result_json);
    }
  }

  onMount(() => {
    void loadJobs(0);

    const unsubJobs = subscribeSse('job.updated', (rawData) => {
      try {
        const parsed = JSON.parse(rawData) as
          | JobRecord
          | { job?: JobRecord; id?: string; job_id?: string };
        const candidate = 'job' in parsed && parsed.job ? parsed.job : (parsed as JobRecord);
        if (candidate && candidate.id && candidate.state && candidate.kind) {
          mergeJobUpdate(candidate);
        } else {
          void loadJobs(offset, true);
        }
      } catch {
        void loadJobs(offset, true);
      }
    });

    return () => {
      activeController?.abort();
      unsubJobs();
    };
  });
</script>

<section class="space-y-6" aria-labelledby="jobs-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <div class="flex items-center gap-3">
        <h1 id="jobs-heading" class="text-xl font-semibold tracking-tight">Jobs</h1>
        <span
          data-testid="sse-status"
          class="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
          style={sseStatus === 'connected'
            ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
            : sseStatus === 'reconnecting'
              ? 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);'
              : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
        >
          <span
            class="h-1.5 w-1.5 rounded-full"
            style={`background-color: ${sseStatus === 'connected' ? 'var(--ok)' : sseStatus === 'reconnecting' ? 'var(--warn)' : 'var(--err)'};`}
          ></span>
          {sseStatus === 'connected'
            ? 'Connected'
            : sseStatus === 'reconnecting'
              ? 'Reconnecting'
              : 'Disconnected'}
        </span>
      </div>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Durable operation queue with live SSE updates.
      </p>
    </div>

    <div class="flex items-center gap-2.5">
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
        onclick={() => loadJobs(offset)}
        disabled={viewState === 'loading'}
      >
        Refresh
      </button>
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
        onclick={handleRunCheck}
        disabled={triggeringCheck}
      >
        {triggeringCheck ? 'Starting check…' : 'Run System Check'}
      </button>
    </div>
  </header>

  {#if actionError}
    <div
      role="alert"
      class="rounded-md border px-4 py-3 text-sm"
      style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
    >
      {actionError}
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true" aria-label="Loading jobs">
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
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load jobs</h2>
      <p class="mt-1 text-sm">{errorMessage}</p>
      <button
        type="button"
        class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium"
        onclick={() => loadJobs(offset)}
      >
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center space-y-3">
      <h2 class="text-base font-medium">No jobs recorded yet</h2>
      <p class="text-sm" style="color: var(--muted);">
        Run a system check from Overview or right here to enqueue your first durable job.
      </p>
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium"
        onclick={handleRunCheck}
        disabled={triggeringCheck}
      >
        {triggeringCheck ? 'Starting check…' : 'Run System Check'}
      </button>
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Jobs table">
        <table class="w-full text-left border-collapse text-sm">
          <thead>
            <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
              <th class="py-3 px-4 font-medium">Kind</th>
              <th class="py-3 px-4 font-medium">State</th>
              <th class="py-3 px-4 font-medium">Attempts</th>
              <th class="py-3 px-4 font-medium">Actor</th>
              <th class="py-3 px-4 font-medium">Created</th>
              <th class="py-3 px-4 font-medium">Finished</th>
              <th class="py-3 px-4 font-medium">Summary</th>
              <th class="py-3 px-4 font-medium text-right">Actions</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            {#each jobs as job (job.id)}
              {@const summary = formatSummary(job)}
              {@const isExpanded = Boolean(expandedSummaryIds[job.id])}
              <tr class="table-row">
                <td class="py-3 px-4 whitespace-nowrap">
                  <div class="mono-tabular font-medium text-xs">{job.kind}</div>
                  <div class="mono-tabular text-[11px]" style="color: var(--muted);">{job.id}</div>
                </td>
                <td class="py-3 px-4 whitespace-nowrap">
                  <span
                    class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
                    style={badgeStyle(job.state)}
                  >
                    {job.state}
                  </span>
                </td>
                <td class="py-3 px-4 whitespace-nowrap tabular-nums text-xs">
                  {job.attempts} / {job.max_attempts}
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-xs">{job.created_by}</td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTimestamp(job.created_at)}
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTimestamp(job.finished_at)}
                </td>
                <td class="py-3 px-4 text-xs max-w-xs">
                  {#if summary.length > 48}
                    <button
                      type="button"
                      class={`text-left w-full rounded-sm ${isExpanded ? 'wrap-anywhere whitespace-normal' : 'truncate'}`}
                      aria-expanded={isExpanded}
                      title={summary}
                      onclick={() => toggleSummary(job.id)}
                    >
                      {summary}
                    </button>
                  {:else}
                    <span class="block truncate" title={summary}>{summary}</span>
                  {/if}
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-right">
                  {#if isCancellable(job.state)}
                    <button
                      type="button"
                      class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                      disabled={Boolean(cancellingIds[job.id])}
                      onclick={() => handleCancel(job.id)}
                    >
                      {cancellingIds[job.id] ? 'Cancelling…' : 'Cancel'}
                    </button>
                  {:else}
                    <span class="text-xs" style="color: var(--muted);">—</span>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>

      {#if total > LIMIT || offset > 0}
        <div
          class="flex items-center justify-between border-t px-4 py-3 text-xs tabular-nums"
          style="color: var(--muted);"
        >
          <span>
            Showing {offset + 1}–{Math.min(offset + jobs.length, total)} of {total}
          </span>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-50"
              disabled={offset === 0}
              onclick={() => loadJobs(Math.max(0, offset - LIMIT))}
            >
              Previous
            </button>
            <button
              type="button"
              class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-50"
              disabled={offset + LIMIT >= total}
              onclick={() => loadJobs(offset + LIMIT)}
            >
              Next
            </button>
          </div>
        </div>
      {/if}
    </div>
  {/if}
</section>
