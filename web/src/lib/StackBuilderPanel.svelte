<script lang="ts">
  import ActionMenu, { type ActionMenuItem } from './ActionMenu.svelte';
  import {
    backupSqliteVolume,
    formatBytes,
    getProjectDatabaseConnection,
    migrateProjectDatabase,
    rotateProjectDatabasePassword,
    runProjectMigration,
    updateProject,
    uploadProjectPostgres,
    uploadProjectSqlite,
    type ApplyDatabaseWizardResponse,
    type ProjectDatabaseConnectionResponse,
    type ProjectView,
    type RunMigrationResponse,
    type SqliteUrlFormat,
    type StackComponent,
  } from './api';
  import DatabaseWizardModal from './DatabaseWizardModal.svelte';
  import RedisWizardPanel from './RedisWizardPanel.svelte';

  interface Props {
    project: ProjectView;
    onProjectUpdated: (next: ProjectView, note?: string) => void;
    onOpenDatabases?: () => void;
  }

  let { project, onProjectUpdated, onOpenDatabases }: Props = $props();

  interface EditableComponent {
    uid: number;
    name: string;
    sourceType: 'build' | 'image';
    context: string;
    dockerfile: string;
    image: string;
    port: string;
    container_port: string;
    commandText: string;
    volumesText: string;
    depends_on: string[];
    primary: boolean;
  }

  let nextUid = 1;
  let wizardOpen = $state(false);
  let lastSyncedSlug = $state('');

  let parts = $state<EditableComponent[]>([]);
  let savingStack = $state(false);
  let stackFeedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);
  let showPreview = $state(false);
  let copiedSnippet = $state(false);

  // Migration runner state
  let runningMigration = $state(false);
  let migrationResult = $state<RunMigrationResponse | null>(null);
  let migrationError = $state<string | null>(null);

  // Connection string, rotation, DB migration, and file upload state
  let connInfo = $state<ProjectDatabaseConnectionResponse | null>(null);
  let loadingConn = $state(false);
  let showRawUrl = $state(false);
  let rotatingPw = $state(false);
  let confirmRotate = $state(false);
  let dbOpsFeedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);
  let copiedField = $state<string | null>(null);

  // PostgreSQL migration modal
  let migrateDialogEl: HTMLDialogElement | undefined = $state();
  let migrateCancelBtnEl: HTMLButtonElement | undefined = $state();
  let migrateTargetMode = $state<'shared_postgres' | 'dedicated_postgres' | 'external'>(
    'dedicated_postgres',
  );
  let migrateExternalUrl = $state('');
  let migrateStopApp = $state(true);
  let migrateRedeployAfter = $state(true);
  let migratingDb = $state(false);

  // Direct file upload (SQLite .db or Postgres .dump/.sql)
  let showUploadPanel = $state(false);
  let uploadKind = $state<'sqlite' | 'postgres'>('sqlite');
  let uploadSqlitePath = $state('/data/app.db');
  let uploadSqliteFormat = $state<SqliteUrlFormat>('file');
  let uploadPgTargetMode = $state<'shared_postgres' | 'dedicated_postgres'>('shared_postgres');
  let uploadFile = $state<File | null>(null);
  let uploadingFile = $state(false);
  let backingUpSqlite = $state(false);

  function toEditable(comp: StackComponent): EditableComponent {
    const hasImage = Boolean(comp.image && comp.image.trim().length > 0);
    return {
      uid: nextUid++,
      name: comp.name,
      sourceType: hasImage ? 'image' : 'build',
      context: comp.context ?? '.',
      dockerfile: comp.dockerfile ?? 'Dockerfile',
      image: comp.image ?? '',
      port: comp.port ? String(comp.port) : '',
      container_port: comp.container_port ? String(comp.container_port) : '',
      commandText: comp.command.join(' '),
      volumesText: comp.volumes.join('\n'),
      depends_on: [...comp.depends_on],
      primary: comp.primary,
    };
  }

  $effect(() => {
    if (project.slug !== lastSyncedSlug) {
      lastSyncedSlug = project.slug;
      parts = (project.stack_services ?? []).map(toEditable);
      stackFeedback = null;
      migrationResult = null;
      migrationError = null;
      connInfo = null;
      showRawUrl = false;
      confirmRotate = false;
      dbOpsFeedback = null;
      uploadFile = null;
      uploadKind = project.db_mode === 'sqlite' ? 'sqlite' : 'postgres';
      uploadSqliteFormat = project.sqlite_format || 'file';
      uploadPgTargetMode =
        project.db_mode === 'dedicated_postgres' ? 'dedicated_postgres' : 'shared_postgres';
    }
  });

  function dbModeLabel(mode: string): string {
    switch (mode) {
      case 'shared_postgres':
        return 'Shared PostgreSQL (rustops-postgres)';
      case 'dedicated_postgres':
        return `Dedicated PostgreSQL (rustops-pg-${project.slug.replace(/_/g, '-')})`;
      case 'sqlite':
        return `SQLite (volume rustops_sqlite_${project.slug.replace(/-/g, '_')})`;
      case 'external':
        return 'External Database URL';
      case 'none':
        return 'No Database (Stateless)';
      default:
        return 'Auto (follows rustops.toml)';
    }
  }

  function addPreset(kind: 'api' | 'worker' | 'web' | 'redis') {
    const existingNames = new Set(parts.map((p) => p.name.trim()));
    const uniqueName = (base: string) => {
      if (!existingNames.has(base)) return base;
      let i = 2;
      while (existingNames.has(`${base}-${i}`)) i++;
      return `${base}-${i}`;
    };

    const hasPrimary = parts.some((p) => p.primary);
    if (kind === 'api') {
      parts = [
        ...parts,
        {
          uid: nextUid++,
          name: uniqueName('api'),
          sourceType: 'build',
          context: './api',
          dockerfile: 'Dockerfile',
          image: '',
          port: String(project.port || 4000),
          container_port: String(project.port || 4000),
          commandText: '',
          volumesText: '',
          depends_on: [],
          primary: !hasPrimary,
        },
      ];
    } else if (kind === 'worker') {
      parts = [
        ...parts,
        {
          uid: nextUid++,
          name: uniqueName('worker'),
          sourceType: 'build',
          context: './api',
          dockerfile: 'Dockerfile',
          image: '',
          port: '',
          container_port: '',
          commandText: 'npm run worker',
          volumesText: '',
          depends_on: existingNames.has('redis') ? ['redis'] : [],
          primary: false,
        },
      ];
    } else if (kind === 'web') {
      parts = [
        ...parts,
        {
          uid: nextUid++,
          name: uniqueName('web'),
          sourceType: 'build',
          context: './web',
          dockerfile: 'Dockerfile',
          image: '',
          port: '8080',
          container_port: '80',
          commandText: '',
          volumesText: '',
          depends_on: existingNames.has('api') ? ['api'] : [],
          primary: !hasPrimary,
        },
      ];
    } else {
      parts = [
        ...parts,
        {
          uid: nextUid++,
          name: uniqueName('redis'),
          sourceType: 'image',
          context: '.',
          dockerfile: 'Dockerfile',
          image: 'redis:7-alpine',
          port: '',
          container_port: '',
          commandText: '',
          volumesText: 'redis_data:/data',
          depends_on: [],
          primary: false,
        },
      ];
    }
    stackFeedback = null;
  }

  function removePart(uid: number) {
    const removed = parts.find((p) => p.uid === uid);
    parts = parts
      .filter((p) => p.uid !== uid)
      .map((p) => ({
        ...p,
        depends_on: removed ? p.depends_on.filter((d) => d !== removed.name) : p.depends_on,
      }));
    if (parts.length > 0 && !parts.some((p) => p.primary)) {
      parts[0].primary = true;
    }
  }

  function setPrimary(uid: number) {
    parts = parts.map((p) => ({ ...p, primary: p.uid === uid }));
  }

  function toggleDependsOn(uid: number, depName: string) {
    parts = parts.map((p) => {
      if (p.uid !== uid) return p;
      const exists = p.depends_on.includes(depName);
      return {
        ...p,
        depends_on: exists
          ? p.depends_on.filter((d) => d !== depName)
          : [...p.depends_on, depName],
      };
    });
  }

  function serializeParts(): { components: StackComponent[]; error?: string } {
    const seen = new Set<string>();
    const out: StackComponent[] = [];
    for (const p of parts) {
      const name = p.name.trim().toLowerCase();
      if (!/^[a-z0-9][a-z0-9_-]{0,62}$/.test(name)) {
        return {
          components: [],
          error: `Part name "${p.name}" must use lowercase a-z, 0-9, '-' or '_'.`,
        };
      }
      if (seen.has(name)) {
        return { components: [], error: `Duplicate part name "${name}".` };
      }
      seen.add(name);

      const hostPort = p.port.trim() ? Number(p.port.trim()) : null;
      const containerPort = p.container_port.trim() ? Number(p.container_port.trim()) : null;
      if (hostPort !== null && (!Number.isInteger(hostPort) || hostPort < 1 || hostPort > 65535)) {
        return { components: [], error: `Part "${name}" has an invalid host port.` };
      }
      if (
        containerPort !== null &&
        (!Number.isInteger(containerPort) || containerPort < 1 || containerPort > 65535)
      ) {
        return { components: [], error: `Part "${name}" has an invalid container port.` };
      }
      if (p.sourceType === 'image' && !p.image.trim()) {
        return { components: [], error: `Part "${name}" requires a Docker image name.` };
      }

      const command = p.commandText
        .trim()
        .split(/\s+/)
        .filter((s) => s.length > 0);
      const volumes = p.volumesText
        .split('\n')
        .map((v) => v.trim())
        .filter((v) => v.length > 0);

      out.push({
        name,
        context: p.sourceType === 'build' ? p.context.trim() || '.' : null,
        dockerfile: p.sourceType === 'build' ? p.dockerfile.trim() || 'Dockerfile' : null,
        image: p.sourceType === 'image' ? p.image.trim() : null,
        port: hostPort,
        container_port: containerPort,
        command,
        volumes,
        depends_on: p.depends_on.filter((d) => d !== name),
        primary: p.primary,
      });
    }
    return { components: out };
  }

  let stackTomlPreview = $derived.by(() => {
    const { components } = serializeParts();
    if (components.length === 0) return '# No multi-part components configured (uses single service or repo compose.yml).';
    const blocks = components.map((c) => {
      const lines = ['[[components]]', `name = "${c.name}"`];
      if (c.image) {
        lines.push(`image = "${c.image}"`);
      } else {
        if (c.context) lines.push(`context = "${c.context}"`);
        if (c.dockerfile && c.dockerfile !== 'Dockerfile') lines.push(`dockerfile = "${c.dockerfile}"`);
      }
      if (c.port) lines.push(`port = ${c.port}`);
      if (c.container_port && c.container_port !== c.port) {
        lines.push(`container_port = ${c.container_port}`);
      }
      if (c.command.length > 0) lines.push(`command = ${JSON.stringify(c.command)}`);
      if (c.volumes.length > 0) lines.push(`volumes = ${JSON.stringify(c.volumes)}`);
      if (c.depends_on.length > 0) lines.push(`depends_on = ${JSON.stringify(c.depends_on)}`);
      if (c.primary) lines.push('primary = true');
      return lines.join('\n');
    });
    return blocks.join('\n\n');
  });

  async function handleSaveStack(e: SubmitEvent) {
    e.preventDefault();
    if (savingStack) return;
    const { components, error } = serializeParts();
    if (error) {
      stackFeedback = { kind: 'err', text: error };
      return;
    }
    savingStack = true;
    stackFeedback = null;
    try {
      const res = await updateProject(project.slug, { stack_services: components });
      parts = (res.project.stack_services ?? []).map(toEditable);
      stackFeedback = {
        kind: 'ok',
        text:
          components.length === 0
            ? 'Cleared multi-part stack override (will use single service or repo compose.yml).'
            : `Saved ${components.length}-part Compose stack. Deploy to apply changes.`,
      };
      onProjectUpdated(res.project);
    } catch (err) {
      stackFeedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed saving stack components.',
      };
    } finally {
      savingStack = false;
    }
  }

  async function handleRunMigration() {
    if (runningMigration) return;
    runningMigration = true;
    migrationError = null;
    migrationResult = null;
    try {
      migrationResult = await runProjectMigration(project.slug);
    } catch (err) {
      migrationError = err instanceof Error ? err.message : 'Migration failed.';
    } finally {
      runningMigration = false;
    }
  }

  function handleWizardApplied(res: ApplyDatabaseWizardResponse) {
    const note = res.provisioned
      ? `${res.provisioned.detail} (${res.provisioned.env_key} updated)`
      : `Database mode set to ${res.project.db_mode}`;
    onProjectUpdated(res.project, note);
  }

  async function copyStackToml() {
    try {
      await navigator.clipboard.writeText(stackTomlPreview);
      copiedSnippet = true;
      setTimeout(() => (copiedSnippet = false), 1600);
    } catch {
      // ignore
    }
  }

  async function copyDbField(key: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copiedField = key;
      setTimeout(() => {
        if (copiedField === key) copiedField = null;
      }, 1600);
    } catch {
      // ignore
    }
  }

  async function handleRevealConnection() {
    if (loadingConn) return;
    loadingConn = true;
    dbOpsFeedback = null;
    try {
      connInfo = await getProjectDatabaseConnection(project.slug);
      showRawUrl = true;
    } catch (err) {
      dbOpsFeedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed loading database connection info.',
      };
    } finally {
      loadingConn = false;
    }
  }

  async function handleRotatePassword() {
    if (rotatingPw) return;
    rotatingPw = true;
    dbOpsFeedback = null;
    try {
      const res = await rotateProjectDatabasePassword(project.slug);
      confirmRotate = false;
      if (connInfo) {
        connInfo = { ...connInfo, connection_url: res.connection_url, configured: true };
      }
      dbOpsFeedback = { kind: 'ok', text: res.note };
    } catch (err) {
      dbOpsFeedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed rotating database password.',
      };
    } finally {
      rotatingPw = false;
    }
  }

  function openMigrateDialog() {
    dbOpsFeedback = null;
    migrateTargetMode =
      project.db_mode === 'dedicated_postgres' ? 'shared_postgres' : 'dedicated_postgres';
    migrateExternalUrl = '';
    migrateStopApp = true;
    migrateRedeployAfter = true;
    if (migrateDialogEl && !migrateDialogEl.open) {
      migrateDialogEl.showModal();
      queueMicrotask(() => migrateCancelBtnEl?.focus());
    }
  }

  function closeMigrateDialog() {
    if (migrateDialogEl?.open) {
      migrateDialogEl.close();
    }
  }

  async function submitMigrateDatabase(e: SubmitEvent) {
    e.preventDefault();
    if (migratingDb) return;
    if (migrateTargetMode === 'external' && !migrateExternalUrl.trim()) {
      dbOpsFeedback = {
        kind: 'err',
        text: 'Enter a target postgres:// or postgresql:// URL.',
      };
      return;
    }
    migratingDb = true;
    dbOpsFeedback = null;
    try {
      const res = await migrateProjectDatabase(project.slug, {
        target_mode: migrateTargetMode,
        external_url: migrateTargetMode === 'external' ? migrateExternalUrl.trim() : undefined,
        stop_app: migrateStopApp,
        redeploy_after: migrateRedeployAfter,
      });
      closeMigrateDialog();
      dbOpsFeedback = {
        kind: 'ok',
        text: `PostgreSQL migration job queued (${res.job.id}). Check Jobs for live progress; source database will be preserved until you manually drop it.`,
      };
    } catch (err) {
      dbOpsFeedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed starting PostgreSQL migration.',
      };
    } finally {
      migratingDb = false;
    }
  }

  async function handleFileUpload(e: SubmitEvent) {
    e.preventDefault();
    if (uploadingFile || !uploadFile) return;
    uploadingFile = true;
    dbOpsFeedback = null;
    try {
      if (uploadKind === 'sqlite') {
        const res = await uploadProjectSqlite(project.slug, uploadFile, {
          path: uploadSqlitePath.trim() || '/data/app.db',
          format: uploadSqliteFormat,
        });
        dbOpsFeedback = {
          kind: 'ok',
          text: `${res.detail} (${res.env_key}=${res.env_value})`,
        };
        onProjectUpdated(res.project);
      } else {
        const res = await uploadProjectPostgres(project.slug, uploadFile, {
          target_mode: uploadPgTargetMode,
        });
        dbOpsFeedback = {
          kind: 'ok',
          text: `${res.detail} (saved backup: ${res.backup_filename})`,
        };
        onProjectUpdated(res.project);
      }
      uploadFile = null;
      connInfo = null;
    } catch (err) {
      dbOpsFeedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Database upload failed.',
      };
    } finally {
      uploadingFile = false;
    }
  }

  async function handleQuickSqliteBackup() {
    if (backingUpSqlite) return;
    backingUpSqlite = true;
    dbOpsFeedback = null;
    try {
      const res = await backupSqliteVolume(project.slug, uploadSqlitePath.trim() || '/data/app.db');
      dbOpsFeedback = {
        kind: 'ok',
        text: `SQLite backup created: ${res.backup.filename} (${formatBytes(res.backup.size_bytes)})`,
      };
    } catch (err) {
      dbOpsFeedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'SQLite backup failed.',
      };
    } finally {
      backingUpSqlite = false;
    }
  }
  let dbOpsMenuItems = $derived<ActionMenuItem[]>([
    ...(project.db_mode === 'shared_postgres' ||
    project.db_mode === 'dedicated_postgres' ||
    project.db_mode === 'external'
      ? [
          {
            id: 'migrate-pg',
            label: 'Migrate PostgreSQL…',
            onSelect: () => openMigrateDialog(),
          },
        ]
      : []),
    ...(project.db_mode === 'sqlite'
      ? [
          {
            id: 'backup-sqlite',
            label: backingUpSqlite ? 'Snapshotting…' : 'Backup SQLite (.db)',
            disabled: backingUpSqlite,
            onSelect: () => void handleQuickSqliteBackup(),
          },
        ]
      : []),
    ...(project.db_mode === 'shared_postgres' || project.db_mode === 'dedicated_postgres'
      ? [
          {
            id: 'rotate-pw',
            label: 'Rotate DB Password…',
            tone: 'warn' as const,
            dividerBefore: true,
            onSelect: () => {
              confirmRotate = true;
            },
          },
        ]
      : []),
  ]);
</script>

<div class="space-y-5">
  <!-- Database, Internal Network & Migrations Card -->
  <section class="panel-card p-5 space-y-4">
    <div class="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-3">
      <div>
        <h2 class="text-sm font-semibold">Database, Shared Network &amp; Migrations</h2>
        <p class="text-xs mt-0.5" style="color: var(--muted);">
          Pick shared or dedicated PostgreSQL (or external DB), attach to <code>rustops-shared</code>,
          and run schema migrations.
        </p>
      </div>
      <div class="flex items-center gap-2 shrink-0 flex-wrap">
        {#if onOpenDatabases}
          <button
            type="button"
            class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium"
            onclick={onOpenDatabases}
          >
            Open Databases Page
          </button>
        {/if}
        <button
          type="button"
          class="btn-primary rounded-lg px-3.5 py-1.5 text-xs font-medium"
          onclick={() => (wizardOpen = true)}
        >
          Database Wizard
        </button>
      </div>
    </div>

    <div class="grid grid-cols-1 md:grid-cols-3 gap-3 text-xs">
      <div class="panel-card p-3.5" style="background-color: var(--bg);">
        <div class="text-[11px]" style="color: var(--muted);">Database Mode</div>
        <div class="font-medium mt-1 wrap-anywhere">{dbModeLabel(project.db_mode)}</div>
        <div class="text-[11px] mono-tabular mt-0.5" style="color: var(--muted);">
          env: {project.db_env_key || 'DATABASE_URL'}
        </div>
      </div>

      <div class="panel-card p-3.5" style="background-color: var(--bg);">
        <div class="text-[11px]" style="color: var(--muted);">Internal Network</div>
        <div class="font-medium mt-1 flex items-center gap-1.5">
          <span
            class="h-2 w-2 rounded-full shrink-0"
            style={`background-color: ${project.shared_network ? 'var(--ok)' : 'var(--muted)'};`}
          ></span>
          <span>{project.shared_network ? 'rustops-shared' : 'Isolated / rustops.toml'}</span>
        </div>
        <div class="text-[11px] mono-tabular mt-0.5" style="color: var(--muted);">
          alias: {project.network_alias || project.slug.replace(/_/g, '-')}
        </div>
      </div>

      <div class="panel-card p-3.5 flex flex-col justify-between gap-2" style="background-color: var(--bg);">
        <div>
          <div class="text-[11px]" style="color: var(--muted);">Migration Command</div>
          <div class="font-medium mono-tabular mt-1 wrap-anywhere">
            {project.migrate_command || 'Not configured'}
          </div>
        </div>
        {#if project.migrate_command}
          <button
            type="button"
            class="btn-secondary rounded-md px-2.5 py-1 text-[11px] font-medium self-start disabled:opacity-60"
            onclick={handleRunMigration}
            disabled={runningMigration}
          >
            {runningMigration ? 'Running migration…' : 'Run Migration Now'}
          </button>
        {/if}
      </div>
    </div>

    {#if migrationError}
      <div
        role="alert"
        class="rounded-lg border px-3.5 py-2.5 text-xs wrap-anywhere"
        style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
      >
        {migrationError}
      </div>
    {/if}

    {#if migrationResult}
      <div
        role="status"
        aria-live="polite"
        class="rounded-lg border p-3 text-xs space-y-1.5"
        style={migrationResult.ok
          ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
          : 'background-color: var(--err-bg); border-color: var(--err-border);'}
      >
        <div class="font-medium">
          Migration {migrationResult.ok ? 'succeeded' : 'failed'} in service
          <code>{migrationResult.service}</code> (exit {migrationResult.exit_code})
        </div>
        {#if migrationResult.stdout.trim()}
          <pre
            class="rounded border p-2 text-[11px] mono-tabular overflow-x-auto max-h-48"
            style="background-color: var(--bg); color: var(--text);"
          >{migrationResult.stdout}</pre>
        {/if}
        {#if migrationResult.stderr.trim()}
          <pre
            class="rounded border p-2 text-[11px] mono-tabular overflow-x-auto max-h-48"
            style="background-color: var(--bg); color: var(--err);"
          >{migrationResult.stderr}</pre>
        {/if}
      </div>
    {/if}

    <!-- Cross-Project Connection String, Postgres Migration & File Import Controls -->
    <div class="pt-3 border-t space-y-3">
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="btn-secondary h-8 rounded-md px-3 text-xs font-medium disabled:opacity-60"
          onclick={handleRevealConnection}
          disabled={loadingConn}
        >
          {loadingConn ? 'Loading…' : connInfo ? 'Refresh Connection Info' : 'Connection String'}
        </button>

        <button
          type="button"
          class="btn-secondary h-8 rounded-md px-3 text-xs font-medium"
          onclick={() => (showUploadPanel = !showUploadPanel)}
        >
          {showUploadPanel ? 'Hide File Import' : 'Upload SQLite / PG Backup'}
        </button>

        {#if confirmRotate}
          <div class="inline-flex items-center gap-1.5">
            <button
              type="button"
              class="btn-secondary h-8 rounded-md px-2.5 text-xs font-medium"
              disabled={rotatingPw}
              onclick={() => (confirmRotate = false)}
            >
              Cancel
            </button>
            <button
              type="button"
              class="h-8 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
              style="background-color: var(--warn); color: #09090b;"
              disabled={rotatingPw}
              onclick={handleRotatePassword}
            >
              {rotatingPw ? 'Rotating…' : 'Confirm Rotate'}
            </button>
          </div>
        {:else if dbOpsMenuItems.length > 0}
          <ActionMenu
            label="More database operations"
            items={dbOpsMenuItems}
          />
        {/if}
      </div>

      {#if dbOpsFeedback}
        <div
          role="status"
          aria-live="polite"
          class="rounded-lg border px-3.5 py-2.5 text-xs flex items-center justify-between gap-3 wrap-anywhere"
          style={dbOpsFeedback.kind === 'ok'
            ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
            : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
        >
          <span>{dbOpsFeedback.text}</span>
          <button
            type="button"
            class="underline shrink-0 text-[11px]"
            onclick={() => (dbOpsFeedback = null)}
          >
            Dismiss
          </button>
        </div>
      {/if}

      {#if connInfo}
        <div class="panel-card p-3.5 space-y-2.5 text-xs" style="background-color: var(--bg);">
          <div class="flex items-center justify-between gap-2">
            <div class="font-medium">
              Cross-Project Connection Details
              <span class="font-normal ml-1" style="color: var(--muted);">
                ({connInfo.env_key})
              </span>
            </div>
            <div class="flex items-center gap-1.5">
              {#if connInfo.connection_url}
                <button
                  type="button"
                  class="btn-secondary rounded-md px-2 py-0.5 text-[11px]"
                  onclick={() => (showRawUrl = !showRawUrl)}
                >
                  {showRawUrl ? 'Mask' : 'Reveal'}
                </button>
              {/if}
              <button
                type="button"
                class="btn-secondary rounded-md px-2 py-0.5 text-[11px]"
                onclick={() => (connInfo = null)}
              >
                Close
              </button>
            </div>
          </div>

          {#if connInfo.connection_url}
            <div class="space-y-1">
              <div class="text-[11px]" style="color: var(--muted);">
                Internal Connection String (for other projects on <code>rustops-shared</code>):
              </div>
              <div class="flex items-center gap-2">
                <code
                  class="flex-1 rounded border px-2.5 py-1.5 text-[11px] mono-tabular overflow-x-auto select-all"
                  style="background-color: var(--surface); color: var(--text);"
                >
                  {showRawUrl
                    ? connInfo.connection_url
                    : '••••••••••••••••••••••••••••••••••••••••'}
                </code>
                <button
                  type="button"
                  class="btn-secondary rounded-md px-2.5 py-1.5 text-[11px] shrink-0"
                  onclick={() => copyDbField('url', connInfo!.connection_url!)}
                >
                  {copiedField === 'url' ? 'Copied' : 'Copy'}
                </button>
              </div>
            </div>
          {:else}
            <p class="text-[11px]" style="color: var(--muted);">
              No <code>{connInfo.env_key}</code> secret stored yet. Run the Database Wizard or deploy
              once to provision.
            </p>
          {/if}

          <div class="flex flex-wrap items-center justify-between gap-2 pt-1 border-t">
            <div class="text-[11px] min-w-0" style="color: var(--muted);">
              App Stack reference:
              <code class="mono-tabular" style="color: var(--text);">{connInfo.stack_reference}</code>
            </div>
            <button
              type="button"
              class="btn-secondary rounded-md px-2 py-0.5 text-[11px] shrink-0"
              onclick={() => copyDbField('ref', connInfo!.stack_reference)}
            >
              {copiedField === 'ref' ? 'Copied' : 'Copy Ref'}
            </button>
          </div>

          {#if connInfo.shared_network_required}
            <p class="text-[11px]" style="color: var(--muted);">
              Any consumer project connecting to <code>{connInfo.internal_host}</code> must enable
              <code>shared_network = true</code> (DB ports are never exposed to the public internet).
            </p>
          {/if}
        </div>
      {/if}

      {#if showUploadPanel}
        <form
          class="panel-card p-4 space-y-3 text-xs"
          style="background-color: var(--bg);"
          onsubmit={handleFileUpload}
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div>
              <div class="font-medium">Upload &amp; Set Database File</div>
              <p class="text-[11px] mt-0.5" style="color: var(--muted);">
                Upload an existing <code>.db/.sqlite</code> file into this project's persistent SQLite
                volume, or restore a PostgreSQL <code>.dump/.sql</code> backup directly.
              </p>
            </div>
            <div class="inline-flex rounded-lg border p-0.5" style="background-color: var(--surface);">
              <button
                type="button"
                class="rounded-md px-2.5 py-1 text-[11px] font-medium"
                style={uploadKind === 'sqlite'
                  ? 'background-color: var(--accent); color: #fff;'
                  : 'color: var(--muted);'}
                onclick={() => {
                  uploadKind = 'sqlite';
                  uploadFile = null;
                }}
              >
                SQLite (.db)
              </button>
              <button
                type="button"
                class="rounded-md px-2.5 py-1 text-[11px] font-medium"
                style={uploadKind === 'postgres'
                  ? 'background-color: var(--accent); color: #fff;'
                  : 'color: var(--muted);'}
                onclick={() => {
                  uploadKind = 'postgres';
                  uploadFile = null;
                }}
              >
                PostgreSQL (.dump / .sql)
              </button>
            </div>
          </div>

          {#if uploadKind === 'sqlite'}
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
              <label class="block space-y-1">
                <span class="text-[11px]" style="color: var(--muted);">Container SQLite Path</span>
                <input
                  type="text"
                  class="field-input mono-tabular !py-1.5 text-xs"
                  bind:value={uploadSqlitePath}
                  placeholder="/data/app.db"
                />
              </label>
              <label class="block space-y-1">
                <span class="text-[11px]" style="color: var(--muted);">URL Format</span>
                <select
                  class="field-input !py-1.5 text-xs"
                  bind:value={uploadSqliteFormat}
                >
                  <option value="file">Prisma / Drizzle (file:/data/app.db)</option>
                  <option value="sqlite">Rust SQLx / Go (sqlite:///data/app.db)</option>
                  <option value="sqlalchemy">Python / SQLAlchemy (sqlite:////data/app.db)</option>
                  <option value="raw">Raw Path (/data/app.db)</option>
                </select>
              </label>
            </div>
          {:else}
            <label class="block space-y-1 max-w-xs">
              <span class="text-[11px]" style="color: var(--muted);">Target PostgreSQL Server</span>
              <select
                class="field-input !py-1.5 text-xs"
                bind:value={uploadPgTargetMode}
              >
                <option value="shared_postgres">Shared PostgreSQL (rustops-postgres)</option>
                <option value="dedicated_postgres">
                  Dedicated PostgreSQL (rustops-pg-{project.slug.replace(/_/g, '-')})
                </option>
              </select>
            </label>
          {/if}

          <div class="flex flex-col sm:flex-row sm:items-center gap-3">
            <input
              type="file"
              accept={uploadKind === 'sqlite' ? '.db,.sqlite,.sqlite3' : '.dump,.sql'}
              class="text-xs flex-1"
              onchange={(ev) => {
                const input = ev.currentTarget as HTMLInputElement;
                uploadFile = input.files?.[0] ?? null;
              }}
            />
            <button
              type="submit"
              class="btn-primary rounded-lg px-3.5 py-1.5 text-xs font-medium disabled:opacity-60 shrink-0"
              disabled={!uploadFile || uploadingFile}
            >
              {uploadingFile
                ? 'Uploading & Installing…'
                : uploadKind === 'sqlite'
                  ? 'Upload & Set SQLite'
                  : 'Upload & Restore Postgres'}
            </button>
          </div>
        </form>
      {/if}
    </div>
  </section>

  <!-- PostgreSQL Migration Dialog -->
  <dialog
    bind:this={migrateDialogEl}
    class="ro-modal"
    aria-labelledby="migrate-db-title"
    onclose={() => {
      if (migrateDialogEl) migrateDialogEl.returnValue = '';
    }}
  >
    <form method="POST" autocomplete="off" onsubmit={submitMigrateDatabase} class="p-5 space-y-4 overflow-y-auto">
      <div class="space-y-1">
        <h1 id="migrate-db-title" class="text-base font-semibold">
          Migrate PostgreSQL Data ({project.slug})
        </h1>
        <p class="text-xs leading-relaxed" style="color: var(--muted);">
          Runs a durable background job: <code>pg_dump -Fc</code> → provision target →
          <code>pg_restore</code> with role ownership → update <code>DATABASE_URL</code>. Your
          source database stays intact until you manually drop it.
        </p>
      </div>

      <div class="space-y-3 text-xs">
        <div class="rounded-lg border px-3 py-2" style="background-color: var(--bg);">
          <span style="color: var(--muted);">Current mode:</span>
          <strong class="ml-1 mono-tabular">{project.db_mode}</strong>
        </div>

        <label class="block space-y-1">
          <span class="text-[11px] font-medium" style="color: var(--muted);">Target Server</span>
          <select
            class="field-input"
            bind:value={migrateTargetMode}
          >
            {#if project.db_mode !== 'shared_postgres'}
              <option value="shared_postgres">Shared PostgreSQL (rustops-postgres)</option>
            {/if}
            {#if project.db_mode !== 'dedicated_postgres'}
              <option value="dedicated_postgres">
                Dedicated PostgreSQL (rustops-pg-{project.slug.replace(/_/g, '-')})
              </option>
            {/if}
            <option value="external">External PostgreSQL URL</option>
          </select>
        </label>

        {#if migrateTargetMode === 'external'}
          <label class="block space-y-1">
            <span class="text-[11px] font-medium" style="color: var(--muted);">
              Target External PostgreSQL URL
            </span>
            <input
              type="password"
              autocomplete="new-password"
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
              data-1p-ignore
              data-lpignore="true"
              class="field-input mono-tabular"
              bind:value={migrateExternalUrl}
              placeholder="postgres://user:pass@host:5432/dbname"
              required
            />
          </label>
        {/if}

        <label class="flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={migrateStopApp} />
          <span>Stop app container briefly during dump/restore (prevents lost writes)</span>
        </label>

        <label class="flex items-center gap-2 cursor-pointer">
          <input type="checkbox" bind:checked={migrateRedeployAfter} />
          <span>Redeploy project automatically after updating <code>DATABASE_URL</code></span>
        </label>
      </div>

      <div class="flex items-center justify-end gap-2 pt-2 border-t">
        <button
          bind:this={migrateCancelBtnEl}
          type="button"
          class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
          disabled={migratingDb}
          onclick={closeMigrateDialog}
        >
          Cancel
        </button>
        <button
          type="submit"
          class="btn-primary rounded-lg px-3.5 py-2 text-xs font-medium disabled:opacity-60"
          disabled={migratingDb}
        >
          {migratingDb ? 'Queuing Migration…' : 'Start Migration Job'}
        </button>
      </div>
    </form>
  </dialog>

  <!-- Multi-Part Stack Builder (Docker Compose-like) -->
  <form class="panel-card p-5 space-y-4" onsubmit={handleSaveStack}>
    <div class="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-3">
      <div>
        <h2 class="text-sm font-semibold">
          Multi-Part Stack Builder <span class="text-xs font-normal" style="color: var(--muted);">(Docker Compose-like)</span>
        </h2>
        <p class="text-xs mt-0.5" style="color: var(--muted);">
          Split one project into multiple services (e.g. <code>api</code> + <code>worker</code> +
          <code>web</code> + <code>redis</code>) with shared <code>.env</code>, named volumes, and
          <code>depends_on</code>.
        </p>
      </div>
      <div class="flex items-center gap-1.5 flex-wrap max-w-full min-w-0">
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium"
          onclick={() => addPreset('api')}
        >
          + API
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium"
          onclick={() => addPreset('worker')}
        >
          + Worker
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium"
          onclick={() => addPreset('web')}
        >
          + Web
        </button>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1.5 text-xs font-medium"
          onclick={() => addPreset('redis')}
        >
          + Redis
        </button>
      </div>
    </div>

    {#if stackFeedback}
      <div
        role="status"
        aria-live="polite"
        class="rounded-lg border px-3.5 py-2.5 text-xs wrap-anywhere"
        style={stackFeedback.kind === 'ok'
          ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
          : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
      >
        {stackFeedback.text}
      </div>
    {/if}

    {#if parts.length === 0}
      <div class="rounded-lg border border-dashed p-6 text-center space-y-1.5">
        <p class="text-xs font-medium">Single-service mode (or using repository compose.yml)</p>
        <p class="text-xs max-w-lg mx-auto" style="color: var(--muted);">
          Click <strong>+ API</strong>, <strong>+ Worker</strong>, <strong>+ Web</strong>, or
          <strong>+ Redis</strong> above to visually compose a multi-part stack — RustOps generates a
          security-validated <code>docker-compose.rustops.yml</code> on deploy automatically.
        </p>
      </div>
    {:else}
      <div class="space-y-3">
        {#each parts as part (part.uid)}
          {@const siblingNames = parts
            .filter((other) => other.uid !== part.uid && other.name.trim().length > 0)
            .map((other) => other.name.trim())}
          <div class="panel-card p-4 space-y-3" style="background-color: var(--bg);">
            <div class="flex flex-wrap items-center justify-between gap-2 pb-2 border-b">
              <div class="flex items-center gap-2">
                <input
                  type="text"
                  aria-label="Part name"
                  bind:value={part.name}
                  autocorrect="off"
                  autocapitalize="none"
                  spellcheck="false"
                  placeholder="api"
                  class="field-input mono-tabular !w-36 !py-1"
                />
                <button
                  type="button"
                  class="rounded-full border px-2.5 py-0.5 text-[11px] font-medium"
                  style={part.primary
                    ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--text);'
                    : 'color: var(--muted);'}
                  onclick={() => setPrimary(part.uid)}
                >
                  {part.primary ? 'Primary (DNS alias)' : 'Set as primary'}
                </button>
              </div>
              <button
                type="button"
                class="btn-secondary rounded-md px-2.5 py-1 text-[11px]"
                style="color: var(--err);"
                onclick={() => removePart(part.uid)}
              >
                Remove
              </button>
            </div>

            <div class="grid grid-cols-1 md:grid-cols-4 gap-3 text-xs">
              <div>
                <span class="block text-[11px] mb-1" style="color: var(--muted);">Source</span>
                <div class="flex rounded-lg border overflow-hidden">
                  <button
                    type="button"
                    class="flex-1 py-1.5 text-xs font-medium"
                    style={part.sourceType === 'build'
                      ? 'background-color: var(--accent-soft); color: var(--text);'
                      : 'color: var(--muted);'}
                    onclick={() => (part.sourceType = 'build')}
                  >
                    Repo Build
                  </button>
                  <button
                    type="button"
                    class="flex-1 py-1.5 text-xs font-medium border-l"
                    style={part.sourceType === 'image'
                      ? 'background-color: var(--accent-soft); color: var(--text);'
                      : 'color: var(--muted);'}
                    onclick={() => (part.sourceType = 'image')}
                  >
                    Image
                  </button>
                </div>
              </div>

              {#if part.sourceType === 'build'}
                <div>
                  <label class="block text-[11px] mb-1" style="color: var(--muted);">
                    Build Context
                    <input
                      type="text"
                      bind:value={part.context}
                      placeholder="."
                      class="field-input mono-tabular mt-1"
                    />
                  </label>
                </div>
                <div>
                  <label class="block text-[11px] mb-1" style="color: var(--muted);">
                    Dockerfile
                    <input
                      type="text"
                      bind:value={part.dockerfile}
                      placeholder="Dockerfile"
                      class="field-input mono-tabular mt-1"
                    />
                  </label>
                </div>
              {:else}
                <div class="md:col-span-2">
                  <label class="block text-[11px] mb-1" style="color: var(--muted);">
                    Docker Image
                    <input
                      type="text"
                      bind:value={part.image}
                      placeholder="redis:7-alpine"
                      class="field-input mono-tabular mt-1"
                    />
                  </label>
                </div>
              {/if}

              <div class="grid grid-cols-2 gap-2">
                <label class="block text-[11px]" style="color: var(--muted);">
                  Host Port
                  <input
                    type="text"
                    inputmode="numeric"
                    bind:value={part.port}
                    placeholder="—"
                    class="field-input mono-tabular mt-1"
                  />
                </label>
                <label class="block text-[11px]" style="color: var(--muted);">
                  Container
                  <input
                    type="text"
                    inputmode="numeric"
                    bind:value={part.container_port}
                    placeholder={part.port || '—'}
                    class="field-input mono-tabular mt-1"
                  />
                </label>
              </div>
            </div>

            <div class="grid grid-cols-1 md:grid-cols-2 gap-3 text-xs">
              <label class="block text-[11px]" style="color: var(--muted);">
                Custom Command (optional, space-separated)
                <input
                  type="text"
                  bind:value={part.commandText}
                  placeholder="e.g. node dist/worker.js"
                  class="field-input mono-tabular mt-1"
                />
              </label>
              <label class="block text-[11px]" style="color: var(--muted);">
                Named Volumes (optional, one per line: <code>vol:/path</code>)
                <textarea
                  rows="1"
                  bind:value={part.volumesText}
                  placeholder="uploads:/data/uploads"
                  class="field-input mono-tabular mt-1"
                ></textarea>
              </label>
            </div>

            {#if siblingNames.length > 0}
              <div class="flex items-center gap-2 flex-wrap text-[11px]">
                <span style="color: var(--muted);">depends_on:</span>
                {#each siblingNames as sib (sib)}
                  <label class="inline-flex items-center gap-1.5 rounded-md border px-2 py-0.5 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={part.depends_on.includes(sib)}
                      onchange={() => toggleDependsOn(part.uid, sib)}
                      class="accent-[var(--accent)]"
                    />
                    <span class="mono-tabular">{sib}</span>
                  </label>
                {/each}
              </div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}

    <div class="flex flex-wrap items-center justify-between gap-2 pt-2 border-t">
      <button
        type="button"
        class="btn-secondary rounded-lg px-3 py-1.5 text-xs font-medium"
        onclick={() => (showPreview = !showPreview)}
        aria-expanded={showPreview}
      >
        {showPreview ? 'Hide rustops.toml Preview' : 'Preview rustops.toml'}
      </button>
      <button
        type="submit"
        class="btn-primary rounded-lg px-4 py-2 text-xs font-medium disabled:opacity-60"
        disabled={savingStack}
      >
        {savingStack ? 'Saving Stack…' : 'Save Multi-Part Stack'}
      </button>
    </div>

    {#if showPreview}
      <div class="space-y-1.5">
        <div class="flex items-center justify-between">
          <span class="text-xs font-medium">Generated <code>[[components]]</code> block</span>
          <button
            type="button"
            class="btn-secondary rounded-md px-2.5 py-1 text-[11px]"
            onclick={copyStackToml}
          >
            {copiedSnippet ? 'Copied' : 'Copy'}
          </button>
        </div>
        <pre
          class="rounded-lg border p-3 text-[11px] mono-tabular overflow-x-auto leading-relaxed"
          style="background-color: var(--bg); color: var(--text);"
        >{stackTomlPreview}</pre>
      </div>
    {/if}
  </form>

  <RedisWizardPanel {project} />
</div>

<DatabaseWizardModal
  open={wizardOpen}
  {project}
  onClose={() => (wizardOpen = false)}
  onApplied={handleWizardApplied}
/>
