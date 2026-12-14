<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    createCronJob,
    deleteCronJob,
    formatTimestamp,
    isAbortError,
    listCronJobRuns,
    listCronJobs,
    listProjects,
    previewCronSchedule,
    runCronJobNow,
    updateCronJob,
    type CronActionKind,
    type CronJobView,
    type CronRunView,
    type ProjectView,
  } from '../lib/api';

  type ViewState = 'loading' | 'error' | 'synced';

  let viewState = $state<ViewState>('loading');
  let cronJobs = $state<CronJobView[]>([]);
  let projects = $state<ProjectView[]>([]);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  let busyId = $state<string | null>(null);
  let controller: AbortController | null = null;
  let reqSeq = 0;

  // Create / Edit modal state
  let editorDialogEl: HTMLDialogElement | undefined = $state();
  let editingJob = $state<CronJobView | null>(null);
  let formName = $state('');
  let formSchedule = $state('0 3 * * *');
  let formActionKind = $state<CronActionKind>('postgres_backup');
  let formProjectId = $state('');
  let formCommand = $state('');
  let formService = $state('');
  let formDbPath = $state('/data/app.db');
  let formRetention = $state(7);
  let formPreventOverlap = $state(true);
  let formEnabled = $state(true);
  let saving = $state(false);
  let formError = $state<string | null>(null);

  // Schedule preview
  let previewRuns = $state<string[]>([]);
  let previewError = $state<string | null>(null);
  let previewSeq = 0;

  // Run history modal
  let historyDialogEl: HTMLDialogElement | undefined = $state();
  let historyJob = $state<CronJobView | null>(null);
  let historyRuns = $state<CronRunView[]>([]);
  let loadingHistory = $state(false);

  const SCHEDULE_PRESETS = [
    { label: 'Every 5m', expr: '*/5 * * * *' },
    { label: 'Hourly', expr: '@hourly' },
    { label: 'Daily 03:00 UTC', expr: '0 3 * * *' },
    { label: 'Weekly Sun', expr: '@weekly' },
  ];

  let projectById = $derived.by(() => {
    const map = new Map<string, ProjectView>();
    for (const p of projects) map.set(p.id, p);
    return map;
  });

  let enabledCount = $derived(cronJobs.filter((j) => j.enabled).length);
  let failedCount = $derived(cronJobs.filter((j) => j.last_status === 'failed').length);

  async function loadAll(silent = false) {
    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    const seq = ++reqSeq;
    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const [cronsRes, projRes] = await Promise.all([
        listCronJobs(ctrl.signal),
        listProjects(ctrl.signal),
      ]);
      if (seq !== reqSeq) return;
      cronJobs = cronsRes.cron_jobs;
      projects = projRes.projects;
      viewState = 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== reqSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Unable to load cron jobs.';
      viewState = 'error';
    }
  }

  async function refreshPreview(expr: string) {
    const seq = ++previewSeq;
    const trimmed = expr.trim();
    if (!trimmed) {
      previewRuns = [];
      previewError = 'Enter a 5-field cron expression or preset.';
      return;
    }
    try {
      const res = await previewCronSchedule(trimmed, 5);
      if (seq !== previewSeq) return;
      previewRuns = res.next_runs;
      previewError = null;
    } catch (err) {
      if (seq !== previewSeq) return;
      previewRuns = [];
      previewError = err instanceof Error ? err.message : 'Invalid cron expression.';
    }
  }

  function openCreateModal() {
    editingJob = null;
    formName = '';
    formSchedule = '0 3 * * *';
    formActionKind = 'postgres_backup';
    formProjectId = projects[0]?.id ?? '';
    formCommand = '';
    formService = '';
    formDbPath = '/data/app.db';
    formRetention = 7;
    formPreventOverlap = true;
    formEnabled = true;
    formError = null;
    void refreshPreview(formSchedule);
    if (editorDialogEl && !editorDialogEl.open) editorDialogEl.showModal();
  }

  function openEditModal(job: CronJobView) {
    editingJob = job;
    formName = job.name;
    formSchedule = job.schedule;
    formActionKind = job.action_kind;
    formProjectId = job.project_id ?? '';
    formCommand = String(job.payload_json?.command ?? '');
    formService = String(job.payload_json?.service ?? '');
    formDbPath = String(job.payload_json?.db_path ?? '/data/app.db');
    formRetention = Number(job.payload_json?.retention_count ?? 7);
    formPreventOverlap = job.prevent_overlap;
    formEnabled = job.enabled;
    formError = null;
    void refreshPreview(formSchedule);
    if (editorDialogEl && !editorDialogEl.open) editorDialogEl.showModal();
  }

  function buildPayload(): Record<string, unknown> {
    if (formActionKind === 'project_command') {
      const out: Record<string, unknown> = { command: formCommand.trim() };
      if (formService.trim()) out.service = formService.trim();
      return out;
    }
    if (formActionKind === 'sqlite_backup') {
      return {
        db_path: formDbPath.trim() || '/data/app.db',
        retention_count: Math.max(0, Math.min(365, Math.floor(Number(formRetention) || 0))),
      };
    }
    return {
      retention_count: Math.max(0, Math.min(365, Math.floor(Number(formRetention) || 0))),
    };
  }

  async function submitEditor(e: SubmitEvent) {
    e.preventDefault();
    if (saving) return;
    formError = null;
    if (!formName.trim()) {
      formError = 'Name is required.';
      return;
    }
    if (!formProjectId) {
      formError = 'Select a target project.';
      return;
    }
    if (formActionKind === 'project_command' && !formCommand.trim()) {
      formError = 'Command is required.';
      return;
    }

    saving = true;
    try {
      const payload = buildPayload();
      if (editingJob) {
        await updateCronJob(editingJob.id, {
          name: formName.trim(),
          schedule: formSchedule.trim(),
          enabled: formEnabled,
          project_id: formProjectId,
          payload_json: payload,
          prevent_overlap: formPreventOverlap,
        });
        feedback = { kind: 'ok', text: `Updated cron job "${formName.trim()}".` };
      } else {
        await createCronJob({
          name: formName.trim(),
          schedule: formSchedule.trim(),
          enabled: formEnabled,
          action_kind: formActionKind,
          project_id: formProjectId,
          payload_json: payload,
          prevent_overlap: formPreventOverlap,
        });
        feedback = { kind: 'ok', text: `Created cron job "${formName.trim()}".` };
      }
      editorDialogEl?.close();
      await loadAll(true);
    } catch (err) {
      formError = err instanceof Error ? err.message : 'Failed saving cron job.';
    } finally {
      saving = false;
    }
  }

  async function handleToggleEnabled(job: CronJobView) {
    if (busyId) return;
    busyId = job.id;
    feedback = null;
    try {
      await updateCronJob(job.id, { enabled: !job.enabled });
      feedback = {
        kind: 'ok',
        text: `${job.enabled ? 'Paused' : 'Enabled'} "${job.name}".`,
      };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed toggling cron job.',
      };
    } finally {
      busyId = null;
    }
  }

  async function handleRunNow(job: CronJobView) {
    if (busyId) return;
    busyId = job.id;
    feedback = null;
    try {
      const res = await runCronJobNow(job.id);
      feedback = {
        kind: 'ok',
        text: `Triggered "${job.name}" manually (job ${res.job.id}).`,
      };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed triggering cron job.',
      };
    } finally {
      busyId = null;
    }
  }

  async function handleDelete(job: CronJobView) {
    if (busyId) return;
    busyId = job.id;
    feedback = null;
    try {
      await deleteCronJob(job.id);
      feedback = { kind: 'ok', text: `Deleted cron job "${job.name}".` };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed deleting cron job.',
      };
    } finally {
      busyId = null;
    }
  }

  async function openHistory(job: CronJobView) {
    historyJob = job;
    historyRuns = [];
    loadingHistory = true;
    if (historyDialogEl && !historyDialogEl.open) historyDialogEl.showModal();
    try {
      const res = await listCronJobRuns(job.id);
      historyRuns = res.runs;
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed loading run history.',
      };
    } finally {
      loadingHistory = false;
    }
  }

  function actionKindLabel(kind: CronActionKind): string {
    if (kind === 'project_command') return 'Project Command';
    if (kind === 'postgres_backup') return 'Postgres Backup';
    return 'SQLite Backup';
  }

  function describePayload(job: CronJobView): string {
    if (job.action_kind === 'project_command') {
      return String(job.payload_json?.command ?? '—');
    }
    const ret = Number(job.payload_json?.retention_count ?? 0);
    const retLabel = ret > 0 ? `keep last ${ret}` : 'no pruning';
    if (job.action_kind === 'sqlite_backup') {
      return `${String(job.payload_json?.db_path ?? '/data/app.db')} (${retLabel})`;
    }
    return `pg_dump (${retLabel})`;
  }

  onMount(() => {
    void loadAll();
    return () => {
      controller?.abort();
    };
  });
</script>

<div class="space-y-6">
  <!-- Header -->
  <div class="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-3">
    <div>
      <h1 class="text-xl font-semibold tracking-tight">Cron Jobs</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Built-in UTC scheduler for project commands and automated PostgreSQL/SQLite backups with
        retention pruning — powered by the durable job runner.
      </p>
    </div>
    <div class="flex items-center gap-2 shrink-0">
      <button
        type="button"
        class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
        onclick={() => loadAll()}
        disabled={viewState === 'loading'}
      >
        Refresh
      </button>
      <button
        type="button"
        class="btn-primary rounded-lg px-3.5 py-2 text-xs font-medium"
        onclick={openCreateModal}
      >
        New Cron Job
      </button>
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
      <button type="button" class="underline text-xs shrink-0" onclick={() => (feedback = null)}>
        Dismiss
      </button>
    </div>
  {/if}

  {#if viewState === 'loading'}
    <div class="grid grid-cols-3 gap-3">
      {#each [1, 2, 3] as n (n)}
        <div class="panel-card p-4 animate-pulse space-y-2">
          <div class="h-3 w-20 rounded" style="background-color: var(--surface-elevated);"></div>
          <div class="h-6 w-12 rounded" style="background-color: var(--surface-elevated);"></div>
        </div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div role="alert" class="panel-card p-5 space-y-3" style="border-color: var(--err-border);">
      <div class="text-sm font-medium" style="color: var(--err);">Failed to load cron jobs</div>
      <p class="text-xs wrap-anywhere" style="color: var(--muted);">{errorMessage}</p>
      <button
        type="button"
        class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
        onclick={() => loadAll()}
      >
        Retry
      </button>
    </div>
  {:else}
    <!-- KPI Strip -->
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
      <div class="panel-card p-4">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Total Schedules</div>
        <div class="mt-1 text-2xl font-semibold tabular-nums">{cronJobs.length}</div>
      </div>
      <div class="panel-card p-4">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Active (Enabled)</div>
        <div class="mt-1 text-2xl font-semibold tabular-nums" style="color: var(--ok);">
          {enabledCount}
        </div>
      </div>
      <div class="panel-card p-4">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Last Run Failed</div>
        <div
          class="mt-1 text-2xl font-semibold tabular-nums"
          style={failedCount > 0 ? 'color: var(--err);' : ''}
        >
          {failedCount}
        </div>
      </div>
    </div>

    <!-- Cron Jobs Table -->
    <section class="panel-card overflow-hidden">
      <div class="px-5 py-4 border-b flex items-center justify-between gap-2">
        <div>
          <h2 class="text-sm font-semibold">Scheduled Tasks</h2>
          <p class="text-xs mt-0.5" style="color: var(--muted);">
            All schedules evaluate in <strong>UTC</strong>. Overlap protection skips ticks while a
            previous run is still executing.
          </p>
        </div>
      </div>

      {#if cronJobs.length === 0}
        <div class="p-8 text-center space-y-2">
          <p class="text-sm font-medium">No cron jobs scheduled yet</p>
          <p class="text-xs max-w-md mx-auto" style="color: var(--muted);">
            Create a schedule to run commands inside a project container or automatically back up
            PostgreSQL / SQLite databases with retention cleanup.
          </p>
          <button
            type="button"
            class="btn-primary rounded-lg px-3.5 py-2 text-xs font-medium mt-2"
            onclick={openCreateModal}
          >
            Create First Cron Job
          </button>
        </div>
      {:else}
        <div class="table-scroll-region">
          <table class="w-full text-left text-xs border-collapse">
            <thead>
              <tr
                class="border-b text-[11px] uppercase tracking-wider"
                style="color: var(--muted); background-color: var(--bg);"
              >
                <th class="py-2.5 px-4 font-medium">Name / Action</th>
                <th class="py-2.5 px-4 font-medium">Project</th>
                <th class="py-2.5 px-4 font-medium">Schedule (UTC)</th>
                <th class="py-2.5 px-4 font-medium">Next / Last Run</th>
                <th class="py-2.5 px-4 font-medium">Status</th>
                <th class="py-2.5 px-4 font-medium text-right">Actions</th>
              </tr>
            </thead>
            <tbody class="divide-y">
              {#each cronJobs as job (job.id)}
                {@const proj = job.project_id ? projectById.get(job.project_id) : undefined}
                <tr class="table-row">
                  <td class="py-3 px-4">
                    <div class="font-medium flex items-center gap-2">
                      <span>{job.name}</span>
                      <span
                        class="rounded-full border px-2 py-0.5 text-[10px] font-medium"
                        style="background-color: var(--surface-elevated); color: var(--muted);"
                      >
                        {actionKindLabel(job.action_kind)}
                      </span>
                    </div>
                    <div class="text-[11px] mono-tabular mt-0.5 truncate max-w-xs" style="color: var(--muted);">
                      {describePayload(job)}
                    </div>
                  </td>
                  <td class="py-3 px-4">
                    {#if proj}
                      <div class="font-medium">{proj.name}</div>
                      <div class="text-[11px] mono-tabular" style="color: var(--muted);">{proj.slug}</div>
                    {:else}
                      <span style="color: var(--muted);">—</span>
                    {/if}
                  </td>
                  <td class="py-3 px-4 mono-tabular whitespace-nowrap">
                    <div>{job.schedule}</div>
                    {#if job.prevent_overlap}
                      <div class="text-[10px]" style="color: var(--muted);">no-overlap</div>
                    {/if}
                  </td>
                  <td class="py-3 px-4 mono-tabular whitespace-nowrap">
                    <div>
                      <span style="color: var(--muted);">next:</span>
                      {job.enabled ? formatTimestamp(job.next_run_at) : 'Paused'}
                    </div>
                    <div class="text-[11px]" style="color: var(--muted);">
                      last: {formatTimestamp(job.last_run_at)}
                    </div>
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap">
                    <span
                      class="inline-flex rounded-full border px-2 py-0.5 text-[10px] font-medium uppercase tracking-wide"
                      style={!job.enabled
                        ? 'background-color: var(--surface-elevated); color: var(--muted);'
                        : job.last_status === 'failed'
                          ? 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'
                          : job.last_status === 'succeeded'
                            ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                            : 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'}
                    >
                      {!job.enabled ? 'paused' : job.last_status ?? 'scheduled'}
                    </span>
                    {#if job.last_error}
                      <div
                        class="text-[10px] mt-0.5 truncate max-w-[180px]"
                        style="color: var(--err);"
                        title={job.last_error}
                      >
                        {job.last_error}
                      </div>
                    {/if}
                  </td>
                  <td class="py-3 px-4 text-right whitespace-nowrap">
                    <div class="inline-flex items-center gap-1.5">
                      <button
                        type="button"
                        class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs font-medium disabled:opacity-60"
                        disabled={busyId !== null}
                        onclick={() => handleRunNow(job)}
                      >
                        Run Now
                      </button>
                      <button
                        type="button"
                        class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs font-medium"
                        onclick={() => openHistory(job)}
                      >
                        History
                      </button>
                      <button
                        type="button"
                        class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs font-medium disabled:opacity-60"
                        disabled={busyId !== null}
                        onclick={() => handleToggleEnabled(job)}
                      >
                        {job.enabled ? 'Pause' : 'Resume'}
                      </button>
                      <button
                        type="button"
                        class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs font-medium"
                        onclick={() => openEditModal(job)}
                      >
                        Edit
                      </button>
                      <button
                        type="button"
                        class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs font-medium disabled:opacity-60"
                        style="color: var(--err); border-color: var(--err-border);"
                        disabled={busyId !== null}
                        onclick={() => handleDelete(job)}
                      >
                        Delete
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
  {/if}
</div>

<!-- Create / Edit Cron Job Dialog -->
<dialog
  bind:this={editorDialogEl}
  class="ro-modal"
  aria-labelledby="cron-editor-title"
  onclose={() => {
    if (editorDialogEl) editorDialogEl.returnValue = '';
  }}
>
  <form method="POST" onsubmit={submitEditor} class="p-5 space-y-4 text-xs">
    <div>
      <h1 id="cron-editor-title" class="text-base font-semibold">
        {editingJob ? `Edit Cron Job — ${editingJob.name}` : 'New Cron Job'}
      </h1>
      <p class="text-xs mt-0.5" style="color: var(--muted);">
        Standard 5-field UTC expression (<code>min hour dom month dow</code>) or preset shorthand.
      </p>
    </div>

    {#if formError}
      <div
        role="alert"
        class="rounded-lg border px-3 py-2 text-xs"
        style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
      >
        {formError}
      </div>
    {/if}

    <div class="space-y-3">
      <label class="block space-y-1">
        <span class="text-[11px] font-medium" style="color: var(--muted);">Name</span>
        <input
          type="text"
          class="ro-input w-full rounded-lg px-3 py-2 text-xs"
          bind:value={formName}
          placeholder="Nightly Postgres Backup"
          required
        />
      </label>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="text-[11px] font-medium" style="color: var(--muted);">Action Type</span>
          <select
            class="ro-input w-full rounded-lg px-3 py-2 text-xs"
            bind:value={formActionKind}
            disabled={editingJob !== null}
          >
            <option value="postgres_backup">Scheduled PostgreSQL Backup</option>
            <option value="sqlite_backup">Scheduled SQLite Backup</option>
            <option value="project_command">Project Container Command</option>
          </select>
        </label>

        <label class="block space-y-1">
          <span class="text-[11px] font-medium" style="color: var(--muted);">Target Project</span>
          <select
            class="ro-input w-full rounded-lg px-3 py-2 text-xs"
            bind:value={formProjectId}
            required
          >
            <option value="" disabled>Select project…</option>
            {#each projects as p (p.id)}
              <option value={p.id}>{p.name} ({p.slug})</option>
            {/each}
          </select>
        </label>
      </div>

      <div class="space-y-1.5">
        <label class="block space-y-1">
          <span class="text-[11px] font-medium" style="color: var(--muted);">Schedule (UTC)</span>
          <input
            type="text"
            class="ro-input w-full rounded-lg px-3 py-2 text-xs mono-tabular"
            bind:value={formSchedule}
            oninput={() => refreshPreview(formSchedule)}
            placeholder="0 3 * * *"
            required
          />
        </label>
        <div class="flex flex-wrap gap-1.5">
          {#each SCHEDULE_PRESETS as preset (preset.expr)}
            <button
              type="button"
              class="btn-secondary rounded-md px-2 py-0.5 text-[11px]"
              onclick={() => {
                formSchedule = preset.expr;
                void refreshPreview(preset.expr);
              }}
            >
              {preset.label} (<code>{preset.expr}</code>)
            </button>
          {/each}
        </div>
        {#if previewError}
          <div class="text-[11px]" style="color: var(--err);">{previewError}</div>
        {:else if previewRuns.length > 0}
          <div
            class="rounded-lg border px-3 py-2 text-[11px] space-y-0.5"
            style="background-color: var(--bg); color: var(--muted);"
          >
            <div class="font-medium" style="color: var(--text);">Next 5 UTC runs:</div>
            {#each previewRuns as ts (ts)}
              <div class="mono-tabular">{formatTimestamp(ts)}</div>
            {/each}
          </div>
        {/if}
      </div>

      {#if formActionKind === 'project_command'}
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <label class="block space-y-1 sm:col-span-2">
            <span class="text-[11px] font-medium" style="color: var(--muted);">Command</span>
            <input
              type="text"
              class="ro-input w-full rounded-lg px-3 py-2 text-xs mono-tabular"
              bind:value={formCommand}
              placeholder="python manage.py clearsessions"
              required
            />
          </label>
          <label class="block space-y-1">
            <span class="text-[11px] font-medium" style="color: var(--muted);">
              Service (optional)
            </span>
            <input
              type="text"
              class="ro-input w-full rounded-lg px-3 py-2 text-xs mono-tabular"
              bind:value={formService}
              placeholder="app"
            />
          </label>
        </div>
      {:else}
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          {#if formActionKind === 'sqlite_backup'}
            <label class="block space-y-1">
              <span class="text-[11px] font-medium" style="color: var(--muted);">
                SQLite Container Path
              </span>
              <input
                type="text"
                class="ro-input w-full rounded-lg px-3 py-2 text-xs mono-tabular"
                bind:value={formDbPath}
                placeholder="/data/app.db"
              />
            </label>
          {/if}
          <label class="block space-y-1">
            <span class="text-[11px] font-medium" style="color: var(--muted);">
              Retention Count (0 = keep all)
            </span>
            <input
              type="number"
              min="0"
              max="365"
              class="ro-input w-full rounded-lg px-3 py-2 text-xs mono-tabular"
              bind:value={formRetention}
            />
          </label>
        </div>
      {/if}

      <div class="flex flex-wrap gap-4 pt-1">
        <label class="flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={formPreventOverlap} />
          <span>Prevent overlapping runs</span>
        </label>
        <label class="flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={formEnabled} />
          <span>Enabled</span>
        </label>
      </div>
    </div>

    <div class="flex items-center justify-end gap-2 pt-2 border-t">
      <button
        type="button"
        class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
        disabled={saving}
        onclick={() => editorDialogEl?.close()}
      >
        Cancel
      </button>
      <button
        type="submit"
        class="btn-primary rounded-lg px-3.5 py-2 text-xs font-medium disabled:opacity-60"
        disabled={saving}
      >
        {saving ? 'Saving…' : editingJob ? 'Save Changes' : 'Create Cron Job'}
      </button>
    </div>
  </form>
</dialog>

<!-- Run History Dialog -->
<dialog
  bind:this={historyDialogEl}
  class="ro-modal"
  aria-labelledby="cron-history-title"
  onclose={() => {
    if (historyDialogEl) historyDialogEl.returnValue = '';
    historyJob = null;
  }}
>
  {#if historyJob}
    <div class="p-5 space-y-4 text-xs">
      <div class="flex items-start justify-between gap-3">
        <div>
          <h1 id="cron-history-title" class="text-base font-semibold">
            Run History — {historyJob.name}
          </h1>
          <p class="text-[11px] mono-tabular mt-0.5" style="color: var(--muted);">
            {historyJob.schedule} (UTC)
          </p>
        </div>
        <button
          type="button"
          class="btn-secondary rounded-lg px-3 py-1.5 text-xs"
          onclick={() => historyDialogEl?.close()}
        >
          Close
        </button>
      </div>

      {#if loadingHistory}
        <p style="color: var(--muted);">Loading recent runs…</p>
      {:else if historyRuns.length === 0}
        <p style="color: var(--muted);">No runs recorded yet.</p>
      {:else}
        <div class="space-y-2 max-h-96 overflow-y-auto">
          {#each historyRuns as r (r.id)}
            <div class="rounded-lg border p-3 space-y-1.5" style="background-color: var(--bg);">
              <div class="flex items-center justify-between gap-2">
                <div class="flex items-center gap-2">
                  <span
                    class="rounded-full border px-2 py-0.5 text-[10px] font-medium uppercase"
                    style={r.status === 'succeeded'
                      ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                      : r.status === 'failed'
                        ? 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'
                        : 'background-color: var(--surface-elevated); color: var(--muted);'}
                  >
                    {r.status}
                  </span>
                  <span class="text-[11px]" style="color: var(--muted);">{r.trigger_kind}</span>
                </div>
                <span class="text-[11px] mono-tabular" style="color: var(--muted);">
                  {formatTimestamp(r.started_at)}
                </span>
              </div>
              {#if r.output_snippet}
                <pre
                  class="rounded border p-2 text-[11px] mono-tabular overflow-x-auto max-h-32"
                  style="background-color: var(--surface);"
                >{r.output_snippet}</pre>
              {/if}
              {#if r.error_message}
                <div class="text-[11px] wrap-anywhere" style="color: var(--err);">
                  {r.error_message}
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
</dialog>
