<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    formatTimestamp,
    isAbortError,
    listAudit,
    type AuditEntry,
    type SseSubscribe,
  } from '../lib/api';

  interface Props {
    subscribeSse: SseSubscribe;
  }

  let { subscribeSse }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  const LIMIT = 50;

  let viewState = $state<ViewState>('loading');
  let entries = $state<AuditEntry[]>([]);
  let total = $state(0);
  let offset = $state(0);
  let errorMessage = $state<string | null>(null);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  async function loadAudit(nextOffset = offset, silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const data = await listAudit(LIMIT, nextOffset, controller.signal);
      if (seq !== loadSeq) return;
      entries = data.entries;
      total = data.total;
      offset = nextOffset;
      viewState = data.entries.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) {
        return;
      }
      errorMessage = err instanceof Error ? err.message : 'Failed to load audit log.';
      viewState = 'error';
    }
  }

  function resultBadgeStyle(result: string): string {
    const normalized = result.toLowerCase();
    if (normalized === 'ok' || normalized === 'success' || normalized === 'succeeded') {
      return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
    }
    if (normalized === 'denied' || normalized === 'failed' || normalized === 'error') {
      return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
    }
    return 'background-color: var(--surface-elevated); color: var(--muted);';
  }

  function formatTarget(entry: AuditEntry): string {
    if (!entry.target_type && !entry.target_id) return '—';
    if (entry.target_type && entry.target_id) return `${entry.target_type}:${entry.target_id}`;
    return entry.target_id ?? entry.target_type ?? '—';
  }

  onMount(() => {
    void loadAudit(0);

    const unsubAudit = subscribeSse('audit.created', () => {
      if (offset === 0) {
        void loadAudit(0, true);
      }
    });

    return () => {
      activeController?.abort();
      unsubAudit();
    };
  });
</script>

<section class="space-y-6" aria-labelledby="audit-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="audit-heading" class="text-xl font-semibold tracking-tight">Audit Log</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Append-only record of authentication, system checks, and job lifecycle events.
      </p>
    </div>

    <button
      type="button"
      class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
      onclick={() => loadAudit(offset)}
      disabled={viewState === 'loading'}
    >
      Refresh
    </button>
  </header>

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true" aria-label="Loading audit log">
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
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load audit log</h2>
      <p class="mt-1 text-sm">{errorMessage}</p>
      <button
        type="button"
        class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium"
        onclick={() => loadAudit(offset)}
      >
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center space-y-2">
      <h2 class="text-base font-medium">No audit entries found</h2>
      <p class="text-sm" style="color: var(--muted);">
        Administrative actions will appear here as they occur.
      </p>
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Audit log table">
        <table class="w-full text-left border-collapse text-sm">
          <thead>
            <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
              <th class="py-3 px-4 font-medium">Timestamp</th>
              <th class="py-3 px-4 font-medium">Actor</th>
              <th class="py-3 px-4 font-medium">Action</th>
              <th class="py-3 px-4 font-medium">Target</th>
              <th class="py-3 px-4 font-medium">Result</th>
              <th class="py-3 px-4 font-medium">Request ID</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            {#each entries as entry (entry.id)}
              <tr class="table-row">
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTimestamp(entry.created_at)}
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-xs">
                  <span class="font-medium">{entry.actor}</span>
                  <span
                    class="ml-1.5 rounded px-1.5 py-0.5 text-[11px] border whitespace-nowrap shrink-0"
                    style="background-color: var(--surface-elevated); color: var(--muted);"
                  >
                    {entry.actor_type}
                  </span>
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs font-medium">
                  {entry.action}
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTarget(entry)}
                </td>
                <td class="py-3 px-4 whitespace-nowrap">
                  <span
                    class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
                    style={resultBadgeStyle(entry.result)}
                  >
                    {entry.result}
                  </span>
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {entry.request_id}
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
            Showing {offset + 1}–{Math.min(offset + entries.length, total)} of {total}
          </span>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-50"
              disabled={offset === 0}
              onclick={() => loadAudit(Math.max(0, offset - LIMIT))}
            >
              Previous
            </button>
            <button
              type="button"
              class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-50"
              disabled={offset + LIMIT >= total}
              onclick={() => loadAudit(offset + LIMIT)}
            >
              Next
            </button>
          </div>
        </div>
      {/if}
    </div>
  {/if}
</section>
