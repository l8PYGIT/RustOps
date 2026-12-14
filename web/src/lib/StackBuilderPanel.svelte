<script lang="ts">
  import {
    runProjectMigration,
    updateProject,
    type ApplyDatabaseWizardResponse,
    type ProjectView,
    type RunMigrationResponse,
    type StackComponent,
  } from './api';
  import DatabaseWizardModal from './DatabaseWizardModal.svelte';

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
  </section>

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
</div>

<DatabaseWizardModal
  open={wizardOpen}
  {project}
  onClose={() => (wizardOpen = false)}
  onApplied={handleWizardApplied}
/>
