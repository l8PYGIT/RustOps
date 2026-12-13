<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    createBackup,
    createCleanupPlan,
    executeCleanupPlan,
    formatBytes,
    formatTimestamp,
    isAbortError,
    listBackups,
    verifyBackupRestore,
    type BackupView,
    type CleanupPlanView,
  } from '../lib/api';

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  let viewState = $state<ViewState>('loading');
  let backups = $state<BackupView[]>([]);
  let activePlan = $state<CleanupPlanView | null>(null);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);
  let busy = $state(false);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  async function loadBackups(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const data = await listBackups(controller.signal);
      if (seq !== loadSeq) return;
      backups = data.backups;
      viewState = data.backups.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load backups.';
      viewState = 'error';
    }
  }

  async function handleCreateBackup() {
    if (busy) return;
    busy = true;
    feedback = null;
    try {
      const res = await createBackup();
      feedback = {
        kind: 'ok',
        text: `Online backup created (${formatBytes(res.backup.size_bytes)}, sha256 ${res.backup.sha256_hex.slice(0, 12)}).`,
      };
      await loadBackups(true);
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Backup failed.' };
    } finally {
      busy = false;
    }
  }

  async function handleVerify(id: string) {
    busy = true;
    feedback = null;
    try {
      const res = await verifyBackupRestore(id);
      feedback = { kind: 'ok', text: res.detail };
      await loadBackups(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Restore drill failed.',
      };
    } finally {
      busy = false;
    }
  }

  async function handlePlanCleanup() {
    busy = true;
    feedback = null;
    try {
      const res = await createCleanupPlan();
      activePlan = res.plan;
      feedback = {
        kind: 'ok',
        text: `Dry-run plan ${res.plan.id} ready (${res.plan.items.length} candidate item(s), ${formatBytes(res.plan.estimated_bytes)}).`,
      };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed generating cleanup plan.',
      };
    } finally {
      busy = false;
    }
  }

  async function handleExecuteCleanup() {
    if (!activePlan || busy) return;
    busy = true;
    feedback = null;
    try {
      const res = await executeCleanupPlan(activePlan.id);
      feedback = {
        kind: 'ok',
        text: `Cleanup executed: removed ${res.removed_count} item(s), reclaimed ${formatBytes(res.reclaimed_bytes)}.`,
      };
      activePlan = null;
      await loadBackups(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Cleanup execution rejected.',
      };
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    void loadBackups();
    return () => activeController?.abort();
  });
</script>

<section class="space-y-6" aria-labelledby="backups-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="backups-heading" class="text-xl font-semibold tracking-tight">Backups & Cleanup</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        WAL-safe online SQLite snapshots, isolated restore drills, and dry-run cleanup plans.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2.5">
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-2 text-xs font-medium disabled:opacity-60"
        onclick={handlePlanCleanup}
        disabled={busy}
      >
        Dry-Run Cleanup Plan
      </button>
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
        onclick={handleCreateBackup}
        disabled={busy}
      >
        Create Online Backup
      </button>
    </div>
  </header>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-md border px-4 py-3 text-sm tabular-nums"
      style={feedback.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
        : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
    >
      {feedback.text}
    </div>
  {/if}

  {#if activePlan}
    <div class="panel-card p-5 space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 class="text-sm font-semibold">Dry-Run Cleanup Plan</h2>
          <p class="text-xs mono-tabular" style="color: var(--muted);">
            Expires: {formatTimestamp(activePlan.expires_at)} · Est. reclaim: {formatBytes(activePlan.estimated_bytes)}
          </p>
        </div>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
            onclick={() => (activePlan = null)}
          >
            Dismiss
          </button>
          <button
            type="button"
            class="btn-primary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
            disabled={busy || activePlan.items.length === 0}
            onclick={handleExecuteCleanup}
          >
            Confirm Execute
          </button>
        </div>
      </div>
      {#if activePlan.items.length === 0}
        <p class="text-xs" style="color: var(--muted);">No stale files eligible for safe cleanup.</p>
      {:else}
        <ul class="space-y-1 text-xs">
          {#each activePlan.items as item (item.id)}
            <li class="mono-tabular wrap-anywhere">
              [{item.risk}] {item.path_or_target} ({formatBytes(item.estimated_bytes)}) — {item.reason}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
      {#each [1, 2, 3] as row (row)}
        <div class="h-8 rounded" style="background-color: var(--surface-elevated);"></div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load backups</h2>
      <p class="mt-1 text-sm">{errorMessage}</p>
      <button type="button" class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium" onclick={() => loadBackups()}>
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center space-y-2">
      <h2 class="text-base font-medium">No backups recorded yet</h2>
      <p class="text-sm" style="color: var(--muted);">
        Create an online WAL-safe SQLite snapshot and verify it with an isolated restore drill.
      </p>
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Backups table">
        <table class="w-full text-left border-collapse text-sm">
          <thead>
            <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
              <th class="py-3 px-4 font-medium">Target</th>
              <th class="py-3 px-4 font-medium">Size</th>
              <th class="py-3 px-4 font-medium">SHA-256</th>
              <th class="py-3 px-4 font-medium">Restore Drill</th>
              <th class="py-3 px-4 font-medium">Created</th>
              <th class="py-3 px-4 font-medium text-right">Action</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            {#each backups as b (b.id)}
              <tr class="table-row">
                <td class="py-3 px-4">
                  <div class="font-medium text-xs">{b.target_name}</div>
                  <div class="mono-tabular text-[11px]" style="color: var(--muted);">{b.kind}</div>
                </td>
                <td class="py-3 px-4 whitespace-nowrap tabular-nums text-xs">{formatBytes(b.size_bytes)}</td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {b.sha256_hex.slice(0, 16)}…
                </td>
                <td class="py-3 px-4 whitespace-nowrap">
                  <span
                    class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
                    style={b.restore_verified
                      ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                      : 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);'}
                  >
                    {b.restore_verified ? 'Verified' : 'Unverified'}
                  </span>
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTimestamp(b.created_at)}
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-right">
                  <button
                    type="button"
                    class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                    disabled={busy}
                    onclick={() => handleVerify(b.id)}
                  >
                    Verify Restore
                  </button>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </div>
  {/if}
</section>
