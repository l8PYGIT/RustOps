<script lang="ts">
  import { onMount } from 'svelte';
  import ActionMenu, { type ActionMenuItem } from '../lib/ActionMenu.svelte';
  import SlideDrawer from '../lib/SlideDrawer.svelte';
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
  let searchQuery = $state('');
  let selectedVolumeName = $state<string | null>(null);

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

  let filteredVolumes = $derived.by(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return volumes;
    return volumes.filter((v) =>
      [
        v.name,
        v.project_slug ?? '',
        ...v.attached_containers,
        ...v.mount_paths,
        v.orphaned ? 'orphaned' : '',
        v.persistent_protected ? 'protected' : '',
      ]
        .join(' ')
        .toLowerCase()
        .includes(q),
    );
  });

  let totalPages = $derived(Math.max(1, Math.ceil(filteredVolumes.length / PAGE_SIZE)));
  let visibleVolumes = $derived(
    filteredVolumes.slice((currentPage - 1) * PAGE_SIZE, currentPage * PAGE_SIZE),
  );
  let selectedVolume = $derived(
    selectedVolumeName ? (volumes.find((v) => v.name === selectedVolumeName) ?? null) : null,
  );
  let selectedVolumeBackups = $derived(
    selectedVolume ? backups.filter((b) => b.volume_name === selectedVolume.name) : [],
  );

  function volumeStatusColor(vol: DockerVolumeInfo): string {
    if (vol.orphaned) return 'var(--warn)';
    if (vol.attached_containers.length > 0 || vol.persistent_protected) return 'var(--ok)';
    return 'var(--muted)';
  }

  function volumeStatusLabel(vol: DockerVolumeInfo): string {
    if (vol.orphaned) return 'Orphaned';
    if (vol.attached_containers.length > 0) return 'Mounted';
    return 'Detached';
  }

  function openMigrateFor(vol: DockerVolumeInfo) {
    migrateSource = vol.name;
    migrateTarget = `${vol.name}_migrated`;
    migrateDialog?.showModal();
  }

  function buildVolumeMenu(vol: DockerVolumeInfo): ActionMenuItem[] {
    return [
      {
        id: 'inspect',
        label: 'Inspect volume',
        onSelect: () => {
          selectedVolumeName = vol.name;
        },
      },
      {
        id: 'backup',
        label: busyVol === vol.name ? 'Backing up…' : 'Create backup',
        dividerBefore: true,
        disabled: busyVol !== null,
        onSelect: () => void handleBackup(vol),
      },
      {
        id: 'migrate',
        label: 'Migrate data…',
        onSelect: () => openMigrateFor(vol),
      },
    ];
  }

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

  $effect(() => {
    const _q = searchQuery;
    void _q;
    currentPage = 1;
  });

  onMount(() => {
    void loadAll();
    return () => controller?.abort();
  });
</script>

<div class="space-y-6">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div>
      <div class="flex flex-wrap items-center gap-2">
        <h1 class="text-xl font-semibold tracking-tight">Volumes &amp; Storage</h1>
        {#if volumes.length > 0}
          <span
            class="rounded-full border px-2 py-0.5 text-[11px] mono-tabular"
            style="background-color: var(--surface); border-color: var(--border); color: var(--muted);"
          >
            {formatCount(volumes.length)} {volumes.length === 1 ? 'volume' : 'volumes'}
          </span>
        {/if}
      </div>
      <p class="text-xs mt-1" style="color: var(--muted);">
        Persistent database and application volumes are protected during redeployment. Click any
        volume tile to inspect mounts, backups, and migration controls.
      </p>
    </div>
    <div class="flex items-center gap-2 shrink-0">
      <button
        type="button"
        class="btn-secondary h-8 rounded-md px-3 text-xs font-medium whitespace-nowrap"
        onclick={openCleanupPreview}
      >
        Cleanup Preview
      </button>
      <button
        type="button"
        class="btn-secondary h-8 rounded-md px-3 text-xs font-medium whitespace-nowrap"
        onclick={() => loadAll(true)}
      >
        Refresh
      </button>
    </div>
  </div>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-xl border px-4 py-3 text-xs flex items-center justify-between gap-3 wrap-anywhere"
      style={feedback.kind === 'ok'
        ? 'border-color: var(--ok-border); background-color: var(--ok-bg); color: var(--ok);'
        : 'border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);'}
    >
      <span>{feedback.text}</span>
      <button type="button" class="underline text-xs shrink-0" onclick={() => (feedback = null)}>
        Dismiss
      </button>
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="rw-canvas p-5">
      <div class="rw-grid">
        {#each [1, 2, 3] as idx (idx)}
          <div class="rw-tile p-4 space-y-3 animate-pulse">
            <div class="h-4 w-36 rounded" style="background-color: var(--surface-elevated);"></div>
            <div class="h-3 w-24 rounded" style="background-color: var(--surface-elevated);"></div>
            <div class="h-3 w-full rounded" style="background-color: var(--surface-elevated);"></div>
          </div>
        {/each}
      </div>
    </div>
  {:else if viewState === 'error'}
    <div class="panel-card p-5 space-y-2" style="border-color: var(--err-border); background-color: var(--err-bg);">
      <div class="text-xs font-semibold" style="color: var(--err);">Unable to load volumes</div>
      <p class="text-xs wrap-anywhere">{errorMessage}</p>
      <button type="button" class="btn-secondary rounded px-3 py-1 text-xs" onclick={() => loadAll()}>
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="rw-canvas p-10 text-center space-y-1.5">
      <div class="text-sm font-medium">No Docker volumes found on this host</div>
      <p class="text-xs" style="color: var(--muted);">
        Volumes created by projects, databases, and managed Redis instances will appear here.
      </p>
    </div>
  {:else}
    <div class="rw-canvas p-4 sm:p-5 space-y-4">
      <div class="flex flex-wrap items-center justify-between gap-2.5 text-xs">
        <span class="text-[11px] mono-tabular" style="color: var(--muted);">
          {formatCount(volumes.filter((v) => v.persistent_protected).length)} protected ·
          {formatCount(volumes.filter((v) => v.orphaned).length)} orphaned ·
          {formatCount(backups.length)} saved backups
        </span>

        <div class="relative w-full sm:w-64">
          <input
            type="text"
            role="searchbox"
            bind:value={searchQuery}
            placeholder="Search volumes, projects, mounts…"
            aria-label="Search Docker volumes"
            class="field-input h-8 !py-1 !pr-7 text-xs"
          />
          {#if searchQuery}
            <button
              type="button"
              class="absolute right-2 top-1/2 -translate-y-1/2 text-[11px] px-1 rounded"
              style="color: var(--muted);"
              aria-label="Clear volume search"
              onclick={() => (searchQuery = '')}
            >
              ✕
            </button>
          {/if}
        </div>
      </div>

      {#if visibleVolumes.length === 0}
        <div
          class="rounded-xl border p-8 text-center space-y-2 text-xs"
          style="background-color: var(--surface); border-color: var(--border);"
        >
          <div class="font-medium">No volumes match "{searchQuery}"</div>
          <button
            type="button"
            class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
            onclick={() => (searchQuery = '')}
          >
            Clear search
          </button>
        </div>
      {:else}
        <div class="rw-grid">
          {#each visibleVolumes as vol (vol.name)}
            {@const isSelected = selectedVolumeName === vol.name}
            <article
              class="rw-tile p-4 flex flex-col justify-between gap-3.5 min-w-0"
              data-selected={isSelected ? 'true' : 'false'}
            >
              <div class="flex items-start justify-between gap-2 min-w-0">
                <button
                  type="button"
                  class="flex items-center gap-2.5 min-w-0 flex-1 text-left"
                  onclick={() => (selectedVolumeName = isSelected ? null : vol.name)}
                >
                  <span
                    class="h-8 w-8 rounded-lg border inline-flex items-center justify-center shrink-0"
                    style={vol.orphaned
                      ? 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);'
                      : 'background-color: var(--surface-elevated); border-color: var(--border); color: var(--muted);'}
                    aria-hidden="true"
                  >
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                      <ellipse cx="12" cy="5" rx="9" ry="3" />
                      <path d="M3 5v14a9 3 0 0 0 18 0V5" />
                      <path d="M3 12a9 3 0 0 0 18 0" />
                    </svg>
                  </span>
                  <div class="min-w-0 flex-1">
                    <div class="text-xs font-semibold mono-tabular truncate" title={vol.name}>
                      {middleTruncate(vol.name, 34)}
                    </div>
                    <div
                      class="text-[11px] mono-tabular truncate"
                      style="color: var(--muted);"
                      title={vol.project_slug ?? undefined}
                    >
                      {vol.project_slug ? middleTruncate(vol.project_slug, 28) : 'Unassigned'}
                    </div>
                  </div>
                </button>

                <ActionMenu
                  label={`Actions for volume ${vol.name}`}
                  items={buildVolumeMenu(vol)}
                  disabled={busyVol !== null}
                  compact
                />
              </div>

              <button
                type="button"
                class="text-left space-y-2.5 min-w-0 w-full"
                onclick={() => (selectedVolumeName = isSelected ? null : vol.name)}
              >
                <div class="flex flex-wrap items-center gap-1.5 text-[11px] min-w-0">
                  {#if vol.mount_paths.length > 0}
                    <span
                      class="rounded px-1.5 py-0.5 border mono-tabular truncate max-w-full"
                      style="background-color: var(--bg); border-color: var(--border); color: var(--muted);"
                      title={vol.mount_paths.join(', ')}
                    >
                      {vol.mount_paths[0]}{vol.mount_paths.length > 1 ? ` +${vol.mount_paths.length - 1}` : ''}
                    </span>
                  {/if}
                  {#if vol.persistent_protected}
                    <span
                      class="rounded px-1.5 py-0.5 text-[10px] font-medium whitespace-nowrap shrink-0"
                      style="background-color: var(--ok-bg); color: var(--ok);"
                    >
                      Protected
                    </span>
                  {/if}
                  {#if vol.orphaned}
                    <span
                      class="rounded px-1.5 py-0.5 text-[10px] font-medium whitespace-nowrap shrink-0"
                      style="background-color: var(--warn-bg); color: var(--warn);"
                    >
                      Orphaned
                    </span>
                  {/if}
                </div>

                <div
                  class="pt-2.5 border-t flex items-center justify-between gap-2 text-xs min-w-0"
                  style="border-color: var(--border-subtle);"
                >
                  <span
                    class="inline-flex items-center gap-1.5 font-medium min-w-0 truncate"
                    style={`color: ${volumeStatusColor(vol)};`}
                  >
                    <span
                      class="h-2 w-2 rounded-full shrink-0"
                      style={`background-color: ${volumeStatusColor(vol)};`}
                      aria-hidden="true"
                    ></span>
                    <span>{volumeStatusLabel(vol)}</span>
                    <span class="font-normal mono-tabular" style="color: var(--muted);">
                      · {formatCount(vol.backup_count)} {vol.backup_count === 1 ? 'backup' : 'backups'}
                    </span>
                  </span>

                  <span class="text-[11px] mono-tabular whitespace-nowrap shrink-0" style="color: var(--muted);">
                    {vol.size_bytes !== null ? formatBytes(vol.size_bytes) : '—'}
                  </span>
                </div>
              </button>
            </article>
          {/each}
        </div>
      {/if}

      {#if totalPages > 1}
        <div
          class="flex flex-wrap items-center justify-between gap-2 border-t pt-3 text-xs"
          style="border-color: var(--border-subtle); color: var(--muted);"
        >
          <span class="mono-tabular">
            Showing {formatCount((currentPage - 1) * PAGE_SIZE + 1)}–{formatCount(Math.min(currentPage * PAGE_SIZE, filteredVolumes.length))} of {formatCount(filteredVolumes.length)} volumes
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
        <div class="flex items-center justify-between gap-2">
          <h2 class="text-sm font-semibold">Saved Volume Backups</h2>
          <span class="text-[11px] mono-tabular" style="color: var(--muted);">
            {formatCount(backups.length)} archive{backups.length === 1 ? '' : 's'}
          </span>
        </div>
        <div class="space-y-2 text-xs">
          {#each backups as b (b.filename)}
            <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 min-w-0" style="background-color: var(--bg);">
              <div class="mono-tabular min-w-0 flex-1 wrap-anywhere" title={b.filename}>
                <span class="font-medium">{middleTruncate(b.filename, 48)}</span>
                <span style="color: var(--muted);"> ({formatBytes(b.size_bytes)})</span>
              </div>
              <button
                type="button"
                class="btn-secondary h-7 rounded-md px-2.5 text-xs shrink-0 disabled:opacity-60"
                disabled={busyVol !== null}
                title={`Restore to ${b.volume_name}`}
                onclick={() => handleRestore(b)}
              >
                Restore to {middleTruncate(b.volume_name, 22)}
              </button>
            </div>
          {/each}
        </div>
      </div>
    {/if}
  {/if}
</div>

<!-- Railway Slide-Over Volume Inspector Drawer -->
<SlideDrawer
  open={Boolean(selectedVolume)}
  onClose={() => (selectedVolumeName = null)}
  title={selectedVolume ? middleTruncate(selectedVolume.name, 40) : ''}
  subtitle={selectedVolume?.project_slug ?? 'Unassigned volume'}
  statusColor={selectedVolume ? volumeStatusColor(selectedVolume) : null}
  badge={selectedVolume?.persistent_protected ? 'Protected' : selectedVolume?.orphaned ? 'Orphaned' : null}
  ariaLabel={selectedVolume ? `Details for volume ${selectedVolume.name}` : 'Volume details'}
>
  {#if selectedVolume}
    <div class="rounded-xl border p-4 space-y-2.5" style="background-color: var(--bg); border-color: var(--border);">
      <dl class="space-y-2">
        <div class="flex items-baseline justify-between gap-3">
          <dt class="shrink-0" style="color: var(--muted);">Full Name</dt>
          <dd class="mono-tabular wrap-anywhere text-right">{selectedVolume.name}</dd>
        </div>
        <div class="flex items-baseline justify-between gap-3">
          <dt class="shrink-0" style="color: var(--muted);">Size</dt>
          <dd class="mono-tabular font-medium">
            {selectedVolume.size_bytes !== null ? formatBytes(selectedVolume.size_bytes) : '—'}
          </dd>
        </div>
        {#if selectedVolume.created_at && formatTimestamp(selectedVolume.created_at) !== '—'}
          <div class="flex items-baseline justify-between gap-3">
            <dt class="shrink-0" style="color: var(--muted);">Created</dt>
            <dd class="mono-tabular">{formatTimestamp(selectedVolume.created_at)}</dd>
          </div>
        {/if}
      </dl>
    </div>

    <div class="grid grid-cols-2 gap-2">
      <button
        type="button"
        class="btn-primary h-8 rounded-lg text-xs font-medium disabled:opacity-60"
        disabled={busyVol !== null}
        onclick={() => selectedVolume && handleBackup(selectedVolume)}
      >
        {busyVol === selectedVolume.name ? 'Backing up…' : 'Create Backup'}
      </button>
      <button
        type="button"
        class="btn-secondary h-8 rounded-lg text-xs font-medium"
        onclick={() => selectedVolume && openMigrateFor(selectedVolume)}
      >
        Migrate Data…
      </button>
    </div>

    <div class="space-y-2">
      <div class="text-[11px] font-medium" style="color: var(--muted);">
        Attached Containers ({formatCount(selectedVolume.attached_containers.length)})
      </div>
      {#if selectedVolume.attached_containers.length === 0}
        <div class="rounded-xl border p-3" style="background-color: var(--bg); color: var(--muted);">
          Not attached to any running container.
        </div>
      {:else}
        <div class="space-y-1.5">
          {#each selectedVolume.attached_containers as c (c)}
            <div class="rounded-lg border px-3 py-2 mono-tabular wrap-anywhere" style="background-color: var(--bg);">
              {c}
            </div>
          {/each}
        </div>
      {/if}
    </div>

    {#if selectedVolume.mount_paths.length > 0}
      <div class="space-y-2">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Mount Paths</div>
        <div class="space-y-1.5">
          {#each selectedVolume.mount_paths as mp (mp)}
            <div class="rounded-lg border px-3 py-2 mono-tabular wrap-anywhere" style="background-color: var(--bg);">
              {mp}
            </div>
          {/each}
        </div>
      </div>
    {/if}

    {#if selectedVolumeBackups.length > 0}
      <div class="space-y-2">
        <div class="text-[11px] font-medium" style="color: var(--muted);">
          Volume Backups ({formatCount(selectedVolumeBackups.length)})
        </div>
        <div class="space-y-2">
          {#each selectedVolumeBackups as b (b.filename)}
            <div class="rounded-xl border p-3 flex items-center justify-between gap-2" style="background-color: var(--bg);">
              <div class="min-w-0 flex-1 mono-tabular">
                <div class="truncate font-medium" title={b.filename}>{middleTruncate(b.filename, 30)}</div>
                <div class="text-[11px]" style="color: var(--muted);">{formatBytes(b.size_bytes)}</div>
              </div>
              <button
                type="button"
                class="btn-secondary h-7 rounded-md px-2.5 text-xs shrink-0 disabled:opacity-60"
                disabled={busyVol !== null}
                onclick={() => handleRestore(b)}
              >
                Restore
              </button>
            </div>
          {/each}
        </div>
      </div>
    {/if}
  {/if}
</SlideDrawer>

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
