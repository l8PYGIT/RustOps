<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    backupPostgresDatabase,
    ensureSharedPostgres,
    formatBytes,
    getInfraOverview,
    isAbortError,
    postgresBackupDownloadUrl,
    restorePostgresDatabase,
    type InfraSnapshot,
    type PostgresBackupInfo,
    type PostgresDatabaseInfo,
  } from '../lib/api';

  type ViewState = 'loading' | 'error' | 'synced';

  let viewState = $state<ViewState>('loading');
  let infra = $state<InfraSnapshot | null>(null);
  let projectNames = $state<Record<string, string>>({});
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  let startingShared = $state(false);
  let backingUpKey = $state<string | null>(null);
  let copiedKey = $state<string | null>(null);

  // Restore confirmation dialog
  let restoreDialogEl: HTMLDialogElement | undefined = $state();
  let cancelRestoreBtnEl: HTMLButtonElement | undefined = $state();
  let restoreTarget = $state<{
    container_name: string;
    db_name: string;
    backup_filename: string;
  } | null>(null);
  let restoring = $state(false);

  let controller: AbortController | null = null;
  let reqSeq = 0;

  let allDatabases = $derived.by<PostgresDatabaseInfo[]>(() => {
    if (!infra) return [];
    const list: PostgresDatabaseInfo[] = [...infra.shared_postgres.databases];
    for (const srv of infra.dedicated_postgres) {
      list.push(...srv.databases);
    }
    return list;
  });

  async function loadInfra(silent = false) {
    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    const seq = ++reqSeq;
    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const res = await getInfraOverview(ctrl.signal);
      if (seq !== reqSeq) return;
      infra = res.infra;
      projectNames = res.project_names ?? {};
      viewState = 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== reqSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Unable to load infrastructure overview.';
      viewState = 'error';
    }
  }

  async function handleEnsureShared() {
    if (startingShared) return;
    startingShared = true;
    feedback = null;
    try {
      const res = await ensureSharedPostgres();
      infra = res.infra;
      viewState = 'synced';
      feedback = {
        kind: 'ok',
        text: 'Shared PostgreSQL (rustops-postgres) and rustops-shared network are running.',
      };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed starting shared PostgreSQL.',
      };
    } finally {
      startingShared = false;
    }
  }

  async function handleBackupDb(db: PostgresDatabaseInfo) {
    const key = `${db.container_name}/${db.name}`;
    if (backingUpKey) return;
    backingUpKey = key;
    feedback = null;
    try {
      const res = await backupPostgresDatabase(db.container_name, db.name);
      feedback = {
        kind: 'ok',
        text: `Backup created: ${res.backup.filename} (${formatBytes(res.backup.size_bytes)})`,
      };
      await loadInfra(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Backup failed.',
      };
    } finally {
      backingUpKey = null;
    }
  }

  function openRestoreDialog(backup: PostgresBackupInfo) {
    restoreTarget = {
      container_name: backup.container_name,
      db_name: backup.db_name,
      backup_filename: backup.filename,
    };
    if (restoreDialogEl && !restoreDialogEl.open) {
      restoreDialogEl.showModal();
      queueMicrotask(() => cancelRestoreBtnEl?.focus());
    }
  }

  function closeRestoreDialog() {
    if (restoreDialogEl?.open) {
      restoreDialogEl.close();
    }
    restoreTarget = null;
  }

  async function confirmRestore() {
    if (!restoreTarget || restoring) return;
    restoring = true;
    feedback = null;
    try {
      const res = await restorePostgresDatabase(
        restoreTarget.container_name,
        restoreTarget.db_name,
        restoreTarget.backup_filename,
      );
      feedback = { kind: 'ok', text: res.detail };
      closeRestoreDialog();
      await loadInfra(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Restore failed.',
      };
    } finally {
      restoring = false;
    }
  }

  async function copyText(key: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copiedKey = key;
      setTimeout(() => {
        if (copiedKey === key) copiedKey = null;
      }, 1600);
    } catch {
      // Clipboard unavailable
    }
  }

  function formatUnixTs(raw: string): string {
    const secs = Number(raw);
    if (!Number.isFinite(secs) || secs <= 0) return raw || '—';
    return new Date(secs * 1000).toISOString().replace('T', ' ').replace(/\.\d{3}Z$/, 'Z');
  }

  onMount(() => {
    void loadInfra();
    return () => {
      controller?.abort();
    };
  });
</script>

<div class="space-y-6">
  <!-- Header -->
  <div class="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-3">
    <div>
      <h1 class="text-xl font-semibold tracking-tight">Databases &amp; Shared Network</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Manage shared &amp; dedicated PostgreSQL servers, run pg_dump backups/restores, and inspect
        <code>rustops-shared</code> DNS aliases.
      </p>
    </div>
    <div class="flex items-center gap-2 shrink-0">
      <button
        type="button"
        class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
        onclick={() => loadInfra()}
        disabled={viewState === 'loading'}
      >
        Refresh
      </button>
      {#if infra && !infra.shared_postgres.running}
        <button
          type="button"
          class="btn-primary rounded-lg px-3.5 py-2 text-xs font-medium disabled:opacity-60"
          onclick={handleEnsureShared}
          disabled={startingShared}
        >
          {startingShared ? 'Starting…' : 'Start Shared Postgres'}
        </button>
      {/if}
    </div>
  </div>

  {#if feedback}
    <div
      role="status"
      aria-live="polite"
      class="rounded-xl border px-4 py-3 text-xs flex items-center justify-between gap-3 wrap-anywhere"
      style={feedback.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
        : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
    >
      <span>{feedback.text}</span>
      <button
        type="button"
        class="text-xs underline shrink-0"
        onclick={() => (feedback = null)}
      >
        Dismiss
      </button>
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="grid grid-cols-2 lg:grid-cols-4 gap-3">
      {#each [1, 2, 3, 4] as n (n)}
        <div class="panel-card p-4 animate-pulse space-y-2">
          <div class="h-3 w-24 rounded" style="background-color: var(--surface-elevated);"></div>
          <div class="h-6 w-16 rounded" style="background-color: var(--surface-elevated);"></div>
        </div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div
      role="alert"
      class="panel-card p-5 space-y-3"
      style="border-color: var(--err-border);"
    >
      <div class="text-sm font-medium" style="color: var(--err);">
        Failed to inspect infrastructure
      </div>
      <p class="text-xs wrap-anywhere" style="color: var(--muted);">{errorMessage}</p>
      <button
        type="button"
        class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
        onclick={() => loadInfra()}
      >
        Retry
      </button>
    </div>
  {:else if infra}
    <!-- KPI Strip -->
    <div class="grid grid-cols-2 lg:grid-cols-4 gap-3">
      <div class="panel-card p-4">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Shared PostgreSQL</div>
        <div class="mt-1.5 flex items-center gap-2">
          <span
            class="h-2.5 w-2.5 rounded-full shrink-0"
            style={`background-color: ${infra.shared_postgres.running ? 'var(--ok)' : 'var(--warn)'};`}
          ></span>
          <span class="text-sm font-semibold">
            {infra.shared_postgres.running ? 'Running' : 'Not started'}
          </span>
        </div>
        <div class="text-[11px] mono-tabular mt-1 wrap-anywhere" style="color: var(--muted);">
          {infra.shared_postgres.host}:{infra.shared_postgres.port}
        </div>
      </div>

      <div class="panel-card p-4">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Managed Databases</div>
        <div class="mt-1 text-2xl font-semibold tabular-nums">{allDatabases.length}</div>
        <div class="text-[11px] mt-0.5 tabular-nums" style="color: var(--muted);">
          {infra.dedicated_postgres.length} dedicated server{infra.dedicated_postgres.length === 1
            ? ''
            : 's'}
        </div>
      </div>

      <div class="panel-card p-4">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Shared Network</div>
        <div class="mt-1 text-2xl font-semibold tabular-nums">{infra.network.members.length}</div>
        <div class="text-[11px] mono-tabular mt-0.5 truncate" style="color: var(--muted);">
          {infra.network.exists ? infra.network.subnet || infra.network.name : 'Not created yet'}
        </div>
      </div>

      <div class="panel-card p-4">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Saved DB Backups</div>
        <div class="mt-1 text-2xl font-semibold tabular-nums">{infra.backups.length}</div>
        <div class="text-[11px] mt-0.5 truncate" style="color: var(--muted);">
          pg_dump snapshots
        </div>
      </div>
    </div>

    <!-- PostgreSQL Databases Table -->
    <section class="panel-card overflow-hidden">
      <div class="px-5 py-4 border-b flex flex-col sm:flex-row sm:items-center sm:justify-between gap-2">
        <div>
          <h2 class="text-sm font-semibold">PostgreSQL Databases</h2>
          <p class="text-xs mt-0.5" style="color: var(--muted);">
            Isolated databases across <code>rustops-postgres</code> (shared) and dedicated
            <code>rustops-pg-*</code> containers.
          </p>
        </div>
        <span
          class="rounded-full border px-2.5 py-0.5 text-[11px] mono-tabular self-start sm:self-auto"
          style="background-color: var(--surface-elevated); color: var(--muted);"
        >
          volume: {infra.shared_postgres.volume}
        </span>
      </div>

      {#if allDatabases.length === 0}
        <div class="p-8 text-center space-y-2">
          <p class="text-sm font-medium">No project databases provisioned yet</p>
          <p class="text-xs max-w-md mx-auto" style="color: var(--muted);">
            Open any project → <strong>Database &amp; Stack</strong> → <strong>Database Wizard</strong>
            (or add <code>[services] postgres = true</code> to <code>rustops.toml</code>) to
            auto-provision an isolated shared or dedicated PostgreSQL database.
          </p>
        </div>
      {:else}
        <div class="table-scroll-region">
          <table class="w-full text-left text-xs border-collapse">
            <thead>
              <tr
                class="border-b text-[11px] uppercase tracking-wider"
                style="color: var(--muted); background-color: var(--bg);"
              >
                <th class="py-2.5 px-4 font-medium">Database / Role</th>
                <th class="py-2.5 px-4 font-medium">Project</th>
                <th class="py-2.5 px-4 font-medium">Mode / Host</th>
                <th class="py-2.5 px-4 font-medium">Size</th>
                <th class="py-2.5 px-4 font-medium">Conns</th>
                <th class="py-2.5 px-4 font-medium text-right">Actions</th>
              </tr>
            </thead>
            <tbody class="divide-y">
              {#each allDatabases as db (`${db.container_name}/${db.name}`)}
                {@const rowKey = `${db.container_name}/${db.name}`}
                <tr class="table-row">
                  <td class="py-3 px-4">
                    <div class="font-medium mono-tabular wrap-anywhere">{db.name}</div>
                    <div class="text-[11px] mono-tabular" style="color: var(--muted);">
                      owner: {db.owner}
                    </div>
                  </td>
                  <td class="py-3 px-4">
                    {#if db.project_slug}
                      <span class="font-medium">{projectNames[db.project_slug] ?? db.project_slug}</span>
                      <div class="text-[11px] mono-tabular" style="color: var(--muted);">
                        {db.project_slug}
                      </div>
                    {:else}
                      <span style="color: var(--muted);">—</span>
                    {/if}
                  </td>
                  <td class="py-3 px-4">
                    <span
                      class="inline-flex rounded-full border px-2 py-0.5 text-[10px] font-medium uppercase tracking-wide"
                      style={db.mode === 'dedicated'
                        ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'
                        : 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'}
                    >
                      {db.mode}
                    </span>
                    <div class="text-[11px] mono-tabular mt-0.5" style="color: var(--muted);">
                      {db.container_name}:5432
                    </div>
                  </td>
                  <td class="py-3 px-4 mono-tabular whitespace-nowrap">
                    {formatBytes(db.size_bytes)}
                  </td>
                  <td class="py-3 px-4 mono-tabular">{db.active_connections}</td>
                  <td class="py-3 px-4 text-right whitespace-nowrap">
                    <button
                      type="button"
                      class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                      onclick={() => handleBackupDb(db)}
                      disabled={backingUpKey !== null}
                    >
                      {backingUpKey === rowKey ? 'Dumping…' : 'Backup (pg_dump)'}
                    </button>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <!-- Saved Backups -->
    <section class="panel-card overflow-hidden">
      <div class="px-5 py-4 border-b flex items-center justify-between gap-2">
        <div class="min-w-0">
          <h2 class="text-sm font-semibold">PostgreSQL Backups &amp; Restore</h2>
          <p class="text-xs mt-0.5 mono-tabular wrap-anywhere" style="color: var(--muted);">
            {infra.backup_dir}
          </p>
        </div>
      </div>

      {#if infra.backups.length === 0}
        <div class="p-6 text-center text-xs" style="color: var(--muted);">
          No PostgreSQL backups yet. Click <strong>Backup (pg_dump)</strong> on any database above
          to create an online snapshot.
        </div>
      {:else}
        <div class="table-scroll-region">
          <table class="w-full text-left text-xs border-collapse">
            <thead>
              <tr
                class="border-b text-[11px] uppercase tracking-wider"
                style="color: var(--muted); background-color: var(--bg);"
              >
                <th class="py-2.5 px-4 font-medium">Backup File</th>
                <th class="py-2.5 px-4 font-medium">Target DB</th>
                <th class="py-2.5 px-4 font-medium">Size</th>
                <th class="py-2.5 px-4 font-medium">Created</th>
                <th class="py-2.5 px-4 font-medium text-right">Actions</th>
              </tr>
            </thead>
            <tbody class="divide-y">
              {#each infra.backups as b (b.filename)}
                <tr class="table-row">
                  <td class="py-3 px-4 mono-tabular wrap-anywhere">{b.filename}</td>
                  <td class="py-3 px-4 mono-tabular">
                    <div>{b.db_name}</div>
                    <div class="text-[11px]" style="color: var(--muted);">{b.container_name}</div>
                  </td>
                  <td class="py-3 px-4 mono-tabular whitespace-nowrap">
                    {formatBytes(b.size_bytes)}
                  </td>
                  <td class="py-3 px-4 mono-tabular whitespace-nowrap" style="color: var(--muted);">
                    {formatUnixTs(b.created_at)}
                  </td>
                  <td class="py-3 px-4 text-right whitespace-nowrap">
                    <div class="inline-flex items-center gap-1.5">
                      <a
                        href={postgresBackupDownloadUrl(b.filename)}
                        class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs font-medium"
                      >
                        Download
                      </a>
                      <button
                        type="button"
                        class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs font-medium"
                        style="color: var(--warn); border-color: var(--warn-border);"
                        onclick={() => openRestoreDialog(b)}
                      >
                        Restore
                      </button>
                    </div>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <!-- Shared Network Map -->
    <section class="panel-card overflow-hidden">
      <div class="px-5 py-4 border-b flex flex-col sm:flex-row sm:items-center sm:justify-between gap-2">
        <div>
          <h2 class="text-sm font-semibold">
            Internal Docker Network (<code>{infra.network.name}</code>)
          </h2>
          <p class="text-xs mt-0.5" style="color: var(--muted);">
            Containers on this private bridge reach each other directly via DNS alias without going
            through Nginx or the public internet.
          </p>
        </div>
        {#if infra.network.exists}
          <span
            class="rounded-full border px-2.5 py-0.5 text-[11px] mono-tabular self-start sm:self-auto"
            style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
          >
            {infra.network.subnet ?? 'bridge active'}
          </span>
        {/if}
      </div>

      {#if infra.network.members.length === 0}
        <div class="p-6 text-center text-xs" style="color: var(--muted);">
          No containers attached to <code>rustops-shared</code> yet. Enable
          <code>shared_network = true</code> in a project's Database Wizard or
          <code>rustops.toml</code>.
        </div>
      {:else}
        <div class="p-4 grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3">
          {#each infra.network.members as m (m.container_id + m.container_name)}
            {@const primaryAlias = m.aliases[0] ?? m.container_name}
            {@const addrSnippet = primaryAlias.startsWith('rustops-p')
              ? `${primaryAlias}:5432`
              : `http://${primaryAlias}`}
            <div class="panel-card p-3.5 space-y-2.5" style="background-color: var(--bg);">
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0">
                  <div class="flex items-center gap-1.5">
                    <span
                      class="h-2 w-2 rounded-full shrink-0"
                      style={`background-color: ${m.status === 'running' ? 'var(--ok)' : 'var(--warn)'};`}
                    ></span>
                    <span class="text-xs font-semibold mono-tabular truncate" title={m.container_name}>
                      {m.container_name}
                    </span>
                  </div>
                  {#if m.project_slug}
                    <div class="text-[11px] mt-0.5" style="color: var(--muted);">
                      Project: {projectNames[m.project_slug] ?? m.project_slug}
                    </div>
                  {/if}
                </div>
                <span class="text-[11px] mono-tabular shrink-0" style="color: var(--muted);">
                  {m.ipv4 ?? '—'}
                </span>
              </div>

              {#if m.aliases.length > 0}
                <div class="flex items-center gap-1.5 flex-wrap">
                  {#each m.aliases as al (al)}
                    <span
                      class="rounded-md border px-2 py-0.5 text-[11px] mono-tabular"
                      style="background-color: var(--surface-elevated); color: var(--text);"
                    >
                      {al}
                    </span>
                  {/each}
                </div>
              {/if}

              <div class="flex items-center justify-between gap-2 pt-1 border-t">
                <code class="text-[11px] mono-tabular truncate" style="color: var(--muted);">
                  {addrSnippet}
                </code>
                <button
                  type="button"
                  class="btn-secondary rounded-md px-2 py-0.5 text-[11px] shrink-0"
                  onclick={() => copyText(m.container_name, addrSnippet)}
                >
                  {copiedKey === m.container_name ? 'Copied' : 'Copy'}
                </button>
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </section>
  {/if}
</div>

<!-- Native <dialog> Restore Confirmation Modal -->
<dialog
  bind:this={restoreDialogEl}
  class="ro-modal"
  aria-labelledby="restore-dialog-title"
  onclose={() => {
    if (restoreDialogEl) restoreDialogEl.returnValue = '';
    restoreTarget = null;
  }}
>
  {#if restoreTarget}
    <div class="p-5 space-y-4">
      <div class="space-y-1">
        <h1 id="restore-dialog-title" class="text-base font-semibold">
          Restore PostgreSQL Backup?
        </h1>
        <p class="text-xs leading-relaxed" style="color: var(--muted);">
          This will run <code>pg_restore --clean --if-exists</code> into
          <strong class="mono-tabular">{restoreTarget.container_name}/{restoreTarget.db_name}</strong>
          using <code class="wrap-anywhere">{restoreTarget.backup_filename}</code>. Existing tables
          and rows in this database will be overwritten.
        </p>
      </div>

      <div class="flex items-center justify-end gap-2 pt-2 border-t">
        <!-- Safe action focused first per Modern Web Guidance -->
        <button
          bind:this={cancelRestoreBtnEl}
          type="button"
          class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
          disabled={restoring}
          onclick={closeRestoreDialog}
        >
          Cancel
        </button>
        <button
          type="button"
          class="rounded-lg px-3.5 py-2 text-xs font-medium disabled:opacity-60"
          style="background-color: var(--err); color: #ffffff;"
          disabled={restoring}
          onclick={confirmRestore}
        >
          {restoring ? 'Restoring…' : 'Confirm Restore'}
        </button>
      </div>
    </div>
  {/if}
</dialog>
