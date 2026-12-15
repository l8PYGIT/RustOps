<script lang="ts">
  import DeployPolicyAndDryRun from '../lib/DeployPolicyAndDryRun.svelte';
  import ProjectLogsPanel from '../lib/ProjectLogsPanel.svelte';
  import ProjectRuntimeServicesTab from '../lib/ProjectRuntimeServicesTab.svelte';
  import RedisWizardPanel from '../lib/RedisWizardPanel.svelte';
  import Alerts from '../routes/Alerts.svelte';
  import Monitoring from '../routes/Monitoring.svelte';
  import Topology from '../routes/Topology.svelte';
  import Volumes from '../routes/Volumes.svelte';
  import {
    DEMO_PROJECT,
    installDevBreakFetchMock,
    setBreakMode,
    type BreakMode,
    type BreakSurface,
  } from './breakFixtures';

  const MODES: { id: BreakMode; label: string }[] = [
    { id: 'demo', label: 'Demo data' },
    { id: 'worst', label: 'Worst case' },
    { id: 'empty', label: 'Empty' },
    { id: 'one', label: 'One' },
    { id: 'huge', label: '1,000 rows' },
  ];

  const SURFACES: { id: BreakSurface; label: string }[] = [
    { id: 'services', label: 'Runtime Services' },
    { id: 'volumes', label: 'Volumes' },
    { id: 'logs', label: 'Logs' },
    { id: 'redis', label: 'Redis Wizard' },
    { id: 'deploy', label: 'CI & Dry-Run' },
    { id: 'topology', label: 'Topology' },
    { id: 'monitoring', label: 'Monitoring' },
    { id: 'alerts', label: 'Alerts' },
  ];

  function readInitialMode(): BreakMode {
    const raw = new URLSearchParams(window.location.search).get('break_ui');
    if (raw === 'demo' || raw === 'worst' || raw === 'empty' || raw === 'one' || raw === 'huge') {
      return raw;
    }
    return 'demo';
  }

  function readInitialSurface(): BreakSurface {
    const raw = new URLSearchParams(window.location.search).get('surface');
    if (SURFACES.some((s) => s.id === raw)) return raw as BreakSurface;
    return 'services';
  }

  const initialMode = readInitialMode();
  let mode = $state<BreakMode>(initialMode);
  let surface = $state<BreakSurface>(readInitialSurface());
  let theme = $state<'dark' | 'light'>(
    new URLSearchParams(window.location.search).get('theme') === 'light' ? 'light' : 'dark',
  );
  let dir = $state<'ltr' | 'rtl'>(
    new URLSearchParams(window.location.search).get('dir') === 'rtl' ? 'rtl' : 'ltr',
  );

  // Install fetch stub before first render of child components
  setBreakMode(initialMode);
  installDevBreakFetchMock();

  function syncUrl() {
    const url = new URL(window.location.href);
    url.searchParams.set('break_ui', mode);
    url.searchParams.set('surface', surface);
    url.searchParams.set('theme', theme);
    url.searchParams.set('dir', dir);
    window.history.replaceState({}, '', url.toString());
  }

  function selectMode(next: BreakMode) {
    mode = next;
    setBreakMode(next);
    syncUrl();
  }

  function selectSurface(next: BreakSurface) {
    surface = next;
    syncUrl();
  }

  $effect(() => {
    document.documentElement.dataset.theme = theme;
    document.documentElement.dir = dir;
  });
</script>

<div class="min-h-screen pb-24" style="background-color: var(--bg); color: var(--text);">
  <!-- Dev surface switcher bar -->
  <div class="border-b px-4 py-2.5 flex flex-wrap items-center justify-between gap-2" style="background-color: var(--surface);">
    <div class="flex flex-wrap items-center gap-1.5">
      {#each SURFACES as s (s.id)}
        <button
          type="button"
          class="rounded px-2.5 py-1 text-xs font-medium"
          style={surface === s.id
            ? 'background-color: var(--accent); color: #fff;'
            : 'background-color: var(--surface-elevated); color: var(--muted);'}
          onclick={() => selectSurface(s.id)}
        >
          {s.label}
        </button>
      {/each}
    </div>
    <div class="flex items-center gap-1.5 text-xs">
      <button
        type="button"
        class="btn-secondary rounded px-2 py-1 text-xs"
        onclick={() => {
          theme = theme === 'dark' ? 'light' : 'dark';
          syncUrl();
        }}
      >
        Theme: {theme}
      </button>
      <button
        type="button"
        class="btn-secondary rounded px-2 py-1 text-xs"
        onclick={() => {
          dir = dir === 'ltr' ? 'rtl' : 'ltr';
          syncUrl();
        }}
      >
        Dir: {dir.toUpperCase()}
      </button>
    </div>
  </div>

  <!-- Render unmodified real v2.4 component keyed by mode so switch is instant -->
  <main class="max-w-6xl mx-auto p-4 sm:p-6">
    {#key `${surface}:${mode}`}
      {#if surface === 'services'}
        <ProjectRuntimeServicesTab project={DEMO_PROJECT} />
      {:else if surface === 'volumes'}
        <Volumes />
      {:else if surface === 'logs'}
        <ProjectLogsPanel project={DEMO_PROJECT} />
      {:else if surface === 'redis'}
        <RedisWizardPanel project={DEMO_PROJECT} />
      {:else if surface === 'deploy'}
        <DeployPolicyAndDryRun project={DEMO_PROJECT} />
      {:else if surface === 'topology'}
        <Topology />
      {:else if surface === 'monitoring'}
        <Monitoring />
      {:else if surface === 'alerts'}
        <Alerts />
      {/if}
    {/key}
  </main>

  <!-- Plain neutral dev-only bottom-center toggle chrome -->
  <div
    role="group"
    aria-label="Break UI data mode"
    style="position: fixed; bottom: 16px; left: 50%; transform: translateX(-50%); z-index: 9999; display: inline-flex; align-items: center; gap: 2px; padding: 3px; border-radius: 9999px; background: #e5e7eb; border: 1px solid #d1d5db; box-shadow: 0 4px 16px rgba(0,0,0,0.25); font-family: system-ui, -apple-system, sans-serif; font-size: 12px; max-width: calc(100vw - 16px); overflow-x: auto;"
  >
    {#each MODES as m (m.id)}
      <button
        type="button"
        aria-pressed={mode === m.id}
        onclick={() => selectMode(m.id)}
        style={mode === m.id
          ? 'background: #ffffff; color: #111827; font-weight: 600; border: none; border-radius: 9999px; padding: 5px 11px; cursor: pointer; white-space: nowrap; box-shadow: 0 1px 2px rgba(0,0,0,0.12);'
          : 'background: transparent; color: #374151; font-weight: 500; border: none; border-radius: 9999px; padding: 5px 11px; cursor: pointer; white-space: nowrap;'}
      >
        {m.label}
      </button>
    {/each}
  </div>
</div>
