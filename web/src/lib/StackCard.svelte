<script lang="ts">
  import type {
    ProjectLifecycleAction,
    StackDeployMode,
    StackOverviewView,
  } from './api';

  interface Props {
    overview: StackOverviewView;
    busyStackAction: string | null;
    busyProjectAction: string | null;
    onOpenProject: (slug: string) => void;
    onDeployProject: (slug: string) => void;
    onProjectLifecycle: (slug: string, action: ProjectLifecycleAction) => void;
    onDeployStack: (slug: string, mode: StackDeployMode) => void;
    onStackLifecycle: (slug: string, action: ProjectLifecycleAction) => void;
    onOpenMembers: (overview: StackOverviewView) => void;
    onOpenSharedEnv: (overview: StackOverviewView) => void;
    onEditStack: (overview: StackOverviewView) => void;
    onDeleteStack: (overview: StackOverviewView) => void;
  }

  let {
    overview,
    busyStackAction,
    busyProjectAction,
    onOpenProject,
    onDeployProject,
    onProjectLifecycle,
    onDeployStack,
    onStackLifecycle,
    onOpenMembers,
    onOpenSharedEnv,
    onEditStack,
    onDeleteStack,
  }: Props = $props();

  let copiedAlias = $state<string | null>(null);
  let confirmDialog = $state<HTMLDialogElement | null>(null);
  let pendingConfirm = $state<'stop' | 'delete' | null>(null);

  let memberCount = $derived(overview.members.length);
  let healthyCount = $derived(
    overview.members.filter((m) => m.latest_deployment_state === 'succeeded').length,
  );
  let staleCount = $derived(overview.members.filter((m) => m.stale_env).length);
  let envErrorCount = $derived(overview.members.filter((m) => Boolean(m.env_error)).length);
  let latestSteps = $derived(overview.latest_deploy_job?.result_json?.steps ?? []);
  let isStackDeploying = $derived(
    overview.latest_deploy_job?.state === 'queued' ||
      overview.latest_deploy_job?.state === 'running',
  );
  let stackBusy = $derived(busyStackAction?.startsWith(`${overview.stack.slug}:`) ?? false);

  function openConfirm(kind: 'stop' | 'delete') {
    pendingConfirm = kind;
    if (confirmDialog && !confirmDialog.open) {
      confirmDialog.showModal();
    }
  }

  function closeConfirm() {
    if (confirmDialog?.open) {
      confirmDialog.close();
    }
    pendingConfirm = null;
  }

  function handleConfirmSubmit() {
    const kind = pendingConfirm;
    closeConfirm();
    if (kind === 'stop') {
      onStackLifecycle(overview.stack.slug, 'stop');
    } else if (kind === 'delete') {
      onDeleteStack(overview);
    }
  }

  async function copyAddress(key: string, value: string) {
    try {
      await navigator.clipboard.writeText(value);
      copiedAlias = key;
      setTimeout(() => {
        if (copiedAlias === key) copiedAlias = null;
      }, 1800);
    } catch {
      // Clipboard unavailable in insecure context
    }
  }

  function memberBadgeStyle(state: string | null): string {
    if (state === 'succeeded') {
      return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
    }
    if (state === 'failed') {
      return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
    }
    if (state && ['cloning', 'staging', 'activating', 'rolled_back'].includes(state)) {
      return 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);';
    }
    return 'background-color: var(--surface-elevated); color: var(--muted);';
  }

  function stepBadgeStyle(status: string): string {
    if (status === 'succeeded') {
      return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
    }
    if (status === 'failed' || status === 'aborted') {
      return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
    }
    if (status === 'deploying' || status === 'checking') {
      return 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--accent);';
    }
    if (status === 'skipped') {
      return 'background-color: var(--surface-elevated); color: var(--muted);';
    }
    return 'background-color: var(--bg); color: var(--muted);';
  }

  function formatDuration(ms: number | null): string {
    if (ms === null || ms === undefined) return '';
    if (ms < 1000) return `${ms}ms`;
    return `${(ms / 1000).toFixed(1)}s`;
  }
</script>

<article class="panel-card overflow-hidden">
  <!-- Stack Header -->
  <div
    class="p-4 sm:p-5 border-b space-y-3"
    style="background-color: var(--surface-elevated);"
  >
    <div class="space-y-2.5">
      <div class="min-w-0 space-y-1">
        <div class="flex flex-wrap items-center gap-2 min-w-0">
          <h2 class="text-base font-semibold tracking-tight wrap-anywhere">
            {overview.stack.name}
          </h2>
          <span
            class="rounded-full border px-2 py-0.5 text-[11px] font-medium mono-tabular whitespace-nowrap shrink-0"
            style="background-color: var(--bg); color: var(--muted);"
          >
            {overview.stack.slug}
          </span>
          <span
            class="rounded-full border px-2 py-0.5 text-[11px] font-medium mono-tabular whitespace-nowrap shrink-0"
            style={memberCount > 0 && healthyCount === memberCount
              ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
              : 'background-color: var(--bg); color: var(--muted);'}
          >
            {healthyCount}/{memberCount} {memberCount === 1 ? 'project' : 'projects'} healthy
          </span>
          <span
            class="rounded-full border px-2 py-0.5 text-[11px] font-medium mono-tabular whitespace-nowrap shrink-0"
            style={overview.stack.network_mode === 'isolated'
              ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--accent);'
              : 'background-color: var(--bg); color: var(--muted);'}
            title="Docker bridge network for stack members"
          >
            net: {overview.network_name}
          </span>
          {#if staleCount > 0}
            <span
              class="rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap shrink-0"
              style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
            >
              {staleCount} env changed
            </span>
          {/if}
          {#if envErrorCount > 0}
            <span
              class="rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap shrink-0"
              style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
            >
              {envErrorCount} env error
            </span>
          {/if}
        </div>
        {#if overview.stack.description}
          <p class="text-xs wrap-anywhere" style="color: var(--muted);">
            {overview.stack.description}
          </p>
        {/if}
      </div>

      <!-- Stack-level Actions -->
      <div class="flex flex-wrap items-center gap-1.5 max-w-full min-w-0">
        <button
          type="button"
          class="btn-primary rounded-md px-3 py-1.5 text-xs font-medium whitespace-nowrap disabled:opacity-60"
          disabled={stackBusy || isStackDeploying || memberCount === 0}
          onclick={() => onDeployStack(overview.stack.slug, 'smart')}
          title="Sequentially deploy only members whose Git commit or resolved .env changed"
        >
          {isStackDeploying ? 'Deploying…' : 'Deploy Changed'}
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap disabled:opacity-60"
          disabled={stackBusy || isStackDeploying || memberCount === 0}
          onclick={() => onDeployStack(overview.stack.slug, 'force')}
          title="Force sequential rebuild of every member in deploy order"
        >
          Force All
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap disabled:opacity-60"
          disabled={stackBusy || memberCount === 0}
          onclick={() => onStackLifecycle(overview.stack.slug, 'start')}
        >
          Start
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap disabled:opacity-60"
          disabled={stackBusy || memberCount === 0}
          onclick={() => onStackLifecycle(overview.stack.slug, 'restart')}
        >
          Restart
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap disabled:opacity-60"
          style="color: var(--warn);"
          disabled={stackBusy || memberCount === 0}
          onclick={() => openConfirm('stop')}
        >
          Stop
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap mono-tabular"
          onclick={() => onOpenSharedEnv(overview)}
        >
          Shared Env ({overview.secret_count})
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap"
          onclick={() => onOpenMembers(overview)}
        >
          Members &amp; Order
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap"
          onclick={() => onEditStack(overview)}
        >
          Edit
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap"
          style="color: var(--err);"
          onclick={() => openConfirm('delete')}
        >
          Delete
        </button>
      </div>
    </div>

    <!-- Auto-Wired Topology Strip -->
    {#if overview.topology_edges.length > 0}
      <div
        class="rounded-md border px-3 py-2 flex flex-wrap items-center gap-2 text-[11px]"
        style="background-color: var(--bg);"
      >
        <span class="font-medium shrink-0" style="color: var(--muted);">Wiring:</span>
        {#each overview.topology_edges as edge (`${edge.from_project_id}->${edge.to_project_id}`)}
          <span
            class="inline-flex items-center gap-1 rounded border px-2 py-0.5 mono-tabular"
            style="background-color: var(--surface); color: var(--text);"
          >
            <span>{edge.from_slug}</span>
            <span style="color: var(--accent);">→</span>
            <span>{edge.to_alias}</span>
            <span style="color: var(--muted);">({edge.properties.join(', ')})</span>
          </span>
        {/each}
      </div>
    {/if}

    <!-- Live Sequential Deploy Progress Rail -->
    {#if latestSteps.length > 0}
      <div
        class="rounded-md border px-3 py-2 space-y-1.5"
        style="background-color: var(--bg);"
      >
        <div class="flex flex-wrap items-center justify-between gap-2 text-[11px]">
          <span class="font-medium" style="color: var(--muted);">
            Last Stack Deploy ({overview.latest_deploy_job?.result_json?.mode ?? 'smart'} · {overview.latest_deploy_job?.state})
          </span>
          {#if overview.latest_deploy_job?.error_message}
            <span class="wrap-anywhere" style="color: var(--err);">
              {overview.latest_deploy_job.error_message}
            </span>
          {/if}
        </div>
        <div class="flex flex-wrap items-center gap-1.5">
          {#each latestSteps as step, idx (step.project_id)}
            {#if idx > 0}
              <span class="text-xs" style="color: var(--muted);" aria-hidden="true">→</span>
            {/if}
            <span
              class="inline-flex items-center gap-1.5 rounded border px-2 py-0.5 text-[11px] mono-tabular"
              style={stepBadgeStyle(step.status)}
              title={step.reason ?? step.status}
            >
              <span>#{step.deploy_order} {step.alias}</span>
              <span class="opacity-80">{step.status}</span>
              {#if step.duration_ms !== null}
                <span class="opacity-70">{formatDuration(step.duration_ms)}</span>
              {/if}
            </span>
          {/each}
        </div>
      </div>
    {/if}
  </div>

  <!-- Member Projects List -->
  {#if memberCount === 0}
    <div class="p-6 text-center space-y-2">
      <p class="text-sm" style="color: var(--muted);">
        No projects assigned to this stack yet.
      </p>
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
        onclick={() => onOpenMembers(overview)}
      >
        + Assign Projects
      </button>
    </div>
  {:else}
    <div class="divide-y">
      {#each overview.members as m (m.project.id)}
        {@const internalAddr = m.project.port
          ? `http://${m.effective_alias}:${m.project.port}`
          : m.effective_alias}
        {@const projBusy = busyProjectAction?.startsWith(`${m.project.slug}:`) ?? false}
        <div class="p-3.5 sm:px-5 flex flex-wrap items-center justify-between gap-3 table-row">
          <div class="flex items-start gap-3 min-w-0 flex-1 basis-60">
            <span
              class="rounded border px-2 py-0.5 text-xs font-semibold mono-tabular shrink-0 mt-0.5"
              style="background-color: var(--bg); color: var(--muted);"
              title="Deploy order (lower deploys first; stop runs in reverse)"
            >
              #{m.project.deploy_order}
            </span>
            <div class="min-w-0 flex-1 basis-64 space-y-1">
              <div class="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  class="text-sm font-semibold hover:underline truncate max-w-full text-left"
                  onclick={() => onOpenProject(m.project.slug)}
                >
                  {m.project.name}
                </button>
                <span
                  class="rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap shrink-0"
                  style={memberBadgeStyle(m.latest_deployment_state)}
                >
                  {m.latest_deployment_state ?? 'never deployed'}
                </span>
                <button
                  type="button"
                  class="rounded border px-2 py-0.5 text-[11px] mono-tabular whitespace-nowrap shrink-0"
                  style="background-color: var(--bg); color: var(--muted);"
                  title="Click to copy internal stack address"
                  onclick={() => copyAddress(m.project.id, internalAddr)}
                >
                  {copiedAlias === m.project.id ? 'Copied!' : internalAddr}
                </button>
                {#if m.stale_env}
                  <span
                    class="rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap shrink-0"
                    style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
                    title="Stack or project environment changed since last deploy"
                  >
                    Env changed
                  </span>
                {/if}
              </div>

              <div class="flex flex-wrap items-center gap-2 text-[11px] mono-tabular" style="color: var(--muted);">
                <span>{m.project.slug}</span>
                <span>·</span>
                <span>{m.project.runtime}</span>
                {#if m.project.port}
                  <span>·</span>
                  <span>127.0.0.1:{m.project.port}</span>
                {/if}
                {#if m.latest_commit_sha}
                  <span>·</span>
                  <span>{m.latest_commit_sha}</span>
                {/if}
              </div>

              {#if m.env_error}
                <p class="text-xs wrap-anywhere" style="color: var(--err);">
                  {m.env_error}
                </p>
              {/if}
            </div>
          </div>

          <!-- Independent Per-Project Controls -->
          <div class="flex flex-wrap items-center gap-1.5 max-w-full min-w-0">
            <button
              type="button"
              class="btn-primary rounded-md px-2.5 py-1 text-xs font-medium whitespace-nowrap disabled:opacity-60"
              disabled={projBusy || isStackDeploying}
              onclick={() => onDeployProject(m.project.slug)}
            >
              Deploy
            </button>
            <button
              type="button"
              class="btn-secondary rounded-md px-2 py-1 text-xs font-medium whitespace-nowrap disabled:opacity-60"
              disabled={projBusy}
              onclick={() => onProjectLifecycle(m.project.slug, 'start')}
              title="Start this project only"
            >
              Start
            </button>
            <button
              type="button"
              class="btn-secondary rounded-md px-2 py-1 text-xs font-medium whitespace-nowrap disabled:opacity-60"
              disabled={projBusy}
              onclick={() => onProjectLifecycle(m.project.slug, 'restart')}
              title="Restart this project only"
            >
              Restart
            </button>
            <button
              type="button"
              class="btn-secondary rounded-md px-2 py-1 text-xs font-medium whitespace-nowrap disabled:opacity-60"
              disabled={projBusy}
              onclick={() => onProjectLifecycle(m.project.slug, 'stop')}
              title="Stop this project only"
            >
              Stop
            </button>
            <button
              type="button"
              class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium whitespace-nowrap"
              onclick={() => onOpenProject(m.project.slug)}
            >
              Manage
            </button>
          </div>
        </div>
      {/each}
    </div>
  {/if}
</article>

<!-- Native confirmation modal for destructive Stack actions (Stop / Delete) -->
<dialog
  bind:this={confirmDialog}
  class="ro-modal"
  aria-labelledby={`confirm-title-${overview.stack.id}`}
  oncancel={() => (pendingConfirm = null)}
>
  <div class="p-5 space-y-4">
    <h1 id={`confirm-title-${overview.stack.id}`} class="text-base font-semibold">
      {#if pendingConfirm === 'stop'}
        Stop all projects in "{overview.stack.name}"?
      {:else}
        Delete stack "{overview.stack.name}"?
      {/if}
    </h1>
    <p class="text-sm leading-relaxed" style="color: var(--muted);">
      {#if pendingConfirm === 'stop'}
        RustOps will stop all {memberCount} member {memberCount === 1 ? 'project' : 'projects'} in reverse deploy order (consumers first, core backends last).
      {:else}
        Deleting this stack removes its shared stack variables and cleans up its isolated Docker bridge (<span class="mono-tabular">{overview.network_name}</span>). Your member projects will <strong>not</strong> be deleted — they will safely become Standalone projects.
      {/if}
    </p>
    <div class="flex items-center justify-end gap-2 pt-2">
      <!-- svelte-ignore a11y_autofocus -->
      <button
        type="button"
        class="btn-secondary rounded-md px-3.5 py-2 text-xs font-medium"
        autofocus
        onclick={closeConfirm}
      >
        Cancel
      </button>
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium"
        style={pendingConfirm === 'delete'
          ? 'background-color: var(--err); color: #ffffff;'
          : 'background-color: var(--warn); color: #09090b;'}
        onclick={handleConfirmSubmit}
      >
        {pendingConfirm === 'stop' ? 'Stop Stack' : 'Delete Stack'}
      </button>
    </div>
  </div>
</dialog>
