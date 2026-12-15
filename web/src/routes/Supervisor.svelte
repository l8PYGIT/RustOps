<script lang="ts">
  import { onMount, tick } from 'svelte';
  import ActionMenu from '../lib/ActionMenu.svelte';
  import {
    ApiClientError,
    createSupervisorInstance,
    deleteSupervisorConfig,
    deleteSupervisorInstance,
    formatBytes,
    formatTimestamp,
    formatUptime,
    getSupervisorOverview,
    getSupervisorProcessLogs,
    isAbortError,
    listSupervisorConfigs,
    readSupervisorConfig,
    supervisorAction,
    supervisorBulkAction,
    testSupervisorDraft,
    testSupervisorInstance,
    updateSupervisorInstance,
    writeSupervisorConfig,
    type SseSubscribe,
    type SupervisorActionKind,
    type SupervisorActionResult,
    type SupervisorConfigFileSummary,
    type SupervisorInstanceOverview,
    type SupervisorLogStream,
    type SupervisorProcessInfo,
    type SupervisorSummary,
    type SupervisorTestResponse,
  } from '../lib/api';

  interface Props {
    subscribeSse: SseSubscribe;
  }

  let { subscribeSse }: Props = $props();

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';
  type ActiveTab = 'processes' | 'instances' | 'configs';
  type StateFilter = 'all' | 'running' | 'stopped' | 'failed' | 'transitional';
  type ProcessViewMode = 'grouped' | 'table';
  type PollIntervalMs = 0 | 3000 | 10000;

  interface FlatProcessRow {
    key: string;
    instance: SupervisorInstanceOverview;
    proc: SupervisorProcessInfo;
  }

  const SIGNALS = ['HUP', 'TERM', 'INT', 'USR1', 'USR2', 'KILL'] as const;

  const NEW_CONFIG_TEMPLATE = `[program:my-worker]
command=/usr/bin/python3 /srv/rustops/apps/my-worker/main.py
directory=/srv/rustops/apps/my-worker
autostart=true
autorestart=true
startsecs=3
stopwaitsecs=10
stderr_logfile=/var/log/supervisor/my-worker.err.log
stdout_logfile=/var/log/supervisor/my-worker.out.log
`;

  let activeTab = $state<ActiveTab>('processes');
  let viewState = $state<ViewState>('loading');
  let instances = $state<SupervisorInstanceOverview[]>([]);
  let summary = $state<SupervisorSummary>({
    total_instances: 0,
    online_instances: 0,
    total_processes: 0,
    running: 0,
    stopped: 0,
    failed: 0,
    transitional: 0,
    total_memory_bytes: 0,
  });
  let fetchedAt = $state<string | null>(null);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  // Filters & view controls
  let selectedInstanceId = $state<string>('all');
  let searchQuery = $state('');
  let stateFilter = $state<StateFilter>('all');
  let viewMode = $state<ProcessViewMode>('grouped');
  let pollMs = $state<PollIntervalMs>(3000);
  let refreshing = $state(false);

  // Multi-select bulk controls & busy states
  let selectedKeys = $state<Record<string, boolean>>({});
  let busyKeys = $state<Record<string, boolean>>({});
  let bulkBusy = $state(false);
  let confirmDangerKey = $state<string | null>(null);
  let diffByInstance = $state<Record<string, SupervisorActionResult>>({});

  // Instance composer modal/panel
  let showInstanceComposer = $state(false);
  let editingInstanceId = $state<string | null>(null);
  let instName = $state('');
  let instUrl = $state('http://127.0.0.1:9001/RPC2');
  let instUsername = $state('');
  let instPassword = $state('');
  let instClearPassword = $state(false);
  let instTags = $state('');
  let instEnabled = $state(true);
  let instSaving = $state(false);
  let instTesting = $state(false);
  let instTestResult = $state<SupervisorTestResponse | null>(null);
  let instanceTestById = $state<Record<string, SupervisorTestResponse>>({});

  // Process Inspector & Live Log Drawer
  let inspectedRef = $state<{ instanceId: string; fullName: string } | null>(null);
  let logStream = $state<SupervisorLogStream>('stdout');
  let logContent = $state('');
  let logOffset = $state(0);
  let logLoading = $state(false);
  let logError = $state<string | null>(null);
  let logFollow = $state(true);
  let logWrap = $state(true);
  let logSearch = $state('');
  let selectedSignal = $state<string>('HUP');
  let logCopied = $state(false);
  let logConsoleEl = $state<HTMLPreElement | null>(null);

  // Local conf.d manager state
  let configsLoading = $state(false);
  let configsLoaded = $state(false);
  let configsAvailable = $state(false);
  let configsDir = $state('/etc/supervisor/conf.d');
  let configFiles = $state<SupervisorConfigFileSummary[]>([]);
  let activeConfigName = $state<string | null>(null);
  let isNewConfig = $state(false);
  let editConfigFilename = $state('');
  let editConfigContent = $state('');
  let configReading = $state(false);
  let configSaving = $state(false);
  let configDeleting = $state(false);
  let confirmDeleteConfig = $state<string | null>(null);

  let overviewController: AbortController | null = null;
  let overviewSeq = 0;
  let logController: AbortController | null = null;
  let logSeq = 0;

  function processKey(instanceId: string, fullName: string): string {
    return `${instanceId}::${fullName}`;
  }

  function stateBucket(statename: string): StateFilter {
    const u = statename.toUpperCase();
    if (u === 'RUNNING') return 'running';
    if (u === 'STOPPED' || u === 'EXITED') return 'stopped';
    if (u === 'FATAL' || u === 'BACKOFF') return 'failed';
    if (u === 'STARTING' || u === 'STOPPING') return 'transitional';
    return 'stopped';
  }

  function stateBadgeStyle(statename: string): string {
    const b = stateBucket(statename);
    if (b === 'running') {
      return 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);';
    }
    if (b === 'failed') {
      return 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);';
    }
    if (b === 'transitional') {
      return 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);';
    }
    return 'background-color: var(--surface-elevated); border-color: var(--border); color: var(--muted);';
  }

  function stateDotColor(statename: string): string {
    const b = stateBucket(statename);
    if (b === 'running') return 'var(--ok)';
    if (b === 'failed') return 'var(--err)';
    if (b === 'transitional') return 'var(--warn)';
    return 'var(--muted)';
  }

  function matchesProcessFilters(inst: SupervisorInstanceOverview, proc: SupervisorProcessInfo): boolean {
    if (stateFilter !== 'all' && stateBucket(proc.statename) !== stateFilter) {
      return false;
    }
    const q = searchQuery.trim().toLowerCase();
    if (!q) return true;
    return (
      proc.name.toLowerCase().includes(q) ||
      proc.group.toLowerCase().includes(q) ||
      proc.full_name.toLowerCase().includes(q) ||
      proc.statename.toLowerCase().includes(q) ||
      proc.description.toLowerCase().includes(q) ||
      proc.spawnerr.toLowerCase().includes(q) ||
      String(proc.pid).includes(q) ||
      inst.name.toLowerCase().includes(q) ||
      inst.tags.toLowerCase().includes(q)
    );
  }

  let visibleInstances = $derived.by(() => {
    const enabledOnes = instances.filter((i) => i.enabled);
    if (selectedInstanceId === 'all') return enabledOnes;
    return enabledOnes.filter((i) => i.id === selectedInstanceId);
  });

  let flatFilteredRows = $derived.by(() => {
    const rows: FlatProcessRow[] = [];
    for (const inst of visibleInstances) {
      for (const proc of inst.processes) {
        if (matchesProcessFilters(inst, proc)) {
          rows.push({
            key: processKey(inst.id, proc.full_name),
            instance: inst,
            proc,
          });
        }
      }
    }
    return rows;
  });

  let selectedItems = $derived.by(() => {
    const out: Array<{ instance_id: string; target: string; key: string }> = [];
    for (const row of flatFilteredRows) {
      if (selectedKeys[row.key]) {
        out.push({
          instance_id: row.instance.id,
          target: row.proc.full_name,
          key: row.key,
        });
      }
    }
    return out;
  });

  let allVisibleSelected = $derived(
    flatFilteredRows.length > 0 && flatFilteredRows.every((r) => Boolean(selectedKeys[r.key])),
  );

  let inspectedProcess = $derived.by(() => {
    if (!inspectedRef) return null;
    const inst = instances.find((i) => i.id === inspectedRef?.instanceId);
    if (!inst) return null;
    const proc = inst.processes.find((p) => p.full_name === inspectedRef?.fullName);
    if (!proc) return null;
    return { instance: inst, proc };
  });

  let filteredLogLines = $derived.by(() => {
    if (!logContent) return [];
    const lines = logContent.split('\n');
    const q = logSearch.trim().toLowerCase();
    if (!q) return lines;
    return lines.filter((line) => line.toLowerCase().includes(q));
  });

  function groupProcesses(
    inst: SupervisorInstanceOverview,
  ): Array<{ group: string; processes: SupervisorProcessInfo[]; runningCount: number }> {
    const map = new Map<string, SupervisorProcessInfo[]>();
    for (const proc of inst.processes) {
      if (!matchesProcessFilters(inst, proc)) continue;
      const list = map.get(proc.group) ?? [];
      list.push(proc);
      map.set(proc.group, list);
    }
    return Array.from(map.entries())
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([group, procs]) => ({
        group,
        processes: procs,
        runningCount: procs.filter((p) => p.statename.toUpperCase() === 'RUNNING').length,
      }));
  }

  async function loadOverview(silent = false) {
    overviewController?.abort();
    const controller = new AbortController();
    overviewController = controller;
    const seq = ++overviewSeq;

    if (!silent) {
      if (instances.length === 0) {
        viewState = 'loading';
      }
      refreshing = true;
      errorMessage = null;
    }

    try {
      const data = await getSupervisorOverview(controller.signal);
      if (seq !== overviewSeq) return;
      instances = data.instances;
      summary = data.summary;
      fetchedAt = data.fetched_at;
      if (
        selectedInstanceId !== 'all' &&
        !data.instances.some((i) => i.id === selectedInstanceId && i.enabled)
      ) {
        selectedInstanceId = 'all';
      }
      const anyOnline = data.instances.some((i) => i.enabled && i.daemon.available);
      const anyProcs = data.summary.total_processes > 0;
      viewState = anyOnline || anyProcs || data.instances.length > 1 ? 'synced' : 'empty';
    } catch (err) {
      if (isAbortError(err) || seq !== overviewSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed loading Supervisor overview.';
      if (instances.length === 0) {
        viewState = 'error';
      }
    } finally {
      if (seq === overviewSeq) {
        refreshing = false;
      }
    }
  }

  async function runAction(
    instanceId: string,
    action: SupervisorActionKind,
    target?: string,
    signal?: string,
  ) {
    const key = `${instanceId}:${action}:${target ?? 'all'}`;
    if (busyKeys[key]) return;
    busyKeys = { ...busyKeys, [key]: true };
    confirmDangerKey = null;
    feedback = null;

    try {
      const res = await supervisorAction(instanceId, { action, target, signal });
      instances = instances.map((inst) =>
        inst.id === instanceId
          ? {
              ...inst,
              daemon: res.snapshot.daemon,
              processes: res.snapshot.processes,
            }
          : inst,
      );
      recomputeSummary();
      if (
        action === 'reread' ||
        action === 'update' ||
        res.result.added.length > 0 ||
        res.result.changed.length > 0 ||
        res.result.removed.length > 0
      ) {
        diffByInstance = { ...diffByInstance, [instanceId]: res.result };
      }
      feedback = { kind: 'ok', text: res.result.message };
      if (action === 'clear_log' && inspectedRef?.instanceId === instanceId && inspectedRef?.fullName === target) {
        logContent = '';
        logOffset = 0;
      }
      void loadOverview(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed executing ${action}.`,
      };
    } finally {
      const next = { ...busyKeys };
      delete next[key];
      busyKeys = next;
    }
  }

  function recomputeSummary() {
    const next: SupervisorSummary = {
      total_instances: 0,
      online_instances: 0,
      total_processes: 0,
      running: 0,
      stopped: 0,
      failed: 0,
      transitional: 0,
      total_memory_bytes: 0,
    };
    for (const inst of instances) {
      if (inst.enabled) {
        next.total_instances += 1;
        if (inst.daemon.available) next.online_instances += 1;
      }
      for (const p of inst.processes) {
        next.total_processes += 1;
        const b = stateBucket(p.statename);
        if (b === 'running') next.running += 1;
        else if (b === 'failed') next.failed += 1;
        else if (b === 'transitional') next.transitional += 1;
        else next.stopped += 1;
        if (p.memory_bytes) next.total_memory_bytes += p.memory_bytes;
      }
    }
    summary = next;
  }

  async function runBulk(action: 'start' | 'stop' | 'restart' | 'clear_log') {
    if (bulkBusy || selectedItems.length === 0) return;
    bulkBusy = true;
    feedback = null;
    try {
      const res = await supervisorBulkAction({
        action,
        items: selectedItems.map((i) => ({ instance_id: i.instance_id, target: i.target })),
      });
      if (res.failed === 0) {
        feedback = {
          kind: 'ok',
          text: `Bulk ${action}: ${res.succeeded} succeeded.`,
        };
      } else {
        const firstErr = res.results.find((r) => !r.ok)?.message ?? 'some operations failed';
        feedback = {
          kind: 'err',
          text: `Bulk ${action}: ${res.succeeded} succeeded, ${res.failed} failed (${firstErr}).`,
        };
      }
      selectedKeys = {};
      await loadOverview(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Bulk ${action} failed.`,
      };
    } finally {
      bulkBusy = false;
    }
  }

  function toggleRowSelection(key: string) {
    if (selectedKeys[key]) {
      const next = { ...selectedKeys };
      delete next[key];
      selectedKeys = next;
    } else {
      selectedKeys = { ...selectedKeys, [key]: true };
    }
  }

  function toggleSelectAllVisible() {
    if (allVisibleSelected) {
      const next = { ...selectedKeys };
      for (const row of flatFilteredRows) {
        delete next[row.key];
      }
      selectedKeys = next;
    } else {
      const next = { ...selectedKeys };
      for (const row of flatFilteredRows) {
        next[row.key] = true;
      }
      selectedKeys = next;
    }
  }

  // ============================================================================
  // Process Inspector & Live Tail Log Drawer
  // ============================================================================

  function openInspector(instanceId: string, fullName: string) {
    inspectedRef = { instanceId, fullName };
    logStream = 'stdout';
    logContent = '';
    logOffset = 0;
    logError = null;
    logSearch = '';
    logFollow = true;
    void fetchLogs(true);
  }

  function closeInspector() {
    logController?.abort();
    inspectedRef = null;
    logContent = '';
    logOffset = 0;
    logError = null;
  }

  function switchLogStream(next: SupervisorLogStream) {
    if (logStream === next) return;
    logStream = next;
    logContent = '';
    logOffset = 0;
    logError = null;
    void fetchLogs(true);
  }

  async function fetchLogs(reset = false) {
    if (!inspectedRef) return;
    const { instanceId, fullName } = inspectedRef;
    logController?.abort();
    const controller = new AbortController();
    logController = controller;
    const seq = ++logSeq;

    if (reset) {
      logLoading = true;
      logOffset = 0;
      logContent = '';
      logError = null;
    }

    const reqOffset = reset ? 0 : logOffset;
    try {
      const chunk = await getSupervisorProcessLogs(
        instanceId,
        fullName,
        logStream,
        reqOffset,
        32768,
        controller.signal,
      );
      if (seq !== logSeq) return;

      // If log rotated or was cleared, reset offset to 0 and fetch latest tail cleanly.
      if (!reset && (chunk.overflow || chunk.offset < reqOffset)) {
        const fresh = await getSupervisorProcessLogs(
          instanceId,
          fullName,
          logStream,
          0,
          32768,
          controller.signal,
        );
        if (seq !== logSeq) return;
        logContent = fresh.data;
        logOffset = fresh.offset;
      } else if (reset) {
        logContent = chunk.data;
        logOffset = chunk.offset;
      } else {
        if (chunk.data) {
          const combined = logContent + chunk.data;
          // Keep in-memory buffer bounded (~256 KiB) for long live sessions.
          logContent = combined.length > 262_144 ? combined.slice(-262_144) : combined;
        }
        logOffset = chunk.offset;
      }
      logError = null;

      if (logFollow && logConsoleEl) {
        await tick();
        logConsoleEl.scrollTop = logConsoleEl.scrollHeight;
      }
    } catch (err) {
      if (isAbortError(err) || seq !== logSeq) return;
      logError = err instanceof Error ? err.message : 'Failed loading process logs.';
    } finally {
      if (seq === logSeq) {
        logLoading = false;
      }
    }
  }

  async function copyLogs() {
    if (!logContent || typeof navigator === 'undefined' || !navigator.clipboard) return;
    try {
      await navigator.clipboard.writeText(logContent);
      logCopied = true;
      setTimeout(() => {
        logCopied = false;
      }, 1500);
    } catch {
      // Ignore clipboard denials.
    }
  }

  // ============================================================================
  // Instance Composer (Add / Edit / Test / Delete)
  // ============================================================================

  function openAddInstance() {
    editingInstanceId = null;
    instName = '';
    instUrl = 'http://127.0.0.1:9001/RPC2';
    instUsername = '';
    instPassword = '';
    instClearPassword = false;
    instTags = '';
    instEnabled = true;
    instTestResult = null;
    showInstanceComposer = true;
    activeTab = 'instances';
  }

  function openEditInstance(inst: SupervisorInstanceOverview) {
    editingInstanceId = inst.id;
    instName = inst.name;
    instUrl = inst.url;
    instUsername = inst.username ?? '';
    instPassword = '';
    instClearPassword = false;
    instTags = inst.tags;
    instEnabled = inst.enabled;
    instTestResult = null;
    showInstanceComposer = true;
    activeTab = 'instances';
  }

  async function handleTestDraft() {
    if (instTesting) return;
    instTesting = true;
    instTestResult = null;
    try {
      instTestResult = await testSupervisorDraft({
        url: instUrl.trim(),
        username: instUsername.trim() || undefined,
        password: instPassword || undefined,
      });
    } catch (err) {
      instTestResult = {
        ok: false,
        process_count: 0,
        daemon: {
          available: false,
          endpoint: instUrl.trim(),
          supervisor_version: null,
          api_version: null,
          identification: null,
          state_code: null,
          state_name: null,
          pid: null,
          error: err instanceof Error ? err.message : 'Connection test failed.',
        },
      };
    } finally {
      instTesting = false;
    }
  }

  async function handleSaveInstance(event: SubmitEvent) {
    event.preventDefault();
    if (instSaving) return;
    instSaving = true;
    feedback = null;
    try {
      if (editingInstanceId) {
        await updateSupervisorInstance(editingInstanceId, {
          name: instName.trim(),
          url: instUrl.trim(),
          username: instUsername.trim(),
          clear_username: instUsername.trim() === '',
          password: instPassword || undefined,
          clear_password: instClearPassword,
          tags: instTags.trim(),
          enabled: instEnabled,
        });
        feedback = { kind: 'ok', text: `Updated instance ${instName.trim()}.` };
      } else {
        await createSupervisorInstance({
          name: instName.trim(),
          url: instUrl.trim(),
          username: instUsername.trim() || undefined,
          password: instPassword || undefined,
          tags: instTags.trim(),
          enabled: instEnabled,
        });
        feedback = { kind: 'ok', text: `Added Supervisor instance ${instName.trim()}.` };
      }
      showInstanceComposer = false;
      editingInstanceId = null;
      await loadOverview();
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed saving Supervisor instance.',
      };
    } finally {
      instSaving = false;
    }
  }

  async function handleTestSavedInstance(id: string) {
    const key = `test:${id}`;
    if (busyKeys[key]) return;
    busyKeys = { ...busyKeys, [key]: true };
    try {
      const res = await testSupervisorInstance(id);
      instanceTestById = { ...instanceTestById, [id]: res };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed testing instance.',
      };
    } finally {
      const next = { ...busyKeys };
      delete next[key];
      busyKeys = next;
    }
  }

  async function handleToggleInstanceEnabled(inst: SupervisorInstanceOverview) {
    const key = `toggle:${inst.id}`;
    if (busyKeys[key]) return;
    busyKeys = { ...busyKeys, [key]: true };
    try {
      await updateSupervisorInstance(inst.id, { enabled: !inst.enabled });
      await loadOverview(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed updating instance.',
      };
    } finally {
      const next = { ...busyKeys };
      delete next[key];
      busyKeys = next;
    }
  }

  async function handleDeleteInstance(inst: SupervisorInstanceOverview) {
    const key = `del-inst:${inst.id}`;
    if (busyKeys[key]) return;
    busyKeys = { ...busyKeys, [key]: true };
    confirmDangerKey = null;
    try {
      await deleteSupervisorInstance(inst.id);
      feedback = { kind: 'ok', text: `Removed instance ${inst.name}.` };
      await loadOverview();
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed deleting ${inst.name}.`,
      };
    } finally {
      const next = { ...busyKeys };
      delete next[key];
      busyKeys = next;
    }
  }

  // ============================================================================
  // Local Configs (conf.d) Manager
  // ============================================================================

  async function loadConfigs() {
    configsLoading = true;
    try {
      const res = await listSupervisorConfigs();
      configsDir = res.conf_dir;
      configsAvailable = res.available;
      configFiles = res.files;
      configsLoaded = true;
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed listing local Supervisor configs.',
      };
    } finally {
      configsLoading = false;
    }
  }

  async function openConfigFile(filename: string) {
    configReading = true;
    isNewConfig = false;
    activeConfigName = filename;
    confirmDeleteConfig = null;
    try {
      const res = await readSupervisorConfig(filename);
      editConfigFilename = res.config.filename;
      editConfigContent = res.config.content;
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed reading ${filename}.`,
      };
    } finally {
      configReading = false;
    }
  }

  function startNewConfig() {
    isNewConfig = true;
    activeConfigName = null;
    editConfigFilename = 'my-worker.conf';
    editConfigContent = NEW_CONFIG_TEMPLATE;
    confirmDeleteConfig = null;
  }

  async function handleSaveConfig(applyUpdate: boolean) {
    const fname = editConfigFilename.trim();
    if (!fname || configSaving) return;
    configSaving = true;
    feedback = null;
    try {
      const res = await writeSupervisorConfig(fname, editConfigContent, applyUpdate);
      isNewConfig = false;
      activeConfigName = res.filename;
      editConfigFilename = res.filename;
      if (applyUpdate && res.update_error) {
        feedback = {
          kind: 'err',
          text: `Saved ${res.filename}, but Supervisor Update failed: ${res.update_error}`,
        };
      } else if (applyUpdate && res.update_result) {
        diffByInstance = { ...diffByInstance, local: res.update_result };
        feedback = {
          kind: 'ok',
          text: `Saved ${res.filename} and applied update (${res.update_result.message}).`,
        };
      } else {
        feedback = {
          kind: 'ok',
          text: `Saved ${res.filename}. Run Reread / Update on Local Host to apply changes.`,
        };
      }
      await loadConfigs();
      if (applyUpdate) {
        await loadOverview(true);
      }
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed saving ${fname}.`,
      };
    } finally {
      configSaving = false;
    }
  }

  async function handleDeleteConfig(filename: string) {
    if (configDeleting) return;
    configDeleting = true;
    confirmDeleteConfig = null;
    feedback = null;
    try {
      await deleteSupervisorConfig(filename);
      feedback = {
        kind: 'ok',
        text: `Deleted ${filename} (backup saved in .rustops-backups). Run Update to remove stopped groups.`,
      };
      if (activeConfigName === filename) {
        activeConfigName = null;
        editConfigFilename = '';
        editConfigContent = '';
      }
      await loadConfigs();
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed deleting ${filename}.`,
      };
    } finally {
      configDeleting = false;
    }
  }

  // Reactive live polling for overview
  $effect(() => {
    if (pollMs === 0) return;
    const ms = pollMs;
    const id = setInterval(() => {
      if (typeof document === 'undefined' || document.visibilityState === 'visible') {
        void loadOverview(true);
      }
    }, ms);
    return () => clearInterval(id);
  });

  // Reactive live tail polling while inspector drawer is open & following
  $effect(() => {
    if (!inspectedRef || !logFollow) return;
    const id = setInterval(() => {
      void fetchLogs(false);
    }, 2000);
    return () => clearInterval(id);
  });

  // Load configs lazily when switching to Configs tab
  $effect(() => {
    if (activeTab === 'configs' && !configsLoaded && !configsLoading) {
      void loadConfigs();
    }
  });

  // Lock body scroll & Escape handler while inspector drawer is open
  $effect(() => {
    if (typeof document === 'undefined') return;
    if (!inspectedRef) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') closeInspector();
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('keydown', onKey);
    };
  });

  onMount(() => {
    void loadOverview();
    const unsub = subscribeSse('supervisor.updated', () => {
      void loadOverview(true);
    });
    return () => {
      overviewController?.abort();
      logController?.abort();
      unsub();
    };
  });
</script>

<section class="space-y-6" aria-labelledby="supervisor-heading">
  <!-- Header -->
  <header class="flex flex-wrap items-start justify-between gap-4">
    <div class="min-w-0">
      <h1 id="supervisor-heading" class="text-xl font-semibold tracking-tight">Supervisor</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Multivisor-style process monitor, live log tail, group &amp; fleet controls, and local
        <span class="mono-tabular">conf.d</span> manager.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <div
        class="inline-flex items-center rounded-lg border p-0.5 text-xs"
        style="background-color: var(--surface);"
        role="group"
        aria-label="Auto-refresh interval"
      >
        <button
          type="button"
          class="rounded-md px-2.5 py-1 font-medium inline-flex items-center gap-1.5"
          style={pollMs === 3000
            ? 'background-color: var(--accent-soft); color: var(--text);'
            : 'color: var(--muted);'}
          onclick={() => (pollMs = 3000)}
        >
          {#if pollMs === 3000}
            <span class="h-1.5 w-1.5 rounded-full animate-pulse" style="background-color: var(--ok);"></span>
          {/if}
          Live 3s
        </button>
        <button
          type="button"
          class="rounded-md px-2.5 py-1 font-medium"
          style={pollMs === 10000
            ? 'background-color: var(--accent-soft); color: var(--text);'
            : 'color: var(--muted);'}
          onclick={() => (pollMs = 10000)}
        >
          10s
        </button>
        <button
          type="button"
          class="rounded-md px-2.5 py-1 font-medium"
          style={pollMs === 0
            ? 'background-color: var(--surface-elevated); color: var(--text);'
            : 'color: var(--muted);'}
          onclick={() => (pollMs = 0)}
        >
          Paused
        </button>
      </div>

      <button
        type="button"
        class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium disabled:opacity-60"
        onclick={() => loadOverview(false)}
        disabled={refreshing}
      >
        {refreshing ? 'Refreshing…' : 'Refresh'}
      </button>

      <button
        type="button"
        class="btn-primary rounded-lg px-3 py-1.5 text-xs font-medium"
        onclick={openAddInstance}
      >
        + Add Instance
      </button>
    </div>
  </header>

  <!-- KPI Summary Strip -->
  <div class="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-5 gap-3">
    <div class="panel-card p-3.5">
      <div class="text-[11px] font-medium uppercase tracking-wider" style="color: var(--muted);">
        Instances
      </div>
      <div class="mt-1 text-lg font-semibold mono-tabular">
        {summary.online_instances}
        <span class="text-xs font-normal" style="color: var(--muted);">/ {summary.total_instances} online</span>
      </div>
    </div>

    <div class="panel-card p-3.5">
      <div class="text-[11px] font-medium uppercase tracking-wider" style="color: var(--muted);">
        Running
      </div>
      <div class="mt-1 text-lg font-semibold mono-tabular" style="color: var(--ok);">
        {summary.running}
      </div>
    </div>

    <div class="panel-card p-3.5">
      <div class="text-[11px] font-medium uppercase tracking-wider" style="color: var(--muted);">
        Stopped / Exited
      </div>
      <div class="mt-1 text-lg font-semibold mono-tabular">
        {summary.stopped}
      </div>
    </div>

    <div
      class="panel-card p-3.5"
      style={summary.failed > 0
        ? 'border-color: var(--err-border); background-color: var(--err-bg);'
        : ''}
    >
      <div class="text-[11px] font-medium uppercase tracking-wider" style="color: var(--muted);">
        Fatal / Backoff
      </div>
      <div
        class="mt-1 text-lg font-semibold mono-tabular"
        style={summary.failed > 0 ? 'color: var(--err);' : ''}
      >
        {summary.failed}
      </div>
    </div>

    <div class="panel-card p-3.5 col-span-2 sm:col-span-1">
      <div class="text-[11px] font-medium uppercase tracking-wider" style="color: var(--muted);">
        Local RSS RAM
      </div>
      <div class="mt-1 text-lg font-semibold mono-tabular">
        {summary.total_memory_bytes > 0 ? formatBytes(summary.total_memory_bytes) : '—'}
      </div>
    </div>
  </div>

  <!-- Feedback Alert -->
  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-lg border px-4 py-3 text-sm flex items-center justify-between gap-3"
      style={feedback.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
        : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
    >
      <span class="wrap-anywhere">{feedback.text}</span>
      <button
        type="button"
        class="text-xs underline shrink-0 opacity-80"
        onclick={() => (feedback = null)}
      >
        Dismiss
      </button>
    </div>
  {/if}

  <!-- Navigation Tabs -->
  <div
    role="tablist"
    aria-label="Supervisor sections"
    class="flex flex-wrap items-center gap-1.5 border-b pb-2.5"
  >
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'processes'}
      class="rounded-lg px-3 py-1.5 text-xs font-medium border"
      style={activeTab === 'processes'
        ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'
        : 'border-color: transparent; color: var(--muted);'}
      onclick={() => (activeTab = 'processes')}
    >
      Processes
      <span class="ml-1.5 mono-tabular opacity-80">({summary.total_processes})</span>
    </button>

    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'instances'}
      class="rounded-lg px-3 py-1.5 text-xs font-medium border"
      style={activeTab === 'instances'
        ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'
        : 'border-color: transparent; color: var(--muted);'}
      onclick={() => (activeTab = 'instances')}
    >
      Instances
      <span class="ml-1.5 mono-tabular opacity-80">({instances.length})</span>
    </button>

    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'configs'}
      class="rounded-lg px-3 py-1.5 text-xs font-medium border"
      style={activeTab === 'configs'
        ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'
        : 'border-color: transparent; color: var(--muted);'}
      onclick={() => (activeTab = 'configs')}
    >
      Local Configs (conf.d)
      {#if configsLoaded}
        <span class="ml-1.5 mono-tabular opacity-80">({configFiles.length})</span>
      {/if}
    </button>

    {#if fetchedAt}
      <span class="ml-auto text-[11px] mono-tabular hidden sm:inline" style="color: var(--muted);">
        Synced {formatTimestamp(fetchedAt)}
      </span>
    {/if}
  </div>

  <!-- ====================================================================== -->
  <!-- TAB 1: PROCESSES (Multivisor Dashboard)                                -->
  <!-- ====================================================================== -->
  {#if activeTab === 'processes'}
    {#if viewState === 'loading'}
      <div class="panel-card p-6 space-y-3">
        <div class="h-4 w-48 rounded animate-pulse" style="background-color: var(--surface-elevated);"></div>
        <div class="h-10 w-full rounded animate-pulse" style="background-color: var(--surface-elevated);"></div>
        <div class="h-10 w-full rounded animate-pulse" style="background-color: var(--surface-elevated);"></div>
      </div>
    {:else if viewState === 'error'}
      <div
        role="alert"
        class="panel-card p-6 space-y-3"
        style="border-color: var(--err-border); background-color: var(--err-bg);"
      >
        <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to query Supervisor</h2>
        <p class="text-sm">{errorMessage}</p>
        <button
          type="button"
          class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
          onclick={() => loadOverview(false)}
        >
          Retry
        </button>
      </div>
    {:else}
      <!-- Instance Filter Pills -->
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="rounded-full border px-3 py-1 text-xs font-medium"
          style={selectedInstanceId === 'all'
            ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'
            : 'background-color: var(--surface); color: var(--muted);'}
          onclick={() => (selectedInstanceId = 'all')}
        >
          All Instances ({summary.total_processes})
        </button>

        {#each instances.filter((i) => i.enabled) as inst (inst.id)}
          <button
            type="button"
            class="rounded-full border px-3 py-1 text-xs font-medium inline-flex items-center gap-1.5"
            style={selectedInstanceId === inst.id
              ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'
              : 'background-color: var(--surface); color: var(--muted);'}
            onclick={() => (selectedInstanceId = inst.id)}
          >
            <span
              class="h-2 w-2 rounded-full shrink-0"
              style={`background-color: ${inst.daemon.available ? 'var(--ok)' : 'var(--err)'};`}
            ></span>
            <span>{inst.name}</span>
            <span class="mono-tabular opacity-75">({inst.processes.length})</span>
          </button>
        {/each}
      </div>

      <!-- Search + State Filter + View Toggle Toolbar -->
      <div class="flex flex-wrap items-center gap-2.5">
        <div class="flex-1 min-w-[210px]">
          <input
            type="search"
            class="field-input"
            placeholder="Filter by process, group, host, PID, or error…"
            aria-label="Filter Supervisor processes"
            bind:value={searchQuery}
          />
        </div>

        <div class="flex flex-wrap items-center gap-1">
          {#each [
            { id: 'all', label: 'All' },
            { id: 'running', label: `Running (${summary.running})` },
            { id: 'stopped', label: `Stopped (${summary.stopped})` },
            { id: 'failed', label: `Failed (${summary.failed})` },
            { id: 'transitional', label: `Starting/Stopping (${summary.transitional})` },
          ] as chip (chip.id)}
            <button
              type="button"
              class="rounded-md border px-2.5 py-1.5 text-xs font-medium whitespace-nowrap"
              style={stateFilter === chip.id
                ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'
                : 'background-color: var(--surface); color: var(--muted);'}
              onclick={() => (stateFilter = chip.id as StateFilter)}
            >
              {chip.label}
            </button>
          {/each}
        </div>

        <div
          class="inline-flex items-center rounded-lg border p-0.5 text-xs shrink-0"
          style="background-color: var(--surface);"
        >
          <button
            type="button"
            class="rounded-md px-2.5 py-1 font-medium"
            style={viewMode === 'grouped'
              ? 'background-color: var(--surface-elevated); color: var(--text);'
              : 'color: var(--muted);'}
            onclick={() => (viewMode = 'grouped')}
          >
            Grouped
          </button>
          <button
            type="button"
            class="rounded-md px-2.5 py-1 font-medium"
            style={viewMode === 'table'
              ? 'background-color: var(--surface-elevated); color: var(--text);'
              : 'color: var(--muted);'}
            onclick={() => (viewMode = 'table')}
          >
            Table
          </button>
        </div>
      </div>

      <!-- Bulk Action Bar -->
      {#if selectedItems.length > 0}
        <div
          class="panel-card px-4 py-2.5 flex flex-wrap items-center justify-between gap-3"
          style="border-color: var(--accent-border); background-color: var(--accent-soft);"
        >
          <span class="text-xs font-semibold mono-tabular">
            {selectedItems.length} process{selectedItems.length === 1 ? '' : 'es'} selected
          </span>
          <div class="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium disabled:opacity-60"
              disabled={bulkBusy}
              onclick={() => runBulk('start')}
            >
              Start Selected
            </button>
            <button
              type="button"
              class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium disabled:opacity-60"
              disabled={bulkBusy}
              onclick={() => runBulk('restart')}
            >
              Restart Selected
            </button>
            <button
              type="button"
              class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium disabled:opacity-60"
              disabled={bulkBusy}
              onclick={() => runBulk('stop')}
            >
              Stop Selected
            </button>
            <button
              type="button"
              class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium disabled:opacity-60"
              disabled={bulkBusy}
              onclick={() => runBulk('clear_log')}
            >
              Clear Logs
            </button>
            <button
              type="button"
              class="text-xs px-2 py-1 underline"
              style="color: var(--muted);"
              onclick={() => (selectedKeys = {})}
            >
              Clear
            </button>
          </div>
        </div>
      {/if}

      <!-- Empty Onboarding State (no local supervisord & no remote instances online) -->
      {#if viewState === 'empty'}
        <div class="panel-card p-6 space-y-4">
          <div class="space-y-1">
            <h2 class="text-sm font-semibold">No active Supervisor daemon detected</h2>
            <p class="text-sm" style="color: var(--muted);">
              {instances[0]?.daemon.error ??
                'No local supervisord socket found on /run/supervisor.sock or /var/run/supervisor.sock.'}
            </p>
          </div>
          <div
            class="rounded-lg border p-3.5 text-xs space-y-1.5"
            style="background-color: var(--surface-elevated); color: var(--muted);"
          >
            <p class="font-medium" style="color: var(--text);">How to connect Supervisor:</p>
            <p>
              • <strong>Local VPS:</strong> Ensure <code>supervisord</code> exposes
              <code>/run/supervisor.sock</code> or <code>/var/run/supervisor.sock</code> (note:
              sockets under <code>/tmp</code> are isolated by systemd <code>PrivateTmp=yes</code>).
            </p>
            <p>
              • <strong>Remote Servers (Multivisor):</strong> Enable <code>[inet_http_server]</code>
              in <code>supervisord.conf</code> and click <strong>+ Add Instance</strong> with
              <code>http://host:9001/RPC2</code>.
            </p>
          </div>
          <div class="flex flex-wrap gap-2">
            <button
              type="button"
              class="btn-primary rounded-lg px-3.5 py-1.5 text-xs font-medium"
              onclick={openAddInstance}
            >
              + Add Remote Instance
            </button>
            <button
              type="button"
              class="btn-secondary rounded-lg px-3.5 py-1.5 text-xs font-medium"
              onclick={() => (activeTab = 'configs')}
            >
              Manage Local conf.d
            </button>
          </div>
        </div>
      {:else if viewMode === 'grouped'}
        <!-- GROUPED MULTIVISOR VIEW -->
        <div class="space-y-5">
          {#each visibleInstances as inst (inst.id)}
            {@const groups = groupProcesses(inst)}
            <div class="panel-card overflow-hidden">
              <!-- Instance Header Bar -->
              <div
                class="px-4 py-3 border-b flex flex-wrap items-center justify-between gap-3"
                style="background-color: var(--surface-elevated);"
              >
                <div class="flex flex-wrap items-center gap-2.5 min-w-0">
                  <span
                    class="h-2.5 w-2.5 rounded-full shrink-0"
                    style={`background-color: ${inst.daemon.available ? 'var(--ok)' : 'var(--err)'};`}
                  ></span>
                  <h2 class="text-sm font-semibold truncate">{inst.name}</h2>
                  <span class="text-[11px] mono-tabular truncate max-w-[260px]" style="color: var(--muted);">
                    {inst.daemon.endpoint || inst.url}
                  </span>
                  {#if inst.daemon.available}
                    {#if inst.daemon.supervisor_version}
                      <span
                        class="rounded px-1.5 py-0.5 text-[10px] border mono-tabular"
                        style="background-color: var(--surface); color: var(--muted);"
                      >
                        v{inst.daemon.supervisor_version}
                      </span>
                    {/if}
                    {#if inst.daemon.pid}
                      <span class="text-[11px] mono-tabular" style="color: var(--muted);">
                        PID {inst.daemon.pid}
                      </span>
                    {/if}
                  {:else}
                    <span
                      class="rounded-full border px-2 py-0.5 text-[10px] font-medium"
                      style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                    >
                      Offline
                    </span>
                  {/if}
                </div>

                {#if inst.daemon.available}
                  <div class="flex flex-wrap items-center gap-1.5 max-w-full min-w-0">
                    <button
                      type="button"
                      class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
                      disabled={busyKeys[`${inst.id}:update:all`]}
                      onclick={() => runAction(inst.id, 'update')}
                      title="Apply config changes (stop/remove old, add/start new)"
                    >
                      Update
                    </button>
                    <button
                      type="button"
                      class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
                      disabled={busyKeys[`${inst.id}:restart_all:all`]}
                      onclick={() => runAction(inst.id, 'restart_all')}
                    >
                      Restart All
                    </button>

                    {#if confirmDangerKey === `stop_all:${inst.id}`}
                      <button
                        type="button"
                        class="h-7 rounded-md border px-2.5 text-xs font-semibold"
                        style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                        onclick={() => runAction(inst.id, 'stop_all')}
                      >
                        Confirm Stop All
                      </button>
                      <button
                        type="button"
                        class="h-7 text-xs px-2"
                        style="color: var(--muted);"
                        onclick={() => (confirmDangerKey = null)}
                      >
                        Cancel
                      </button>
                    {:else if confirmDangerKey === `restart_daemon:${inst.id}`}
                      <button
                        type="button"
                        class="h-7 rounded-md border px-2.5 text-xs font-semibold"
                        style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                        onclick={() => runAction(inst.id, 'restart_daemon')}
                      >
                        Confirm Restart Daemon
                      </button>
                      <button
                        type="button"
                        class="h-7 text-xs px-2"
                        style="color: var(--muted);"
                        onclick={() => (confirmDangerKey = null)}
                      >
                        Cancel
                      </button>
                    {:else}
                      <ActionMenu
                        label={`More daemon actions for ${inst.name}`}
                        compact
                        items={[
                          {
                            id: 'reread',
                            label: 'Reread Configs',
                            disabled: Boolean(busyKeys[`${inst.id}:reread:all`]),
                            onSelect: () => runAction(inst.id, 'reread'),
                          },
                          {
                            id: 'start_all',
                            label: 'Start All',
                            disabled: Boolean(busyKeys[`${inst.id}:start_all:all`]),
                            onSelect: () => runAction(inst.id, 'start_all'),
                          },
                          {
                            id: 'clear_all_logs',
                            label: 'Clear All Logs',
                            disabled: Boolean(busyKeys[`${inst.id}:clear_all_logs:all`]),
                            onSelect: () => runAction(inst.id, 'clear_all_logs'),
                          },
                          {
                            id: 'stop_all',
                            label: 'Stop All…',
                            tone: 'warn',
                            dividerBefore: true,
                            onSelect: () => (confirmDangerKey = `stop_all:${inst.id}`),
                          },
                          {
                            id: 'restart_daemon',
                            label: 'Restart Daemon…',
                            tone: 'danger',
                            onSelect: () => (confirmDangerKey = `restart_daemon:${inst.id}`),
                          },
                        ]}
                      />
                    {/if}
                  </div>
                {/if}
              </div>

              <!-- Reread / Update Diff Banner -->
              {#if diffByInstance[inst.id]}
                {@const diff = diffByInstance[inst.id]}
                <div
                  class="px-4 py-2 border-b text-xs flex flex-wrap items-center justify-between gap-2"
                  style="background-color: var(--accent-soft);"
                >
                  <div class="flex flex-wrap items-center gap-2">
                    <span class="font-medium">{diff.message}</span>
                    {#if diff.added.length > 0}
                      <span
                        class="rounded px-1.5 py-0.5 text-[11px] mono-tabular border"
                        style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
                      >
                        + {diff.added.join(', ')}
                      </span>
                    {/if}
                    {#if diff.changed.length > 0}
                      <span
                        class="rounded px-1.5 py-0.5 text-[11px] mono-tabular border"
                        style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
                      >
                        ~ {diff.changed.join(', ')}
                      </span>
                    {/if}
                    {#if diff.removed.length > 0}
                      <span
                        class="rounded px-1.5 py-0.5 text-[11px] mono-tabular border"
                        style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                      >
                        - {diff.removed.join(', ')}
                      </span>
                    {/if}
                  </div>
                  <button
                    type="button"
                    class="text-[11px] underline opacity-80"
                    onclick={() => {
                      const next = { ...diffByInstance };
                      delete next[inst.id];
                      diffByInstance = next;
                    }}
                  >
                    Hide
                  </button>
                </div>
              {/if}

              {#if !inst.daemon.available}
                <div class="p-4 text-xs" style="color: var(--err);">
                  {inst.daemon.error ?? 'Instance unreachable.'}
                </div>
              {:else if groups.length === 0}
                <div class="p-5 text-xs text-center" style="color: var(--muted);">
                  {inst.processes.length === 0
                    ? 'No processes configured on this supervisord instance.'
                    : 'No processes match the current search or state filter.'}
                </div>
              {:else}
                <div class="divide-y">
                  {#each groups as grp (grp.group)}
                    <div class="p-3.5 space-y-2.5">
                      <!-- Group Header -->
                      <div class="flex flex-wrap items-center justify-between gap-2">
                        <div class="flex items-center gap-2 min-w-0">
                          <span class="text-xs font-semibold uppercase tracking-wider truncate">
                            {grp.group}
                          </span>
                          <span
                            class="rounded-full border px-2 py-0.5 text-[10px] mono-tabular font-medium"
                            style={grp.runningCount === grp.processes.length
                              ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                              : 'background-color: var(--surface-elevated); color: var(--muted);'}
                          >
                            {grp.runningCount}/{grp.processes.length} running
                          </span>
                        </div>

                        <div class="flex items-center gap-1.5">
                          <button
                            type="button"
                            class="btn-secondary rounded px-2 py-0.5 text-[11px] font-medium disabled:opacity-60"
                            disabled={busyKeys[`${inst.id}:start_group:${grp.group}`]}
                            onclick={() => runAction(inst.id, 'start_group', grp.group)}
                          >
                            Start Group
                          </button>
                          <button
                            type="button"
                            class="btn-secondary rounded px-2 py-0.5 text-[11px] font-medium disabled:opacity-60"
                            disabled={busyKeys[`${inst.id}:restart_group:${grp.group}`]}
                            onclick={() => runAction(inst.id, 'restart_group', grp.group)}
                          >
                            Restart Group
                          </button>
                          <button
                            type="button"
                            class="btn-secondary rounded px-2 py-0.5 text-[11px] font-medium disabled:opacity-60"
                            disabled={busyKeys[`${inst.id}:stop_group:${grp.group}`]}
                            onclick={() => runAction(inst.id, 'stop_group', grp.group)}
                          >
                            Stop Group
                          </button>
                        </div>
                      </div>

                      <!-- Process Rows inside Group -->
                      <div class="rounded-lg border divide-y overflow-hidden">
                        {#each grp.processes as proc (proc.full_name)}
                          {@const key = processKey(inst.id, proc.full_name)}
                          {@const isRunning = proc.statename.toUpperCase() === 'RUNNING'}
                          <div class="list-row px-4 py-3.5 flex flex-col sm:flex-row sm:items-center sm:justify-between gap-3">
                            <div class="flex items-start gap-2.5 min-w-0 flex-1">
                              <input
                                type="checkbox"
                                class="mt-1 rounded"
                                aria-label={`Select ${proc.full_name}`}
                                checked={Boolean(selectedKeys[key])}
                                onchange={() => toggleRowSelection(key)}
                              />

                              <div class="min-w-0 flex-1 space-y-1">
                                <div class="flex flex-wrap items-center gap-2">
                                  <button
                                    type="button"
                                    class="text-sm font-medium hover:underline text-left truncate"
                                    onclick={() => openInspector(inst.id, proc.full_name)}
                                  >
                                    {proc.name}
                                  </button>

                                  <span
                                    class="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[10px] font-semibold tracking-wide"
                                    style={stateBadgeStyle(proc.statename)}
                                  >
                                    <span
                                      class="h-1.5 w-1.5 rounded-full"
                                      style={`background-color: ${stateDotColor(proc.statename)};`}
                                    ></span>
                                    {proc.statename}
                                  </span>

                                  {#if proc.pid > 0}
                                    <span class="text-[11px] mono-tabular" style="color: var(--muted);">
                                      PID {proc.pid}
                                    </span>
                                  {/if}

                                  {#if proc.uptime_secs !== null}
                                    <span class="text-[11px] mono-tabular" style="color: var(--muted);">
                                      up {formatUptime(proc.uptime_secs)}
                                    </span>
                                  {/if}

                                  {#if proc.memory_bytes !== null}
                                    <span class="text-[11px] mono-tabular" style="color: var(--muted);">
                                      {formatBytes(proc.memory_bytes)}
                                    </span>
                                  {/if}
                                </div>

                                {#if proc.spawnerr}
                                  <div class="text-xs wrap-anywhere" style="color: var(--err);">
                                    Spawn error: {proc.spawnerr}
                                  </div>
                                {:else if proc.description}
                                  <div class="text-xs truncate" style="color: var(--muted);">
                                    {proc.description}
                                  </div>
                                {/if}
                              </div>
                            </div>

                            <div class="flex items-center gap-1.5 shrink-0">
                              <button
                                type="button"
                                class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium"
                                onclick={() => openInspector(inst.id, proc.full_name)}
                              >
                                Logs
                              </button>
                              <ActionMenu
                                label={`Actions for ${proc.full_name}`}
                                compact
                                items={[
                                  {
                                    id: 'restart',
                                    label: 'Restart',
                                    disabled: Boolean(busyKeys[`${inst.id}:restart:${proc.full_name}`]),
                                    onSelect: () => runAction(inst.id, 'restart', proc.full_name),
                                  },
                                  {
                                    id: isRunning ? 'stop' : 'start',
                                    label: isRunning ? 'Stop process' : 'Start process',
                                    tone: isRunning ? 'danger' : 'default',
                                    dividerBefore: true,
                                    disabled: Boolean(
                                      busyKeys[`${inst.id}:${isRunning ? 'stop' : 'start'}:${proc.full_name}`],
                                    ),
                                    onSelect: () =>
                                      runAction(inst.id, isRunning ? 'stop' : 'start', proc.full_name),
                                  },
                                ]}
                              />
                            </div>
                          </div>
                        {/each}
                      </div>
                    </div>
                  {/each}
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {:else}
        <!-- FLAT TABLE VIEW -->
        <div class="panel-card overflow-hidden">
          <div class="table-scroll-region">
            <table class="w-full text-left text-xs border-collapse">
              <thead>
                <tr class="border-b" style="background-color: var(--surface-elevated); color: var(--muted);">
                  <th class="py-2.5 px-3 w-8">
                    <input
                      type="checkbox"
                      aria-label="Select all visible processes"
                      checked={allVisibleSelected}
                      onchange={toggleSelectAllVisible}
                    />
                  </th>
                  <th class="py-2.5 px-3 font-medium">Instance</th>
                  <th class="py-2.5 px-3 font-medium">Process</th>
                  <th class="py-2.5 px-3 font-medium">State</th>
                  <th class="py-2.5 px-3 font-medium">PID</th>
                  <th class="py-2.5 px-3 font-medium">Uptime</th>
                  <th class="py-2.5 px-3 font-medium">RAM</th>
                  <th class="py-2.5 px-3 font-medium">Info</th>
                  <th class="py-2.5 px-3 font-medium text-right">Actions</th>
                </tr>
              </thead>
              <tbody class="divide-y">
                {#if flatFilteredRows.length === 0}
                  <tr>
                    <td colspan="9" class="py-8 px-4 text-center" style="color: var(--muted);">
                      No processes match the current filters.
                    </td>
                  </tr>
                {:else}
                  {#each flatFilteredRows as row (row.key)}
                    {@const isRunning = row.proc.statename.toUpperCase() === 'RUNNING'}
                    <tr class="table-row">
                      <td class="py-2.5 px-3">
                        <input
                          type="checkbox"
                          aria-label={`Select ${row.proc.full_name}`}
                          checked={Boolean(selectedKeys[row.key])}
                          onchange={() => toggleRowSelection(row.key)}
                        />
                      </td>
                      <td class="py-2.5 px-3 whitespace-nowrap font-medium">{row.instance.name}</td>
                      <td class="py-2.5 px-3 whitespace-nowrap">
                        <button
                          type="button"
                          class="font-medium hover:underline"
                          onclick={() => openInspector(row.instance.id, row.proc.full_name)}
                        >
                          <span style="color: var(--muted);">{row.proc.group}:</span>{row.proc.name}
                        </button>
                      </td>
                      <td class="py-2.5 px-3 whitespace-nowrap">
                        <span
                          class="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                          style={stateBadgeStyle(row.proc.statename)}
                        >
                          {row.proc.statename}
                        </span>
                      </td>
                      <td class="py-2.5 px-3 mono-tabular whitespace-nowrap">
                        {row.proc.pid > 0 ? row.proc.pid : '—'}
                      </td>
                      <td class="py-2.5 px-3 mono-tabular whitespace-nowrap">
                        {formatUptime(row.proc.uptime_secs)}
                      </td>
                      <td class="py-2.5 px-3 mono-tabular whitespace-nowrap">
                        {row.proc.memory_bytes !== null ? formatBytes(row.proc.memory_bytes) : '—'}
                      </td>
                      <td
                        class="py-2.5 px-3 max-w-[260px] truncate"
                        style={row.proc.spawnerr ? 'color: var(--err);' : 'color: var(--muted);'}
                        title={row.proc.spawnerr || row.proc.description}
                      >
                        {row.proc.spawnerr || row.proc.description || '—'}
                      </td>
                      <td class="py-2.5 px-3 whitespace-nowrap text-right">
                        <div class="inline-flex items-center gap-1.5">
                          <button
                            type="button"
                            class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium"
                            onclick={() => openInspector(row.instance.id, row.proc.full_name)}
                          >
                            Logs
                          </button>
                          <ActionMenu
                            label={`Actions for ${row.proc.full_name}`}
                            compact
                            items={[
                              {
                                id: 'restart',
                                label: 'Restart',
                                onSelect: () => runAction(row.instance.id, 'restart', row.proc.full_name),
                              },
                              {
                                id: isRunning ? 'stop' : 'start',
                                label: isRunning ? 'Stop process' : 'Start process',
                                tone: isRunning ? 'danger' : 'default',
                                dividerBefore: true,
                                onSelect: () =>
                                  runAction(row.instance.id, isRunning ? 'stop' : 'start', row.proc.full_name),
                              },
                            ]}
                          />
                        </div>
                      </td>
                    </tr>
                  {/each}
                {/if}
              </tbody>
            </table>
          </div>
        </div>
      {/if}
    {/if}

  <!-- ====================================================================== -->
  <!-- TAB 2: INSTANCES (Multivisor Fleet Management)                         -->
  <!-- ====================================================================== -->
  {:else if activeTab === 'instances'}
    <div class="space-y-4">
      {#if showInstanceComposer}
        <form class="panel-card p-5 space-y-4" onsubmit={handleSaveInstance}>
          <div class="flex items-center justify-between gap-2">
            <h2 class="text-sm font-semibold">
              {editingInstanceId ? 'Edit Supervisor Instance' : 'Add Supervisor Instance'}
            </h2>
            <button
              type="button"
              class="text-xs underline"
              style="color: var(--muted);"
              onclick={() => (showInstanceComposer = false)}
            >
              Cancel
            </button>
          </div>

          <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
            <div class="space-y-1">
              <label for="sup-inst-name" class="block text-xs font-medium">Instance Name</label>
              <input
                id="sup-inst-name"
                type="text"
                class="field-input"
                placeholder="e.g. prod-workers-01"
                required
                bind:value={instName}
              />
            </div>

            <div class="space-y-1">
              <label for="sup-inst-url" class="block text-xs font-medium">XML-RPC Endpoint URL</label>
              <input
                id="sup-inst-url"
                type="text"
                class="field-input mono-tabular"
                placeholder="http://10.0.0.5:9001/RPC2 or unix:///run/supervisor.sock"
                required
                bind:value={instUrl}
              />
              <p class="text-[11px]" style="color: var(--muted);">
                Supports <code>http://</code>, <code>https://</code> (<code>/RPC2</code> added automatically), or <code>unix://</code>.
              </p>
            </div>

            <div class="space-y-1">
              <label for="sup-inst-user" class="block text-xs font-medium">Username (optional)</label>
              <input
                id="sup-inst-user"
                type="text"
                class="field-input"
                autocomplete="off"
                bind:value={instUsername}
              />
            </div>

            <div class="space-y-1">
              <label for="sup-inst-pass" class="block text-xs font-medium">
                Password (optional, encrypted at rest)
              </label>
              <input
                id="sup-inst-pass"
                type="password"
                class="field-input"
                autocomplete="new-password"
                placeholder={editingInstanceId ? 'Leave blank to keep existing password' : ''}
                bind:value={instPassword}
              />
              {#if editingInstanceId}
                <label class="inline-flex items-center gap-1.5 text-[11px] mt-1" style="color: var(--muted);">
                  <input type="checkbox" bind:checked={instClearPassword} />
                  Clear stored password
                </label>
              {/if}
            </div>

            <div class="space-y-1">
              <label for="sup-inst-tags" class="block text-xs font-medium">Tags (comma-separated)</label>
              <input
                id="sup-inst-tags"
                type="text"
                class="field-input"
                placeholder="prod, bots, eu-west"
                bind:value={instTags}
              />
            </div>

            <div class="flex items-end pb-1">
              <label class="inline-flex items-center gap-2 text-xs font-medium">
                <input type="checkbox" bind:checked={instEnabled} />
                Enabled (include in live overview)
              </label>
            </div>
          </div>

          {#if instTestResult}
            <div
              class="rounded-lg border px-3.5 py-2.5 text-xs"
              style={instTestResult.ok
                ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
            >
              {#if instTestResult.ok}
                Connected! Supervisor {instTestResult.daemon.supervisor_version ?? ''} ·
                {instTestResult.process_count} process(es) discovered.
              {:else}
                Connection failed: {instTestResult.daemon.error ?? 'Unknown error'}
              {/if}
            </div>
          {/if}

          <div class="flex flex-wrap items-center gap-2">
            <button
              type="button"
              class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium disabled:opacity-60"
              disabled={instTesting || !instUrl.trim()}
              onclick={handleTestDraft}
            >
              {instTesting ? 'Testing…' : 'Test Connection'}
            </button>
            <button
              type="submit"
              class="btn-primary rounded-lg px-3.5 py-1.5 text-xs font-medium disabled:opacity-60"
              disabled={instSaving}
            >
              {instSaving ? 'Saving…' : editingInstanceId ? 'Save Changes' : 'Save Instance'}
            </button>
          </div>
        </form>
      {/if}

      <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
        {#each instances as inst (inst.id)}
          {@const testRes = instanceTestById[inst.id]}
          <div class="panel-card p-4 space-y-3">
            <div class="flex items-start justify-between gap-3">
              <div class="min-w-0 space-y-1">
                <div class="flex items-center gap-2">
                  <span
                    class="h-2.5 w-2.5 rounded-full shrink-0"
                    style={`background-color: ${inst.daemon.available ? 'var(--ok)' : 'var(--err)'};`}
                  ></span>
                  <h3 class="text-sm font-semibold truncate">{inst.name}</h3>
                  {#if inst.is_local}
                    <span
                      class="rounded px-1.5 py-0.5 text-[10px] border uppercase tracking-wide"
                      style="background-color: var(--accent-soft); border-color: var(--accent-border);"
                    >
                      Built-in
                    </span>
                  {:else if !inst.enabled}
                    <span
                      class="rounded px-1.5 py-0.5 text-[10px] border uppercase tracking-wide"
                      style="background-color: var(--surface-elevated); color: var(--muted);"
                    >
                      Disabled
                    </span>
                  {/if}
                </div>
                <div class="text-xs mono-tabular wrap-anywhere" style="color: var(--muted);">
                  {inst.daemon.endpoint || inst.url}
                </div>
              </div>

              <div class="text-right shrink-0">
                <div class="text-xs font-semibold mono-tabular">
                  {inst.processes.length} proc{inst.processes.length === 1 ? '' : 's'}
                </div>
                {#if inst.daemon.supervisor_version}
                  <div class="text-[11px] mono-tabular" style="color: var(--muted);">
                    v{inst.daemon.supervisor_version}
                  </div>
                {/if}
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-1.5 text-[11px]" style="color: var(--muted);">
              {#if inst.username || inst.has_password}
                <span class="rounded border px-1.5 py-0.5" style="background-color: var(--surface-elevated);">
                  Auth: {inst.username || 'Basic'}
                </span>
              {/if}
              {#if inst.tags}
                {#each inst.tags.split(',').map((t) => t.trim()).filter(Boolean) as tag (tag)}
                  <span class="rounded border px-1.5 py-0.5" style="background-color: var(--surface-elevated);">
                    {tag}
                  </span>
                {/each}
              {/if}
            </div>

            {#if !inst.daemon.available && inst.daemon.error}
              <div class="text-xs wrap-anywhere" style="color: var(--err);">
                {inst.daemon.error}
              </div>
            {/if}

            {#if testRes}
              <div
                class="rounded border px-2.5 py-1.5 text-[11px]"
                style={testRes.ok
                  ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                  : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
              >
                {testRes.ok
                  ? `Test OK · ${testRes.process_count} process(es)`
                  : `Test failed: ${testRes.daemon.error ?? 'unreachable'}`}
              </div>
            {/if}

            <div class="flex flex-wrap items-center justify-between gap-2 pt-2 border-t" style="border-color: var(--border-subtle);">
              <button
                type="button"
                class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
                disabled={busyKeys[`test:${inst.id}`]}
                onclick={() => handleTestSavedInstance(inst.id)}
              >
                {busyKeys[`test:${inst.id}`] ? 'Testing…' : 'Test Connection'}
              </button>

              {#if !inst.is_local}
                {#if confirmDangerKey === `del-inst:${inst.id}`}
                  <div class="inline-flex items-center gap-1.5">
                    <button
                      type="button"
                      class="h-7 rounded-md border px-2.5 text-xs font-semibold"
                      style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                      onclick={() => handleDeleteInstance(inst)}
                    >
                      Confirm Delete
                    </button>
                    <button
                      type="button"
                      class="btn-secondary h-7 rounded-md px-2 text-xs"
                      onclick={() => (confirmDangerKey = null)}
                    >
                      Cancel
                    </button>
                  </div>
                {:else}
                  <ActionMenu
                    label={`Manage instance ${inst.name}`}
                    compact
                    items={[
                      {
                        id: 'edit',
                        label: 'Edit instance',
                        onSelect: () => openEditInstance(inst),
                      },
                      {
                        id: 'toggle',
                        label: inst.enabled ? 'Disable instance' : 'Enable instance',
                        disabled: Boolean(busyKeys[`toggle:${inst.id}`]),
                        onSelect: () => handleToggleInstanceEnabled(inst),
                      },
                      {
                        id: 'delete',
                        label: 'Delete instance…',
                        tone: 'danger',
                        dividerBefore: true,
                        onSelect: () => {
                          confirmDangerKey = `del-inst:${inst.id}`;
                        },
                      },
                    ]}
                  />
                {/if}
              {/if}
            </div>
          </div>
        {/each}
      </div>
    </div>

  <!-- ====================================================================== -->
  <!-- TAB 3: LOCAL CONFIGS (conf.d Editor)                                   -->
  <!-- ====================================================================== -->
  {:else}
    <div class="space-y-4">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="text-xs" style="color: var(--muted);">
          Directory: <span class="mono-tabular font-medium" style="color: var(--text);">{configsDir}</span>
          {#if configsLoaded && !configsAvailable}
            <span class="ml-2" style="color: var(--warn);">(directory does not exist yet — saving a new config will create it)</span>
          {/if}
        </div>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium"
            onclick={loadConfigs}
            disabled={configsLoading}
          >
            {configsLoading ? 'Loading…' : 'Reload List'}
          </button>
          <button
            type="button"
            class="btn-primary rounded-lg px-3 py-1.5 text-xs font-medium"
            onclick={startNewConfig}
          >
            + New Config
          </button>
        </div>
      </div>

      <div class="grid grid-cols-1 lg:grid-cols-[290px_1fr] gap-4 items-start">
        <!-- File List -->
        <div class="panel-card overflow-hidden">
          <div
            class="px-3.5 py-2.5 border-b text-xs font-semibold"
            style="background-color: var(--surface-elevated);"
          >
            Program Config Files ({configFiles.length})
          </div>
          {#if configsLoading && !configsLoaded}
            <div class="p-4 text-xs" style="color: var(--muted);">Loading config files…</div>
          {:else if configFiles.length === 0}
            <div class="p-4 text-xs space-y-2" style="color: var(--muted);">
              <p>No <code>.conf</code> files found in <code>{configsDir}</code>.</p>
              <button
                type="button"
                class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium"
                onclick={startNewConfig}
              >
                Create starter .conf
              </button>
            </div>
          {:else}
            <div class="divide-y max-h-[520px] overflow-y-auto">
              {#each configFiles as file (file.filename)}
                <button
                  type="button"
                  class="w-full text-left px-3.5 py-2.5 space-y-1 transition-colors"
                  style={activeConfigName === file.filename && !isNewConfig
                    ? 'background-color: var(--accent-soft);'
                    : ''}
                  onclick={() => openConfigFile(file.filename)}
                >
                  <div class="flex items-center justify-between gap-2">
                    <span class="text-xs font-medium mono-tabular truncate">{file.filename}</span>
                    <span class="text-[10px] mono-tabular shrink-0" style="color: var(--muted);">
                      {formatBytes(file.size_bytes)}
                    </span>
                  </div>
                  {#if file.programs.length > 0}
                    <div class="flex flex-wrap gap-1">
                      {#each file.programs as prog (prog)}
                        <span
                          class="rounded px-1.5 py-0.5 text-[10px] mono-tabular border"
                          style="background-color: var(--surface-elevated); color: var(--muted);"
                        >
                          {prog}
                        </span>
                      {/each}
                    </div>
                  {/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>

        <!-- Config Editor -->
        <div class="panel-card p-4 space-y-3.5">
          {#if !isNewConfig && !activeConfigName}
            <div class="py-12 text-center space-y-2">
              <p class="text-sm font-medium">Select a <code>.conf</code> file to view or edit</p>
              <p class="text-xs" style="color: var(--muted);">
                Edits are written atomically with automatic backups in <code>.rustops-backups/</code>.
              </p>
            </div>
          {:else if configReading}
            <div class="py-12 text-center text-xs" style="color: var(--muted);">
              Reading configuration…
            </div>
          {:else}
            <div class="flex flex-wrap items-end justify-between gap-3">
              <div class="flex-1 min-w-[200px] space-y-1">
                <label for="sup-conf-filename" class="block text-xs font-medium">
                  Config Filename (must end with <code>.conf</code>)
                </label>
                <input
                  id="sup-conf-filename"
                  type="text"
                  class="field-input mono-tabular"
                  readonly={!isNewConfig}
                  bind:value={editConfigFilename}
                />
              </div>

              {#if !isNewConfig && activeConfigName}
                {#if confirmDeleteConfig === activeConfigName}
                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      class="rounded-lg border px-3 py-1.5 text-xs font-semibold"
                      style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                      disabled={configDeleting}
                      onclick={() => handleDeleteConfig(activeConfigName!)}
                    >
                      Confirm Delete
                    </button>
                    <button
                      type="button"
                      class="text-xs px-1.5"
                      style="color: var(--muted);"
                      onclick={() => (confirmDeleteConfig = null)}
                    >
                      Cancel
                    </button>
                  </div>
                {:else}
                  <button
                    type="button"
                    class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium"
                    onclick={() => (confirmDeleteConfig = activeConfigName)}
                  >
                    Delete File
                  </button>
                {/if}
              {/if}
            </div>

            <div class="space-y-1">
              <label for="sup-conf-content" class="block text-xs font-medium">INI Content</label>
              <textarea
                id="sup-conf-content"
                rows="16"
                spellcheck="false"
                class="field-input mono-tabular text-xs leading-relaxed"
                bind:value={editConfigContent}
              ></textarea>
            </div>

            <div class="flex flex-wrap items-center gap-2">
              <button
                type="button"
                class="btn-primary rounded-lg px-3.5 py-1.5 text-xs font-medium disabled:opacity-60"
                disabled={configSaving || !editConfigFilename.trim()}
                onclick={() => handleSaveConfig(true)}
              >
                {configSaving ? 'Applying…' : 'Save & Apply (Update)'}
              </button>
              <button
                type="button"
                class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                disabled={configSaving || !editConfigFilename.trim()}
                onclick={() => handleSaveConfig(false)}
              >
                Save Only
              </button>
            </div>
          {/if}
        </div>
      </div>
    </div>
  {/if}
</section>

<!-- ======================================================================== -->
<!-- SLIDE-OVER PROCESS INSPECTOR & LIVE LOG DRAWER                           -->
<!-- ======================================================================== -->
{#if inspectedRef && inspectedProcess}
  {@const { instance, proc } = inspectedProcess}
  {@const isRunning = proc.statename.toUpperCase() === 'RUNNING'}
  <div class="fixed inset-0 z-50 flex justify-end">
    <div
      class="drawer-backdrop fixed inset-0"
      aria-hidden="true"
      onclick={closeInspector}
    ></div>

    <div
      role="dialog"
      aria-modal="true"
      aria-label={`Process inspector for ${proc.full_name}`}
      class="drawer-panel relative z-10 w-full max-w-2xl h-dvh border-l shadow-2xl flex flex-col"
    >
      <!-- Drawer Header -->
      <div class="px-5 py-4 border-b flex items-start justify-between gap-3 shrink-0">
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <h2 class="text-base font-semibold truncate">{proc.full_name}</h2>
            <span
              class="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[10px] font-semibold"
              style={stateBadgeStyle(proc.statename)}
            >
              {proc.statename}
            </span>
          </div>
          <div class="text-xs" style="color: var(--muted);">
            Instance: <span class="font-medium" style="color: var(--text);">{instance.name}</span>
            · Group: <span class="mono-tabular">{proc.group}</span>
          </div>
        </div>

        <button
          type="button"
          class="btn-secondary inline-flex h-8 w-8 items-center justify-center rounded-lg shrink-0"
          aria-label="Close process inspector"
          onclick={closeInspector}
        >
          <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round">
            <path d="M18 6L6 18M6 6l12 12" />
          </svg>
        </button>
      </div>

      <!-- Drawer Body -->
      <div class="flex-1 min-h-0 flex flex-col p-5 gap-4 overflow-y-auto">
        {#if proc.spawnerr}
          <div
            role="alert"
            class="rounded-lg border px-3.5 py-2.5 text-xs wrap-anywhere"
            style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
          >
            <strong>Spawn error:</strong> {proc.spawnerr}
          </div>
        {/if}

        <!-- Metadata Grid -->
        <div class="grid grid-cols-2 sm:grid-cols-4 gap-2.5 text-xs">
          <div class="rounded-lg border p-2.5" style="background-color: var(--surface-elevated);">
            <div class="text-[10px] uppercase" style="color: var(--muted);">PID</div>
            <div class="mt-0.5 font-semibold mono-tabular">{proc.pid > 0 ? proc.pid : '—'}</div>
          </div>
          <div class="rounded-lg border p-2.5" style="background-color: var(--surface-elevated);">
            <div class="text-[10px] uppercase" style="color: var(--muted);">Uptime</div>
            <div class="mt-0.5 font-semibold mono-tabular">{formatUptime(proc.uptime_secs)}</div>
          </div>
          <div class="rounded-lg border p-2.5" style="background-color: var(--surface-elevated);">
            <div class="text-[10px] uppercase" style="color: var(--muted);">Exit Status</div>
            <div class="mt-0.5 font-semibold mono-tabular">{proc.exitstatus}</div>
          </div>
          <div class="rounded-lg border p-2.5" style="background-color: var(--surface-elevated);">
            <div class="text-[10px] uppercase" style="color: var(--muted);">RSS / Threads</div>
            <div class="mt-0.5 font-semibold mono-tabular">
              {proc.memory_bytes !== null ? formatBytes(proc.memory_bytes) : '—'}
              {#if proc.threads !== null}
                <span class="font-normal" style="color: var(--muted);"> / {proc.threads}t</span>
              {/if}
            </div>
          </div>
        </div>

        <!-- Lifecycle & Signal Controls -->
        <div class="flex flex-wrap items-center gap-2">
          {#if isRunning}
            <button
              type="button"
              class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium"
              onclick={() => runAction(instance.id, 'stop', proc.full_name)}
            >
              Stop
            </button>
          {:else}
            <button
              type="button"
              class="btn-primary rounded-lg px-3 py-1.5 text-xs font-medium"
              onclick={() => runAction(instance.id, 'start', proc.full_name)}
            >
              Start
            </button>
          {/if}

          <button
            type="button"
            class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium"
            onclick={() => runAction(instance.id, 'restart', proc.full_name)}
          >
            Restart
          </button>

          {#if confirmDangerKey === `clear_log:${instance.id}:${proc.full_name}`}
            <button
              type="button"
              class="rounded-lg border px-3 py-1.5 text-xs font-semibold"
              style="background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);"
              onclick={() => runAction(instance.id, 'clear_log', proc.full_name)}
            >
              Confirm Clear Logs
            </button>
            <button
              type="button"
              class="text-xs px-1"
              style="color: var(--muted);"
              onclick={() => (confirmDangerKey = null)}
            >
              Cancel
            </button>
          {:else}
            <button
              type="button"
              class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium"
              onclick={() => (confirmDangerKey = `clear_log:${instance.id}:${proc.full_name}`)}
            >
              Clear Logs
            </button>
          {/if}

          {#if isRunning}
            <div class="flex items-center gap-1.5 ml-auto">
              <select
                aria-label="POSIX signal"
                class="field-input !w-auto !py-1.5 text-xs mono-tabular"
                bind:value={selectedSignal}
              >
                {#each SIGNALS as sig (sig)}
                  <option value={sig}>SIG{sig}</option>
                {/each}
              </select>
              <button
                type="button"
                class="btn-secondary rounded-lg px-2.5 py-1.5 text-xs font-medium"
                onclick={() => runAction(instance.id, 'signal', proc.full_name, selectedSignal)}
              >
                Send
              </button>
            </div>
          {/if}
        </div>

        <!-- Log File Paths -->
        {#if proc.stdout_logfile || proc.stderr_logfile}
          <div class="text-[11px] mono-tabular space-y-0.5 wrap-anywhere" style="color: var(--muted);">
            {#if proc.stdout_logfile}
              <div>stdout: {proc.stdout_logfile}</div>
            {/if}
            {#if proc.stderr_logfile}
              <div>stderr: {proc.stderr_logfile}</div>
            {/if}
          </div>
        {/if}

        <!-- Live Log Tail Console -->
        <div class="flex-1 min-h-[260px] flex flex-col rounded-xl border overflow-hidden">
          <div
            class="px-3 py-2 border-b flex flex-wrap items-center gap-2"
            style="background-color: var(--surface-elevated);"
          >
            <div class="inline-flex rounded-md border p-0.5 text-xs" style="background-color: var(--surface);">
              <button
                type="button"
                class="rounded px-2.5 py-0.5 font-medium"
                style={logStream === 'stdout'
                  ? 'background-color: var(--accent-soft); color: var(--text);'
                  : 'color: var(--muted);'}
                onclick={() => switchLogStream('stdout')}
              >
                stdout
              </button>
              <button
                type="button"
                class="rounded px-2.5 py-0.5 font-medium"
                style={logStream === 'stderr'
                  ? 'background-color: var(--err-bg); color: var(--err);'
                  : 'color: var(--muted);'}
                onclick={() => switchLogStream('stderr')}
              >
                stderr
              </button>
            </div>

            <input
              type="search"
              class="field-input !w-44 !py-1 text-xs"
              placeholder="Filter log lines…"
              aria-label="Filter log lines"
              bind:value={logSearch}
            />

            <div class="flex items-center gap-1.5 ml-auto text-[11px]">
              <button
                type="button"
                class="rounded-md border px-2 py-1 font-medium inline-flex items-center gap-1"
                style={logFollow
                  ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                  : 'background-color: var(--surface); color: var(--muted);'}
                onclick={() => (logFollow = !logFollow)}
              >
                {#if logFollow}
                  <span class="h-1.5 w-1.5 rounded-full animate-pulse" style="background-color: var(--ok);"></span>
                {/if}
                Follow
              </button>
              <button
                type="button"
                class="btn-secondary rounded-md px-2 py-1 font-medium"
                onclick={() => (logWrap = !logWrap)}
              >
                {logWrap ? 'Wrap: On' : 'Wrap: Off'}
              </button>
              <button
                type="button"
                class="btn-secondary rounded-md px-2 py-1 font-medium"
                onclick={copyLogs}
              >
                {logCopied ? 'Copied' : 'Copy'}
              </button>
              <button
                type="button"
                class="btn-secondary rounded-md px-2 py-1 font-medium"
                onclick={() => fetchLogs(true)}
              >
                Reload
              </button>
            </div>
          </div>

          {#if logError}
            <div class="p-4 text-xs" style="color: var(--err);">{logError}</div>
          {:else if logLoading && !logContent}
            <div class="p-4 text-xs" style="color: var(--muted);">Loading {logStream} log…</div>
          {:else}
            <pre
              bind:this={logConsoleEl}
              class={`flex-1 m-0 p-3.5 text-xs mono-tabular leading-relaxed overflow-auto select-text ${
                logWrap ? 'whitespace-pre-wrap break-words' : 'whitespace-pre'
              }`}
              style="background-color: var(--bg); color: var(--text); overscroll-behavior: contain;"
            >{filteredLogLines.length > 0
                ? filteredLogLines.join('\n')
                : logSearch.trim()
                  ? 'No log lines match the filter.'
                  : `(no ${logStream} output yet)`}</pre>
          {/if}
        </div>
      </div>
    </div>
  </div>
{/if}
