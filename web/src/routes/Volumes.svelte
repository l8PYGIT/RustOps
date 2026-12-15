<script lang="ts">
  import { onMount } from 'svelte';
  import {
    backupVolume,
    formatBytes,
    formatCount,
    formatTimestamp,
    isAbortError,
    listVolumes,
    middleTruncate,
    migrateVolume,
    previewVolumeCleanup,
    pruneOrphanedVolumes,
    restoreVolume,
    type DockerVolumeInfo,
    type VolumeBackupInfo,
    type VolumeCleanupPreview,
  } from '../lib/api';

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';
  let viewState = $state<ViewState>('loading');
  let volumes = $state<DockerVolumeInfo[]>([]);
  let backups = $state<VolumeBackupInfo[]>([]);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);
  let busyVol = $state<string | null>(null);

  // Cleanup preview dialog
  let cleanupDialog = $state<HTMLDialogElement | null>(null);
  let cleanupPreview = $state<VolumeCleanupPreview | null>(null);
  let selectedPrune = $state<Record<string, boolean>>({});
  let confirmPruneText = $state('');
  let pruning = $state(false);

  // Migrate dialog
  let migrateDialog = $state<HTMLDialogElement | null>(null);
  let migrateSource = $state('');
  let migrateTarget = $state('');
  let migrating = $state(false);

  let controller: AbortController | null = null;
  const PAGE_SIZE = 50;
  let currentPage = $state(1);

  let totalPages = $derived(Math.max(1, Math.ceil(volumes.length / PAGE_SIZE)));
  let visibleVolumes = $derived(
    volumes.slice((currentPage - 1) * PAGE_SIZE, currentPage * PAGE_SIZE),
  );

  async function loadAll(silent = false) {
    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }
    try {
      const res = await listVolumes(ctrl.signal);
      if (ctrl.signal.aborted) return;
      volumes = res.volumes;
      backups = res.backups;
      currentPage = 1;
      viewState = volumes.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err)) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load Docker volumes';
      viewState = 'error';
    }
  }

  async function handleBackup(vol: DockerVolumeInfo) {
    if (busyVol) return;
    busyVol = vol.name;
    feedback = null;
    try {
      const info = await backupVolume(vol.name, vol.project_slug);
      feedback = {
        kind: 'ok',
        text: `Created backup ${info.filename} (${formatBytes(info.size_bytes)})`,
      };
      await loadAll(true);
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Backup failed' };
    } finally {
      busyVol = null;
    }
  }

  async function handleRestore(b: VolumeBackupInfo) {
    if (busyVol) return;
    busyVol = b.volume_name;
    feedback = null;
    try {
      const res = await restoreVolume(b.volume_name, b.filename);
      feedback = { kind: 'ok', text: res.detail };
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Restore failed' };
    } finally {
      busyVol = null;
    }
  }

  async function openCleanupPreview() {
    feedback = null;
    confirmPruneText = '';
    try {
      const preview = await previewVolumeCleanup();
      cleanupPreview = preview;
      const map: Record<string, boolean> = {};
      for (const v of preview.orphaned_volumes) {
        map[v.name] = true;
      }
      selectedPrune = map;
      cleanupDialog?.showModal();
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed loading cleanup preview',
      };
    }
  }

  async function handlePruneConfirm() {
    if (pruning || confirmPruneText.trim().toUpperCase() !== 'PRUNE') return;
    const names = Object.entries(selectedPrune)
      .filter(([, checked]) => checked)
      .map(([n]) => n);
    if (names.length === 0) return;
    pruning = true;
    try {
      const res = await pruneOrphanedVolumes(names, true);
      cleanupDialog?.close();
      feedback = {
        kind: 'ok',
        text: `Removed ${res.removed.length} orphaned volume(s), reclaimed ${formatBytes(res.reclaimed_bytes)} (${res.skipped_protected.length} protected skipped).`,
      };
      await loadAll(true);
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Prune failed' };
    } finally {
      pruning = false;
    }
  }

  async function handleMigrateConfirm() {
    if (migrating || !migrateSource || !migrateTarget.trim()) return;
    migrating = true;
    try {
      const res = await migrateVolume(migrateSource, migrateTarget.trim());
      migrateDialog?.close();
      feedback = { kind: 'ok', text: res.detail };
      await loadAll(true);
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Migration failed' };
    } finally {
      migrating = false;
    }
  }

  onMount(() => {
    void loadAll();
    return () => controller?.abort();
  });
</script>

<div class="space-y-6">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div>
      <h1 class="text-xl font-semibold tracking-tight">Volumes &amp; Storage</h1>
      <p class="text-xs mt-1" style="color: var(--muted);">
        Persistent database and application volumes are protected from automatic deletion during
        redeployment. Inspect ownership, usage, backups, and orphaned cleanup safely.
      </p>
    </div>
    <div class="flex items-center gap-2">
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
        onclick={openCleanupPreview}
      >
        Cleanup Preview
      </button>
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
        onclick={() => loadAll(true)}
      >
        Refresh
      </button>
    </div>
  </div>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="panel-card px-4 py-3 text-xs"
      style={feedback.kind === 'ok'
        ? 'border-color: var(--ok-border); background-color: var(--ok-bg); color: var(--ok);'
        : 'border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);'}
    >
      {feedback.text}
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="panel-card p-6 text-xs" style="color: var(--muted);">Scanning Docker volumes…</div>
  {:else if viewState === 'error'}
    <div class="panel-card p-5 space-y-2" style="border-color: var(--err-border); background-color: var(--err-bg);">
      <div class="text-xs font-semibold" style="color: var(--err);">Unable to load volumes</div>
      <p class="text-xs">{errorMessage}</p>
      <button type="button" class="btn-secondary rounded px-3 py-1 text-xs" onclick={() => loadAll()}>
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center text-xs" style="color: var(--muted);">
      No Docker volumes found on this host.
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Docker volumes table">
        <table class="w-full text-left border-collapse text-xs">
          <thead>
            <tr class="border-b" style="background-color: var(--surface-elevated);">
              <th class="px-4 py-2.5 font-medium">Volume</th>
              <th class="px-4 py-2.5 font-medium">Project</th>
              <th class="px-4 py-2.5 font-medium">Attached / Mounts</th>
              <th class="px-4 py-2.5 font-medium">Size</th>
              <th class="px-4 py-2.5 font-medium">Status &amp; Backups</th>
              <th class="px-4 py-2.5 font-medium text-right">Actions</th>
            </tr>
          </thead>
          <tbody>
            {#each visibleVolumes as vol (vol.name)}
              <tr class="table-row border-b last:border-b-0">
                <td class="px-4 py-3 align-top max-w-[16rem]">
                  <div class="font-medium mono-tabular wrap-anywhere" title={vol.name}>
                    {middleTruncate(vol.name, 38)}
                  </div>
                  {#if vol.created_at && formatTimestamp(vol.created_at) !== '—'}
                    <div class="text-[11px] mono-tabular" style="color: var(--muted);">
                      Created {formatTimestamp(vol.created_at)}
                    </div>
                  {/if}
                </td>
                <td class="px-4 py-3 align-top mono-tabular max-w-[11rem] wrap-anywhere" title={vol.project_slug ?? undefined}>
                  {vol.project_slug ? middleTruncate(vol.project_slug, 28) : '—'}
                </td>
                <td class="px-4 py-3 align-top max-w-[16rem]">
                  {#if vol.attached_containers.length > 0}
                    <div class="mono-tabular wrap-anywhere" title={vol.attached_containers.join(', ')}>
                      {vol.attached_containers.length > 2
                        ? `${vol.attached_containers.slice(0, 2).map((c) => middleTruncate(c, 28)).join(', ')} +${vol.attached_containers.length - 2}`
                        : vol.attached_containers.map((c) => middleTruncate(c, 34)).join(', ')}
                    </div>
                    {#if vol.mount_paths.length > 0}
                      <div class="text-[11px] mono-tabular wrap-anywhere" style="color: var(--muted);">
                        {vol.mount_paths.join(', ')}
                      </div>
                    {/if}
                  {:else}
                    <span style="color: var(--muted);">Detached</span>
                  {/if}
                </td>
                <td class="px-4 py-3 align-top mono-tabular whitespace-nowrap">
                  {vol.size_bytes !== null ? formatBytes(vol.size_bytes) : '—'}
                </td>
                <td class="px-4 py-3 align-top space-y-1 whitespace-nowrap">
                  <div class="flex flex-wrap gap-1">
                    {#if vol.persistent_protected}
                      <span
                        class="rounded-full border px-2 py-0.5 text-[10px] font-medium whitespace-nowrap"
                        style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
                      >
                        Protected
                      </span>
                    {/if}
                    {#if vol.orphaned}
                      <span
                        class="rounded-full border px-2 py-0.5 text-[10px] font-medium whitespace-nowrap"
                        style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
                      >
                        Orphaned
                      </span>
                    {/if}
                  </div>
                  <div class="text-[11px] mono-tabular" style="color: var(--muted);">
                    {formatCount(vol.backup_count)} backup{vol.backup_count === 1 ? '' : 's'}
                  </div>
                </td>
                <td class="px-4 py-3 align-top text-right whitespace-nowrap space-x-1.5">
                  <button
                    type="button"
                    class="btn-secondary rounded px-2.5 py-1 text-xs disabled:opacity-60"
                    disabled={busyVol !== null}
                    onclick={() => handleBackup(vol)}
                  >
                    {busyVol === vol.name ? 'Working…' : 'Backup'}
                  </button>
                  <button
                    type="button"
                    class="btn-secondary rounded px-2.5 py-1 text-xs"
                    onclick={() => {
                      migrateSource = vol.name;
                      migrateTarget = `${vol.name}_migrated`;
                      migrateDialog?.showModal();
                    }}
                  >
                    Migrate
                  </button>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if totalPages > 1}
        <div class="flex flex-wrap items-center justify-between gap-2 border-t px-4 py-2.5 text-xs" style="color: var(--muted);">
          <span class="mono-tabular">
            Showing {formatCount((currentPage - 1) * PAGE_SIZE + 1)}–{formatCount(Math.min(currentPage * PAGE_SIZE, volumes.length))} of {formatCount(volumes.length)} volumes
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

    {#if backups.length > 0}
      <div class="panel-card p-4 space-y-2.5">
        <h2 class="text-sm font-semibold">Volume Backups</h2>
        <div class="space-y-2 text-xs">
          {#each backups as b (b.filename)}
            <div class="flex flex-wrap items-center justify-between gap-2 rounded border px-3 py-2 min-w-0">
              <div class="mono-tabular min-w-0 flex-1 wrap-anywhere" title={b.filename}>
                <span class="font-medium">{middleTruncate(b.filename, 48)}</span>
                <span style="color: var(--muted);"> ({formatBytes(b.size_bytes)})</span>
              </div>
              <button
                type="button"
                class="btn-secondary rounded px-2.5 py-1 text-xs shrink-0 disabled:opacity-60"
                disabled={busyVol !== null}
                title={`Restore to ${b.volume_name}`}
                onclick={() => handleRestore(b)}
              >
                Restore to {middleTruncate(b.volume_name, 24)}
              </button>
            </div>
          {/each}
        </div>
      </div>
    {/if}
  {/if}
</div>

<!-- Cleanup Preview Confirmation Dialog -->
<dialog bind:this={cleanupDialog} class="ro-modal" aria-labelledby="cleanup-title">
  <div class="flex items-center justify-between gap-3 px-5 py-3.5 border-b">
    <h1 id="cleanup-title" class="text-sm font-semibold">Orphaned Volume Cleanup Preview</h1>
    <form method="dialog">
      <button type="submit" class="btn-secondary rounded px-2.5 py-1 text-xs">Cancel</button>
    </form>
  </div>
  <div class="p-5 space-y-4 text-xs overflow-y-auto">
    {#if cleanupPreview}
      <div class="flex flex-wrap items-center justify-between gap-2 rounded border p-3" style="background-color: var(--surface-elevated);">
        <span>Estimated reclaimable space: <strong class="mono-tabular">{formatBytes(cleanupPreview.reclaimable_bytes)}</strong></span>
        <span style="color: var(--muted);">{cleanupPreview.protected_skipped_count} protected persistent volumes skipped</span>
      </div>

      {#if cleanupPreview.orphaned_volumes.length === 0}
        <p style="color: var(--muted);">No safe-to-delete orphaned volumes found.</p>
      {:else}
        <div class="space-y-1.5">
          {#each cleanupPreview.orphaned_volumes as v (v.name)}
            <label class="flex items-center justify-between gap-2 rounded border px-3 py-2">
              <span class="inline-flex items-center gap-2 mono-tabular">
                <input type="checkbox" bind:checked={selectedPrune[v.name]} />
                <span>{v.name}</span>
              </span>
              <span class="mono-tabular" style="color: var(--muted);">
                {v.size_bytes !== null ? formatBytes(v.size_bytes) : '—'}
              </span>
            </label>
          {/each}
        </div>

        <label class="block space-y-1">
          <span style="color: var(--muted);">Type <strong class="mono-tabular">PRUNE</strong> to confirm permanent deletion of selected orphaned volumes:</span>
          <input type="text" class="field-input mono-tabular" bind:value={confirmPruneText} placeholder="PRUNE" />
        </label>

        <div class="flex justify-end gap-2">
          <button
            type="button"
            class="btn-primary rounded px-3.5 py-1.5 text-xs font-medium disabled:opacity-50"
            style="background-color: var(--err);"
            disabled={pruning || confirmPruneText.trim().toUpperCase() !== 'PRUNE'}
            onclick={handlePruneConfirm}
          >
            {pruning ? 'Pruning…' : 'Delete Selected Orphaned Volumes'}
          </button>
        </div>
      {/if}
    {/if}
  </div>
</dialog>

<!-- Migrate Volume Dialog -->
<dialog bind:this={migrateDialog} class="ro-modal" aria-labelledby="migrate-vol-title">
  <div class="flex items-center justify-between gap-3 px-5 py-3.5 border-b">
    <h1 id="migrate-vol-title" class="text-sm font-semibold">Migrate Volume Data</h1>
    <form method="dialog">
      <button type="submit" class="btn-secondary rounded px-2.5 py-1 text-xs">Cancel</button>
    </form>
  </div>
  <div class="p-5 space-y-3 text-xs">
    <p style="color: var(--muted);">
      Copies all files from <strong class="mono-tabular">{migrateSource}</strong> into a target named
      volume while preserving the source volume untouched.
    </p>
    <label class="block space-y-1">
      <span style="color: var(--muted);">Target Volume Name</span>
      <input type="text" class="field-input mono-tabular" bind:value={migrateTarget} />
    </label>
    <div class="flex justify-end">
      <button
        type="button"
        class="btn-primary rounded px-3.5 py-1.5 text-xs font-medium disabled:opacity-60"
        disabled={migrating || !migrateTarget.trim()}
        onclick={handleMigrateConfirm}
      >
        {migrating ? 'Migrating…' : 'Start Volume Copy'}
      </button>
    </div>
  </div>
</dialog>
