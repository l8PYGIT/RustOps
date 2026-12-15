<script lang="ts">
  import { onMount } from 'svelte';
  import ActionMenu, { type ActionMenuItem } from '../lib/ActionMenu.svelte';
  import SlideDrawer from '../lib/SlideDrawer.svelte';
  import {
    ApiClientError,
    cancelDeployment,
    clearQueuedDeployments,
    deleteDeployment,
    formatTimestamp,
    isAbortError,
    listDeployments,
    listProjects,
    rollbackDeployment,
    triggerDeploy,
    type DeploymentView,
    type ProjectView,
    type SseSubscribe,
  } from '../lib/api';

  interface Props {
    subscribeSse: SseSubscribe;
  }

  let { subscribeSse }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  let viewState = $state<ViewState>('loading');
  let projects = $state<ProjectView[]>([]);
  let deployments = $state<DeploymentView[]>([]);
  let selectedProject = $state('');
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);
  let deploying = $state(false);
  let clearingQueued = $state(false);
  let cancellingIds = $state<Record<string, boolean>>({});
  let deletingIds = $state<Record<string, boolean>>({});
  let expandedLogId = $state<string | null>(null);
  let selectedDeployment = $derived(
    expandedLogId ? (deployments.find((d) => d.id === expandedLogId) ?? null) : null,
  );

  function depStatusDotColor(state: string): string {
    if (state === 'live' || state === 'succeeded' || state === 'healthy') return 'var(--ok)';
    if (state === 'failed' || state === 'error' || state === 'cancelled') return 'var(--err)';
    if (state === 'queued' || state === 'building' || state === 'deploying' || state === 'running') {
      return 'var(--warn)';
    }
    return 'var(--muted)';
  }

  function buildDeploymentMenu(dep: DeploymentView): ActionMenuItem[] {
    const items: ActionMenuItem[] = [];
    if (dep.build_log) {
      items.push({
        id: 'log',
        label: 'View build log',
        onSelect: () => {
          expandedLogId = dep.id;
        },
      });
    }
    if (dep.previous_release_id) {
      items.push({
        id: 'rollback',
        label: 'Rollback to previous',
        onSelect: () => void handleRollback(dep.id),
      });
    }
    if (isCancellable(dep.state)) {
      items.push({
        id: 'cancel',
        label: cancellingIds[dep.id] ? 'Cancelling…' : 'Cancel deployment',
        tone: 'warn',
        dividerBefore: items.length > 0,
        disabled: Boolean(cancellingIds[dep.id]),
        onSelect: () => void handleCancel(dep.id),
      });
    }
    if (isDeletable(dep.state)) {
      items.push({
        id: 'remove',
        label: deletingIds[dep.id] ? 'Removing…' : 'Remove record',
        tone: 'danger',
        dividerBefore: items.length > 0,
        disabled: Boolean(deletingIds[dep.id]),
        onSelect: () => void handleDelete(dep.id),
      });
    }
    return items;
  }

  let queuedCount = $derived(deployments.filter((d) => d.state === 'queued').length);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  async function loadAll(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const [projRes, depRes] = await Promise.all([
        listProjects(controller.signal),
        listDeployments(controller.signal),
      ]);
      if (seq !== loadSeq) return;
      projects = projRes.projects;
      if (!selectedProject && projRes.projects.length > 0) {
        selectedProject = projRes.projects[0].slug;
      }
      deployments = depRes.deployments;
      viewState = depRes.deployments.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load deployments.';
      viewState = 'error';
    }
  }

  async function handleDeploy() {
    if (!selectedProject || deploying) return;
    deploying = true;
    feedback = null;
    try {
      const res = await triggerDeploy(selectedProject);
      feedback = {
        kind: 'ok',
        text: `Deployment ${res.deployment_id} queued (job ${res.job_id}).`,
      };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to trigger deployment.',
      };
    } finally {
      deploying = false;
    }
  }

  async function handleRollback(id: string) {
    feedback = null;
    try {
      const res = await rollbackDeployment(id);
      feedback = { kind: 'ok', text: `Rollback queued (job ${res.job_id}).` };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Rollback failed.',
      };
    }
  }

  function isCancellable(state: string): boolean {
    return state === 'queued' || state === 'cloning' || state === 'staging' || state === 'activating';
  }

  function isDeletable(state: string): boolean {
    return state === 'queued' || state === 'cancelled' || state === 'failed' || state === 'rolled_back';
  }

  async function handleCancel(id: string) {
    if (cancellingIds[id]) return;
    cancellingIds = { ...cancellingIds, [id]: true };
    feedback = null;
    try {
      await cancelDeployment(id);
      feedback = { kind: 'ok', text: `Deployment ${id} cancelled.` };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to cancel deployment ${id}.`,
      };
    } finally {
      const next = { ...cancellingIds };
      delete next[id];
      cancellingIds = next;
    }
  }

  async function handleDelete(id: string) {
    if (deletingIds[id]) return;
    deletingIds = { ...deletingIds, [id]: true };
    feedback = null;
    try {
      await deleteDeployment(id);
      if (expandedLogId === id) expandedLogId = null;
      feedback = { kind: 'ok', text: `Deployment ${id} removed.` };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to delete deployment ${id}.`,
      };
    } finally {
      const next = { ...deletingIds };
      delete next[id];
      deletingIds = next;
    }
  }

  async function handleClearQueued() {
    if (clearingQueued || queuedCount === 0) return;
    clearingQueued = true;
    feedback = null;
    try {
      const res = await clearQueuedDeployments();
      feedback = {
        kind: 'ok',
        text:
          res.cleared === 0
            ? 'No queued deployments to clear.'
            : `Cleared ${res.cleared} queued ${res.cleared === 1 ? 'deployment' : 'deployments'}.`,
      };
      await loadAll(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to clear queued deployments.',
      };
    } finally {
      clearingQueued = false;
    }
  }

  function stateStyle(state: string): string {
    if (state === 'succeeded') {
      return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
    }
    if (state === 'failed') {
      return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
    }
    if (state === 'cloning' || state === 'rolled_back' || state === 'staging' || state === 'activating') {
      return 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);';
    }
    return 'background-color: var(--surface-elevated); color: var(--muted);';
  }

  onMount(() => {
    void loadAll();
    const unsub = subscribeSse('deployment.updated', () => {
      void loadAll(true);
    });
    return () => {
      activeController?.abort();
      unsub();
    };
  });
</script>

<section class="space-y-6" aria-labelledby="deployments-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="deployments-heading" class="text-xl font-semibold tracking-tight">Deployments</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Secret-scanned staging, atomic release activation, SSRF-safe health checks, and rollback.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2.5">
      {#if projects.length > 0}
        <select
          aria-label="Select project to deploy"
          bind:value={selectedProject}
          class="btn-secondary rounded-md px-2.5 py-2 text-xs font-medium"
        >
          {#each projects as p (p.id)}
            <option value={p.slug}>{p.name} ({p.slug})</option>
          {/each}
        </select>
        <button
          type="button"
          class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
          onclick={handleDeploy}
          disabled={deploying}
        >
          {deploying ? 'Deploying…' : 'Deploy Project'}
        </button>
      {/if}
      {#if queuedCount > 0}
        <button
          type="button"
          class="btn-secondary rounded-md px-3 py-2 text-xs font-medium tabular-nums disabled:opacity-60"
          style="border-color: var(--err-border); color: var(--err);"
          onclick={handleClearQueued}
          disabled={clearingQueued}
        >
          {clearingQueued ? 'Clearing…' : `Clear Queued (${queuedCount})`}
        </button>
      {/if}
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
        onclick={() => loadAll()}
      >
        Refresh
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

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
      {#each [1, 2, 3] as row (row)}
        <div class="h-8 rounded" style="background-color: var(--surface-elevated);"></div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load deployments</h2>
      <p class="mt-1 text-sm">{errorMessage}</p>
      <button type="button" class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium" onclick={() => loadAll()}>
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center space-y-2">
      <h2 class="text-base font-medium">No deployments yet</h2>
      <p class="text-sm" style="color: var(--muted);">
        Register a project and trigger a deployment to stage and activate immutable releases.
      </p>
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Deployments table">
        <table class="w-full text-left border-collapse text-sm">
          <thead>
            <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
              <th class="py-3 px-4 font-medium">Release</th>
              <th class="py-3 px-4 font-medium">State</th>
              <th class="py-3 px-4 font-medium">Commit</th>
              <th class="py-3 px-4 font-medium">Health</th>
              <th class="py-3 px-4 font-medium">Created</th>
              <th class="py-3 px-4 font-medium text-right">Action</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            {#each deployments as dep (dep.id)}
              <tr class="table-row">
                <td class="py-3 px-4">
                  <div class="mono-tabular text-xs font-medium">{dep.release_id}</div>
                  <div class="mono-tabular text-[11px]" style="color: var(--muted);">{dep.id}</div>
                </td>
                <td class="py-3 px-4 whitespace-nowrap">
                  <span
                    class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
                    style={stateStyle(dep.state)}
                  >
                    {dep.state}
                  </span>
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">{dep.commit_sha ?? '—'}</td>
                <td class="py-3 px-4 text-xs max-w-xs truncate" title={dep.error_message ?? dep.health_result ?? '—'}>
                  {dep.error_message ?? dep.health_result ?? '—'}
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTimestamp(dep.created_at)}
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-right">
                  {#if buildDeploymentMenu(dep).length === 0}
                    <span class="text-xs" style="color: var(--muted);">—</span>
                  {:else}
                    <div class="inline-flex items-center gap-1.5">
                      {#if dep.build_log}
                        <button
                          type="button"
                          class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium"
                          onclick={() => (expandedLogId = expandedLogId === dep.id ? null : dep.id)}
                        >
                          Log
                        </button>
                      {/if}
                      <ActionMenu
                        label={`Actions for release ${dep.release_id}`}
                        items={buildDeploymentMenu(dep)}
                        compact
                      />
                    </div>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </div>
  {/if}
</section>

<!-- Railway Slide-Over Build Log & Release Drawer -->
<SlideDrawer
  open={Boolean(selectedDeployment)}
  onClose={() => (expandedLogId = null)}
  title={selectedDeployment?.release_id ?? ''}
  subtitle={selectedDeployment?.id ?? null}
  statusColor={selectedDeployment ? depStatusDotColor(selectedDeployment.state) : null}
  badge={selectedDeployment?.state ?? null}
  ariaLabel={selectedDeployment ? `Build log for ${selectedDeployment.release_id}` : 'Deployment details'}
>
  {#if selectedDeployment}
    <div class="rounded-xl border p-4 space-y-2" style="background-color: var(--bg); border-color: var(--border);">
      <dl class="space-y-2">
        <div class="flex items-baseline justify-between gap-3">
          <dt style="color: var(--muted);">Commit</dt>
          <dd class="mono-tabular">{selectedDeployment.commit_sha ?? '—'}</dd>
        </div>
        <div class="flex items-baseline justify-between gap-3">
          <dt style="color: var(--muted);">Created</dt>
          <dd class="mono-tabular">{formatTimestamp(selectedDeployment.created_at)}</dd>
        </div>
        <div class="flex items-baseline justify-between gap-3">
          <dt style="color: var(--muted);">Health / Note</dt>
          <dd class="text-right wrap-anywhere">
            {selectedDeployment.error_message ?? selectedDeployment.health_result ?? '—'}
          </dd>
        </div>
      </dl>
    </div>

    {#if selectedDeployment.build_log}
      <div class="space-y-1.5">
        <div class="text-[11px] font-medium" style="color: var(--muted);">Build Log</div>
        <pre
          class="text-[11px] leading-relaxed mono-tabular rounded-xl border p-3.5 max-h-[65vh] overflow-auto whitespace-pre-wrap wrap-anywhere"
          style="background-color: var(--bg); border-color: var(--border);"
        >{selectedDeployment.build_log}</pre>
      </div>
    {:else}
      <div class="rounded-xl border p-4" style="background-color: var(--bg); color: var(--muted);">
        No build log captured for this release.
      </div>
    {/if}
  {/if}
</SlideDrawer>
