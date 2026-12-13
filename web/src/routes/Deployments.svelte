<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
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
  let expandedLogId = $state<string | null>(null);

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
                <td class="py-3 px-4 whitespace-nowrap text-right space-x-1.5">
                  {#if dep.build_log}
                    <button
                      type="button"
                      class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                      onclick={() => (expandedLogId = expandedLogId === dep.id ? null : dep.id)}
                    >
                      {expandedLogId === dep.id ? 'Hide Log' : 'Log'}
                    </button>
                  {/if}
                  {#if dep.previous_release_id}
                    <button
                      type="button"
                      class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                      onclick={() => handleRollback(dep.id)}
                    >
                      Rollback
                    </button>
                  {:else if !dep.build_log}
                    <span class="text-xs" style="color: var(--muted);">—</span>
                  {/if}
                </td>
              </tr>
              {#if expandedLogId === dep.id && dep.build_log}
                <tr>
                  <td colspan="6" class="px-4 py-3" style="background-color: var(--bg);">
                    <pre class="text-xs mono-tabular overflow-x-auto max-h-64 overflow-y-auto whitespace-pre-wrap wrap-anywhere">{dep.build_log}</pre>
                  </td>
                </tr>
              {/if}
            {/each}
          </tbody>
        </table>
      </div>
    </div>
  {/if}
</section>
