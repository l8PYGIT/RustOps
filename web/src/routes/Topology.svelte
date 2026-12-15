<script lang="ts">
  import { onMount } from 'svelte';
  import {
    connectTopologyLink,
    formatCount,
    getTopologyGraph,
    isAbortError,
    type TopologyGraph,
    type TopologyNode,
  } from '../lib/api';

  let loading = $state(true);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);
  let graph = $state<TopologyGraph | null>(null);
  let selectedNode = $state<TopologyNode | null>(null);

  // Selective private connectivity form
  let srcProject = $state('');
  let targetKind = $state<'project' | 'postgres' | 'redis' | 'external'>('project');
  let targetRef = $state('');
  let connecting = $state(false);

  let controller: AbortController | null = null;
  const PAGE_SIZE = 50;
  let nodesPage = $state(1);

  let totalNodePages = $derived(
    graph ? Math.max(1, Math.ceil(graph.nodes.length / PAGE_SIZE)) : 1,
  );
  let visibleNodes = $derived(
    graph ? graph.nodes.slice((nodesPage - 1) * PAGE_SIZE, nodesPage * PAGE_SIZE) : [],
  );

  function healthColor(h: string): string {
    switch (h) {
      case 'healthy':
        return 'var(--ok)';
      case 'degraded':
        return 'var(--warn)';
      case 'missing':
        return 'var(--err)';
      default:
        return 'var(--muted)';
    }
  }

  async function loadGraph() {
    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    loading = true;
    errorMessage = null;
    try {
      graph = await getTopologyGraph(ctrl.signal);
      nodesPage = 1;
    } catch (err) {
      if (isAbortError(err)) return;
      errorMessage = err instanceof Error ? err.message : 'Failed loading dependency graph';
    } finally {
      if (controller === ctrl) loading = false;
    }
  }

  async function handleConnect(e: Event) {
    e.preventDefault();
    if (connecting || !srcProject.trim() || !targetRef.trim()) return;
    connecting = true;
    feedback = null;
    try {
      await connectTopologyLink({
        source_project: srcProject.trim(),
        target_kind: targetKind,
        target_ref: targetRef.trim(),
      });
      feedback = {
        kind: 'ok',
        text: `Private dependency link recorded: ${srcProject} → ${targetKind}:${targetRef} (sidecars remain isolated).`,
      };
      targetRef = '';
      await loadGraph();
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Connect failed' };
    } finally {
      connecting = false;
    }
  }

  onMount(() => {
    void loadGraph();
    return () => controller?.abort();
  });
</script>

<div class="space-y-6">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div>
      <h1 class="text-xl font-semibold tracking-tight">Network &amp; Dependency Topology</h1>
      <p class="text-xs mt-1" style="color: var(--muted);">
        Interactive dependency graph covering Projects, Compose services, PostgreSQL, Redis,
        Docker networks, and persistent Volumes. Sidecars are never auto-attached to shared bridges.
      </p>
    </div>
    <button
      type="button"
      class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
      onclick={() => void loadGraph()}
    >
      Refresh Graph
    </button>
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

  {#if errorMessage}
    <div role="alert" class="panel-card p-4 text-xs" style="border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);">
      {errorMessage}
    </div>
  {:else if loading}
    <div class="panel-card p-6 text-xs" style="color: var(--muted);">Building live dependency graph…</div>
  {:else if graph}
    {#if graph.diagnostics.length > 0}
      <div class="panel-card p-4 space-y-1.5 text-xs" style="border-color: var(--warn-border); background-color: var(--warn-bg);">
        <div class="font-semibold" style="color: var(--warn);">Topology Diagnostics &amp; Drift</div>
        {#each graph.diagnostics as d (d.code + d.message)}
          <div style="color: var(--warn);">[{d.code}] {d.message}</div>
        {/each}
      </div>
    {/if}

    <div class="grid grid-cols-1 lg:grid-cols-3 gap-5">
      <div class="lg:col-span-2 panel-card p-5 space-y-4">
        <h2 class="text-sm font-semibold">
          Live Nodes ({formatCount(graph.nodes.length)}) &amp; Directional Edges ({formatCount(graph.edges.length)})
        </h2>

        {#if graph.nodes.length === 0}
          <p class="text-xs" style="color: var(--muted);">
            Create or import projects to visualize their service, database, cache, and volume topology.
          </p>
        {:else}
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            {#each visibleNodes as node (node.id)}
              <button
                type="button"
                class="choice-card p-3 text-left space-y-1 min-w-0"
                data-selected={selectedNode?.id === node.id}
                onclick={() => (selectedNode = node)}
              >
                <div class="flex items-center justify-between gap-2 min-w-0">
                  <span class="inline-flex items-center gap-2 text-xs font-semibold min-w-0 flex-1">
                    <span
                      class="h-2 w-2 rounded-full shrink-0"
                      style={`background-color: ${healthColor(node.health)};`}
                    ></span>
                    <span class="truncate" title={node.label}>{node.label}</span>
                  </span>
                  <span class="rounded border px-1.5 py-0.5 text-[10px] uppercase whitespace-nowrap shrink-0" style="color: var(--muted);">
                    {node.kind}
                  </span>
                </div>
                {#if node.detail}
                  <div class="text-[11px] mono-tabular truncate" title={node.detail} style="color: var(--muted);">
                    {node.detail}
                  </div>
                {/if}
              </button>
            {/each}
          </div>

          {#if totalNodePages > 1}
            <div class="flex flex-wrap items-center justify-between gap-2 pt-1 text-xs" style="color: var(--muted);">
              <span class="mono-tabular">
                Showing {formatCount((nodesPage - 1) * PAGE_SIZE + 1)}–{formatCount(Math.min(nodesPage * PAGE_SIZE, graph.nodes.length))} of {formatCount(graph.nodes.length)} nodes
              </span>
              <div class="flex items-center gap-1.5">
                <button
                  type="button"
                  class="btn-secondary rounded px-2.5 py-1 text-xs disabled:opacity-50"
                  disabled={nodesPage <= 1}
                  onclick={() => (nodesPage = Math.max(1, nodesPage - 1))}
                >
                  Previous
                </button>
                <span class="mono-tabular">Page {nodesPage} / {totalNodePages}</span>
                <button
                  type="button"
                  class="btn-secondary rounded px-2.5 py-1 text-xs disabled:opacity-50"
                  disabled={nodesPage >= totalNodePages}
                  onclick={() => (nodesPage = Math.min(totalNodePages, nodesPage + 1))}
                >
                  Next
                </button>
              </div>
            </div>
          {/if}

          {#if graph.edges.length > 0}
            <div class="pt-3 border-t space-y-1.5 text-xs">
              <div class="font-medium" style="color: var(--muted);">
                Dependency Direction
                {#if graph.edges.length > 200}
                  <span> (showing first 200 of {formatCount(graph.edges.length)})</span>
                {/if}
              </div>
              <div class="space-y-1 max-h-56 overflow-y-auto mono-tabular text-[11px]">
                {#each graph.edges.slice(0, 200) as edge, idx (idx)}
                  <div class="flex flex-wrap items-center gap-x-1.5 gap-y-0.5 min-w-0 wrap-anywhere">
                    <span class="wrap-anywhere">{edge.from}</span>
                    <span class="wrap-anywhere" style="color: var(--accent);">—[{edge.relation}]→</span>
                    <span class="wrap-anywhere">{edge.to}</span>
                    {#if !edge.required}
                      <span class="whitespace-nowrap" style="color: var(--muted);">(optional)</span>
                    {/if}
                  </div>
                {/each}
              </div>
            </div>
          {/if}
        {/if}
      </div>

      <form class="panel-card p-5 space-y-3 text-xs h-fit" onsubmit={handleConnect}>
        <h2 class="text-sm font-semibold">Private Consumer Connectivity</h2>
        <p style="color: var(--muted);">
          Explicitly link a consumer project to an infrastructure service or peer project without
          exposing unrelated sidecars.
        </p>
        <label class="block space-y-1">
          <span style="color: var(--muted);">Source Project Slug</span>
          <input type="text" maxlength="120" class="field-input mono-tabular" bind:value={srcProject} placeholder="loopy-drive" required />
        </label>
        <label class="block space-y-1">
          <span style="color: var(--muted);">Target Kind</span>
          <select class="field-input" bind:value={targetKind}>
            <option value="project">Project / Internal API</option>
            <option value="postgres">PostgreSQL</option>
            <option value="redis">Redis / Valkey</option>
            <option value="external">External Service</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span style="color: var(--muted);">Target Identifier</span>
          <input type="text" maxlength="120" class="field-input mono-tabular" bind:value={targetRef} placeholder="selfl8-server" required />
        </label>
        <button
          type="submit"
          class="btn-primary w-full rounded-md px-3 py-2 text-xs font-medium disabled:opacity-60"
          disabled={connecting}
        >
          {connecting ? 'Connecting…' : 'Add Private Link'}
        </button>
      </form>
    </div>
  {/if}
</div>
