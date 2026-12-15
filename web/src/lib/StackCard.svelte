<script lang="ts">
  import ActionMenu, { type ActionMenuItem } from './ActionMenu.svelte';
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

  let stackMenuItems = $derived<ActionMenuItem[]>([
    {
      id: 'force-deploy',
      label: 'Force Rebuild All',
      disabled: stackBusy || isStackDeploying || memberCount === 0,
      onSelect: () => onDeployStack(overview.stack.slug, 'force'),
    },
    {
      id: 'start-all',
      label: 'Start All',
      dividerBefore: true,
      disabled: stackBusy || memberCount === 0,
      onSelect: () => onStackLifecycle(overview.stack.slug, 'start'),
    },
    {
      id: 'restart-all',
      label: 'Restart All',
      disabled: stackBusy || memberCount === 0,
      onSelect: () => onStackLifecycle(overview.stack.slug, 'restart'),
    },
    {
      id: 'stop-all',
      label: 'Stop All…',
      tone: 'warn',
      disabled: stackBusy || memberCount === 0,
      onSelect: () => openConfirm('stop'),
    },
    {
      id: 'edit-stack',
      label: 'Edit Stack',
      dividerBefore: true,
      onSelect: () => onEditStack(overview),
    },
    {
      id: 'delete-stack',
      label: 'Delete Stack…',
      tone: 'danger',
      onSelect: () => openConfirm('delete'),
    },
  ]);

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

  function statusDotColor(state: string | null): string {
    if (state === 'succeeded') return 'var(--ok)';
    if (state === 'failed') return 'var(--err)';
    if (state && ['cloning', 'staging', 'activating', 'rolled_back'].includes(state)) {
      return 'var(--warn)';
    }
    return 'var(--muted)';
  }

  function statusLabel(state: string | null): string {
    if (!state) return 'not deployed';
    if (state === 'succeeded') return 'healthy';
    return state.replace(/_/g, ' ');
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
    return 'background-color: var(--bg); color: var(--muted);';
  }

  function formatDuration(ms: number | null): string {
    if (ms === null || ms === undefined) return '';
    if (ms < 1000) return `${ms}ms`;
    return `${(ms / 1000).toFixed(1)}s`;
  }
</script>

<article class="panel-card">
  <!-- Calm 1-Row Stack Header (Identity left, 3 controls + overflow menu right) -->
  <div
    class="px-5 py-4 sm:px-6 sm:py-5 border-b rounded-t-xl space-y-3"
    style="background-color: var(--surface-elevated);"
  >
    <div class="flex flex-col md:flex-row md:items-start md:justify-between gap-3.5">
      <div class="min-w-0 flex-1 space-y-1.5">
        <div class="flex flex-wrap items-center gap-x-2.5 gap-y-1 min-w-0">
          <h2 class="text-base font-semibold tracking-tight wrap-anywhere">
            {overview.stack.name}
          </h2>
          <span
            class="inline-flex items-center gap-1.5 text-xs mono-tabular whitespace-nowrap shrink-0"
            style={memberCount > 0 && healthyCount === memberCount
              ? 'color: var(--ok);'
              : 'color: var(--muted);'}
          >
            <span
              class="h-1.5 w-1.5 rounded-full shrink-0"
              style={`background-color: ${memberCount > 0 && healthyCount === memberCount ? 'var(--ok)' : 'var(--muted)'};`}
            ></span>
            {healthyCount}/{memberCount} healthy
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

        <div
          class="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs"
          style="color: var(--muted);"
        >
          <span class="mono-tabular">{overview.stack.slug}</span>
          <span aria-hidden="true">·</span>
          <span
            class="mono-tabular"
            style={overview.stack.network_mode === 'isolated' ? 'color: var(--accent);' : ''}
            title="Docker bridge network for stack members"
          >
            {overview.network_name}
          </span>
          {#if overview.stack.description}
            <span aria-hidden="true">·</span>
            <span class="wrap-anywhere">{overview.stack.description}</span>
          {/if}
        </div>
      </div>

      <!-- Focused Stack Actions (1 Primary CTA + 2 Secondary + ⋯ Menu) -->
      <div class="flex flex-wrap items-center gap-2 max-w-full min-w-0">
        <button
          type="button"
          class="btn-primary h-8 rounded-md px-3.5 text-xs font-medium whitespace-nowrap disabled:opacity-60"
          disabled={stackBusy || isStackDeploying || memberCount === 0}
          onclick={() => onDeployStack(overview.stack.slug, 'smart')}
          title="Sequentially deploy only members whose Git commit or resolved .env changed"
        >
          {isStackDeploying ? 'Deploying…' : 'Deploy Changed'}
        </button>
        <button
          type="button"
          class="btn-secondary h-8 rounded-md px-3 text-xs font-medium whitespace-nowrap mono-tabular"
          onclick={() => onOpenSharedEnv(overview)}
        >
          Env ({overview.secret_count})
        </button>
        <button
          type="button"
          class="btn-secondary h-8 rounded-md px-3 text-xs font-medium whitespace-nowrap"
          onclick={() => onOpenMembers(overview)}
        >
          Members
        </button>
        <ActionMenu
          label={`More actions for ${overview.stack.name}`}
          items={stackMenuItems}
          disabled={stackBusy}
        />
      </div>
    </div>

    <!-- Quiet Inline Wiring Strip (no nested box-inside-box clutter) -->
    {#if overview.topology_edges.length > 0}
      <div class="pt-3 border-t flex flex-wrap items-center gap-2 text-xs">
        <span class="text-[11px] font-medium uppercase tracking-wider shrink-0" style="color: var(--muted);">
          Wiring
        </span>
        {#each overview.topology_edges as edge (`${edge.from_project_id}->${edge.to_project_id}`)}
          <span
            class="inline-flex items-center gap-1.5 rounded-md border px-2.5 py-0.5 text-[11px] mono-tabular"
            style="background-color: var(--bg); color: var(--text);"
          >
            <span>{edge.from_slug}</span>
            <span style="color: var(--accent);" aria-hidden="true">→</span>
            <span>{edge.to_alias}</span>
            <span style="color: var(--muted);">· {edge.properties.join(', ')}</span>
          </span>
        {/each}
      </div>
    {/if}

    <!-- Live Sequential Deploy Progress Rail -->
    {#if latestSteps.length > 0}
      <div class="pt-3 border-t space-y-2">
        <div class="flex flex-wrap items-center justify-between gap-2 text-[11px]">
          <span class="font-medium uppercase tracking-wider" style="color: var(--muted);">
            Last Deploy · {overview.latest_deploy_job?.result_json?.mode ?? 'smart'} ({overview.latest_deploy_job?.state})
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
              class="inline-flex items-center gap-1.5 rounded-md border px-2 py-0.5 text-[11px] mono-tabular"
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

  <!-- Member Projects Canvas (Railway Dot-Grid Tiles + Clean Copyable Internal Address + ⋯ Menu) -->
  {#if memberCount === 0}
    <div class="px-6 py-8 text-center space-y-2.5">
      <p class="text-sm" style="color: var(--muted);">
        No projects assigned to this stack yet.
      </p>
      <button
        type="button"
        class="btn-secondary rounded-md px-3.5 py-1.5 text-xs font-medium"
        onclick={() => onOpenMembers(overview)}
      >
        + Assign Projects
      </button>
    </div>
  {:else}
    <div class="p-4 sm:p-5">
      <div class="rw-canvas p-4 sm:p-5">
        <div class="rw-grid">
          {#each overview.members as m (m.project.id)}
            {@const internalAddr = m.project.port
              ? `http://${m.effective_alias}:${m.project.port}`
              : m.effective_alias}
            {@const projBusy = busyProjectAction?.startsWith(`${m.project.slug}:`) ?? false}
            {@const memberMenuItems: ActionMenuItem[] = [
              {
                id: 'deploy',
                label: 'Deploy project',
                disabled: projBusy || isStackDeploying,
                onSelect: () => onDeployProject(m.project.slug),
              },
              {
                id: 'start',
                label: 'Start',
                dividerBefore: true,
                disabled: projBusy,
                onSelect: () => onProjectLifecycle(m.project.slug, 'start'),
              },
              {
                id: 'restart',
                label: 'Restart',
                disabled: projBusy,
                onSelect: () => onProjectLifecycle(m.project.slug, 'restart'),
              },
              {
                id: 'stop',
                label: 'Stop',
                tone: 'danger',
                disabled: projBusy,
                dividerBefore: true,
                onSelect: () => onProjectLifecycle(m.project.slug, 'stop'),
              },
            ]}

            <div class="rw-tile p-4 flex flex-col justify-between gap-3.5 min-w-0">
              <!-- Tile Header -->
              <div class="flex items-start justify-between gap-2 min-w-0">
                <button
                  type="button"
                  class="flex items-center gap-2.5 min-w-0 flex-1 text-left"
                  onclick={() => onOpenProject(m.project.slug)}
                >
                  <span
                    class="h-8 w-8 rounded-lg border inline-flex items-center justify-center text-[11px] font-semibold mono-tabular shrink-0"
                    style="background-color: var(--bg); border-color: var(--border); color: var(--muted);"
                    title="Deploy order (lower deploys first; stop runs in reverse)"
                  >
                    #{m.project.deploy_order}
                  </span>
                  <div class="min-w-0 flex-1">
                    <div class="text-sm font-semibold truncate" title={m.project.name}>
                      {m.project.name}
                    </div>
                    <div class="text-[11px] mono-tabular truncate" style="color: var(--muted);">
                      {m.project.slug} · {m.project.runtime}
                    </div>
                  </div>
                </button>

                <ActionMenu
                  label={`Lifecycle actions for ${m.project.name}`}
                  items={memberMenuItems}
                  disabled={projBusy}
                  compact
                />
              </div>

              <!-- Internal Stack Address & Warnings -->
              <div class="space-y-2 min-w-0">
                <div class="flex flex-wrap items-center gap-1.5 text-[11px] mono-tabular min-w-0">
                  <button
                    type="button"
                    class="rounded px-1.5 py-0.5 border truncate max-w-full transition-colors"
                    style={copiedAlias === m.project.id
                      ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                      : 'background-color: var(--bg); border-color: var(--border); color: var(--text);'}
                    title="Click to copy internal stack address"
                    onclick={() => copyAddress(m.project.id, internalAddr)}
                  >
                    {copiedAlias === m.project.id ? 'Copied!' : internalAddr}
                  </button>
                  {#if m.stale_env}
                    <span
                      class="rounded px-1.5 py-0.5 text-[10px] font-sans font-medium whitespace-nowrap shrink-0"
                      style="background-color: var(--warn-bg); color: var(--warn);"
                      title="Stack or project environment changed since last deploy"
                    >
                      Env changed
                    </span>
                  {/if}
                </div>

                {#if m.env_error}
                  <p class="text-[11px] wrap-anywhere" style="color: var(--err);">
                    {m.env_error}
                  </p>
                {/if}
              </div>

              <!-- Tile Footer: Status + Commit + Manage -->
              <div
                class="pt-3 border-t flex items-center justify-between gap-2 text-xs min-w-0"
                style="border-color: var(--border-subtle);"
              >
                <span
                  class="inline-flex items-center gap-1.5 font-medium min-w-0 truncate"
                  style={`color: ${statusDotColor(m.latest_deployment_state)};`}
                >
                  <span
                    class="h-2 w-2 rounded-full shrink-0"
                    style={`background-color: ${statusDotColor(m.latest_deployment_state)};`}
                    aria-hidden="true"
                  ></span>
                  <span class="shrink-0">{statusLabel(m.latest_deployment_state)}</span>
                  {#if m.latest_commit_sha}
                    <span class="font-normal mono-tabular truncate" style="color: var(--muted);">
                      · {m.latest_commit_sha}
                    </span>
                  {/if}
                </span>

                <button
                  type="button"
                  class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium whitespace-nowrap shrink-0"
                  onclick={() => onOpenProject(m.project.slug)}
                >
                  Manage
                </button>
              </div>
            </div>
          {/each}
        </div>
      </div>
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
