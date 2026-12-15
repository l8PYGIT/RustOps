<script lang="ts">
  import { onMount } from 'svelte';
  import {
    dryRunProjectDeploy,
    formatCount,
    formatTimestamp,
    getProjectDeployPolicy,
    isAbortError,
    listProjectCiRuns,
    updateProjectDeployPolicy,
    type CiWebhookRunView,
    type DeployDryRunReport,
    type DeployTriggerMode,
    type ProjectView,
  } from './api';

  interface Props {
    project: ProjectView;
    onTriggerDeploy?: () => void;
  }

  let { project, onTriggerDeploy }: Props = $props();

  let loading = $state(true);
  let saving = $state(false);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  let triggerMode = $state<DeployTriggerMode>('git_push');
  let ciWorkflowName = $state('');
  let ciBranch = $state('');
  let imageTagStrategy = $state<'latest' | 'commit_sha' | 'digest'>('latest');
  let pollingBotGuard = $state(true);
  let zeroDowntime = $state(false);
  let gracefulShutdownSecs = $state(20);
  let ciRuns = $state<CiWebhookRunView[]>([]);

  // Dry-run modal
  let dryRunDialog = $state<HTMLDialogElement | null>(null);
  let dryRunLoading = $state(false);
  let dryRunReport = $state<DeployDryRunReport | null>(null);
  let dryRunError = $state<string | null>(null);

  let controller: AbortController | null = null;

  async function loadPolicy() {
    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    loading = true;
    try {
      const [pol, runsRes] = await Promise.all([
        getProjectDeployPolicy(project.slug, ctrl.signal),
        listProjectCiRuns(project.slug, ctrl.signal),
      ]);
      if (ctrl.signal.aborted) return;
      triggerMode = pol.trigger_mode;
      ciWorkflowName = pol.ci_workflow_name ?? '';
      ciBranch = pol.ci_branch ?? project.branch ?? 'main';
      imageTagStrategy = pol.image_tag_strategy;
      pollingBotGuard = pol.polling_bot_guard;
      zeroDowntime = pol.zero_downtime_enabled;
      gracefulShutdownSecs = pol.graceful_shutdown_secs;
      ciRuns = runsRes.runs;
    } catch (err) {
      if (isAbortError(err)) return;
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed loading deploy policy',
      };
    } finally {
      if (controller === ctrl) loading = false;
    }
  }

  async function handleSave() {
    if (saving) return;
    saving = true;
    feedback = null;
    try {
      await updateProjectDeployPolicy(project.slug, {
        trigger_mode: triggerMode,
        ci_workflow_name: ciWorkflowName.trim() || null,
        ci_branch: ciBranch.trim() || null,
        image_tag_strategy: imageTagStrategy,
        polling_bot_guard: pollingBotGuard,
        zero_downtime_enabled: zeroDowntime,
        graceful_shutdown_secs: Number(gracefulShutdownSecs) || 20,
      });
      feedback = { kind: 'ok', text: 'CI/CD trigger & deployment reliability policy saved.' };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed saving deploy policy',
      };
    } finally {
      saving = false;
    }
  }

  async function openDryRun() {
    dryRunReport = null;
    dryRunError = null;
    dryRunLoading = true;
    dryRunDialog?.showModal();
    try {
      dryRunReport = await dryRunProjectDeploy(project.slug);
    } catch (err) {
      dryRunError = err instanceof Error ? err.message : 'Dry-run failed';
    } finally {
      dryRunLoading = false;
    }
  }

  $effect(() => {
    const _slug = project.slug;
    if (_slug) void loadPolicy();
  });

  onMount(() => () => controller?.abort());
</script>

<section class="panel-card p-5 space-y-4" aria-label="CI/CD Trigger and Reliability Policy">
  <div class="flex flex-wrap items-start justify-between gap-3">
    <div>
      <h2 class="text-sm font-semibold">CI/CD Trigger &amp; Deployment Reliability</h2>
      <p class="text-xs mt-0.5" style="color: var(--muted);">
        Prevent deploying stale <span class="mono-tabular">:latest</span> images while GitHub Actions
        is building, enforce single-instance polling-bot safety, and preview changes via dry-run.
      </p>
    </div>
    <button
      type="button"
      class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
      onclick={openDryRun}
    >
      Run Deploy Dry-Run
    </button>
  </div>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-md border px-3 py-2 text-xs"
      style={feedback.kind === 'ok'
        ? 'border-color: var(--ok-border); background-color: var(--ok-bg); color: var(--ok);'
        : 'border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);'}
    >
      {feedback.text}
    </div>
  {/if}

  {#if loading}
    <p class="text-xs" style="color: var(--muted);">Loading CI/CD policy…</p>
  {:else}
    <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3 text-xs">
      <label class="space-y-1">
        <span style="color: var(--muted);">Deployment Trigger</span>
        <select class="field-input" bind:value={triggerMode}>
          <option value="git_push">Git push webhook</option>
          <option value="github_actions">Successful GitHub Actions workflow</option>
          <option value="registry_push">Container image publication (GHCR/Registry)</option>
          <option value="manual">Manual deployment only</option>
          <option value="scheduled">Scheduled deployment</option>
        </select>
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">GitHub Workflow Name</span>
        <input
          type="text"
          maxlength="160"
          class="field-input mono-tabular"
          bind:value={ciWorkflowName}
          placeholder="Build and Publish"
          disabled={triggerMode !== 'github_actions'}
        />
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">CI Branch Filter</span>
        <input type="text" maxlength="120" class="field-input mono-tabular" bind:value={ciBranch} placeholder="main" />
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Image Tag Strategy</span>
        <select class="field-input" bind:value={imageTagStrategy}>
          <option value="latest">Floating tag with digest tracking</option>
          <option value="commit_sha">Commit-specific image tag</option>
          <option value="digest">Immutable sha256 digest pin</option>
        </select>
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Graceful Shutdown Timeout (secs)</span>
        <input
          type="number"
          min="1"
          max="600"
          class="field-input mono-tabular"
          bind:value={gracefulShutdownSecs}
        />
      </label>
    </div>

    <div class="flex flex-wrap items-center gap-4 text-xs pt-1">
      <label class="inline-flex items-center gap-1.5">
        <input type="checkbox" bind:checked={pollingBotGuard} />
        <span>Polling bot single-instance guard (never overlap Telegram polling bots)</span>
      </label>
      <label class="inline-flex items-center gap-1.5">
        <input type="checkbox" bind:checked={zeroDowntime} disabled={pollingBotGuard} />
        <span>Zero-downtime rollout (disabled while polling guard is active)</span>
      </label>
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-1.5 text-xs font-medium ml-auto disabled:opacity-60"
        disabled={saving}
        onclick={handleSave}
      >
        {saving ? 'Saving…' : 'Save CI/CD Policy'}
      </button>
    </div>

    {#if ciRuns.length > 0}
      <div class="pt-3 border-t space-y-2">
        <div class="text-xs font-semibold">Recent Webhook &amp; CI Runs</div>
        <div class="space-y-1.5 text-xs">
          {#each ciRuns.slice(0, 8) as r (r.id)}
            <div class="flex flex-wrap items-start justify-between gap-2 rounded border px-3 py-1.5 mono-tabular min-w-0">
              <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 min-w-0 flex-1 wrap-anywhere">
                <span class="font-medium whitespace-nowrap">{r.event_type}</span>
                {#if r.workflow_name}
                  <span class="wrap-anywhere">{r.workflow_name}</span>
                {/if}
                {#if r.run_number !== null}
                  <span class="whitespace-nowrap">#{formatCount(r.run_number)}</span>
                {/if}
                <span class="wrap-anywhere" style="color: var(--muted);">{r.status}{r.conclusion ? ` / ${r.conclusion}` : ''}</span>
              </div>
              <span class="shrink-0 whitespace-nowrap" style="color: var(--muted);">{formatTimestamp(r.received_at)}</span>
            </div>
          {/each}
        </div>
      </div>
    {/if}
  {/if}
</section>

<!-- Dry-Run Preview Modal -->
<dialog bind:this={dryRunDialog} class="ro-modal" aria-labelledby="dryrun-title">
  <div class="flex items-center justify-between gap-3 px-5 py-3.5 border-b shrink-0">
    <h1 id="dryrun-title" class="text-sm font-semibold">Deployment Dry-Run Preview</h1>
    <form method="dialog">
      <button type="submit" class="btn-secondary rounded px-2.5 py-1 text-xs">Close</button>
    </form>
  </div>
  <div class="p-5 overflow-y-auto space-y-4 text-xs">
    {#if dryRunLoading}
      <p style="color: var(--muted);">Resolving remote image digests, env diff, and dependency readiness…</p>
    {:else if dryRunError}
      <p style="color: var(--err);">{dryRunError}</p>
    {:else if dryRunReport}
      <div class="grid grid-cols-2 sm:grid-cols-4 gap-2.5">
        <div class="rounded border p-2.5 min-w-0">
          <div class="text-[10px]" style="color: var(--muted);">Trigger</div>
          <div class="mono-tabular font-medium wrap-anywhere">{dryRunReport.trigger_mode}</div>
        </div>
        <div class="rounded border p-2.5 min-w-0">
          <div class="text-[10px]" style="color: var(--muted);">Est. CPU / RAM</div>
          <div class="mono-tabular font-medium">
            {dryRunReport.estimated_cpu_cores} vCPU / {formatCount(dryRunReport.estimated_memory_mb)} MiB
          </div>
        </div>
        <div class="rounded border p-2.5">
          <div class="text-[10px]" style="color: var(--muted);">Shutdown Grace</div>
          <div class="mono-tabular font-medium">{dryRunReport.graceful_shutdown_secs}s</div>
        </div>
        <div class="rounded border p-2.5">
          <div class="text-[10px]" style="color: var(--muted);">Rollout Mode</div>
          <div class="mono-tabular font-medium">
            {dryRunReport.zero_downtime_effective ? 'Zero-downtime' : 'Stop-before-start'}
          </div>
        </div>
      </div>

      {#if dryRunReport.consistency_warnings.length > 0}
        <div class="rounded border p-3 space-y-1" style="border-color: var(--warn-border); background-color: var(--warn-bg); color: var(--warn);">
          {#each dryRunReport.consistency_warnings as w (w)}
            <div>{w}</div>
          {/each}
        </div>
      {/if}

      {#if dryRunReport.image_changes.length > 0}
        <div class="space-y-1.5">
          <div class="flex flex-wrap items-center gap-1.5 font-semibold">
            <span>Image Digest Changes</span>
            {#if dryRunReport.image_changed_despite_same_git}
              <span class="rounded px-1.5 py-0.5 text-[10px] whitespace-nowrap shrink-0" style="background-color: var(--ok-bg); color: var(--ok);">
                New image detected
              </span>
            {/if}
          </div>
          {#each dryRunReport.image_changes as img (img.service_name)}
            <div class="rounded border p-2.5 mono-tabular space-y-0.5 min-w-0 wrap-anywhere">
              <div class="font-medium wrap-anywhere">{img.service_name} — {img.image_ref}</div>
              <div class="wrap-anywhere" style="color: var(--muted);">
                {img.previous_digest ? img.previous_digest.slice(0, 20) : '(none)'} →
                {img.next_digest ? img.next_digest.slice(0, 20) : '(unresolved)'}
                {#if img.changed}<span style="color: var(--ok);"> (changed)</span>{/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}

      <div class="space-y-1.5">
        <div class="font-semibold">Masked Environment Preview</div>
        <div class="flex flex-wrap gap-1.5 min-w-0">
          {#each dryRunReport.masked_env_diff as item (item.key)}
            <span
              class="rounded border px-2 py-0.5 mono-tabular text-[11px] max-w-full wrap-anywhere"
              style={item.status === 'missing_required'
                ? 'border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);'
                : 'background-color: var(--surface-elevated); color: var(--text);'}
            >
              {item.key}={item.masked_preview}
            </span>
          {/each}
        </div>
      </div>

      {#if onTriggerDeploy && dryRunReport.ready_to_deploy}
        <div class="flex justify-end pt-2 border-t">
          <button
            type="button"
            class="btn-primary rounded-md px-4 py-1.5 text-xs font-medium"
            onclick={() => {
              dryRunDialog?.close();
              onTriggerDeploy?.();
            }}
          >
            Proceed to Deploy
          </button>
        </div>
      {/if}
    {/if}
  </div>
</dialog>
