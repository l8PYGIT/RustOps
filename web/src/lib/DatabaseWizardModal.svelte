<script lang="ts">
  import { tick } from 'svelte';
  import {
    applyProjectDatabaseWizard,
    type ApplyDatabaseWizardResponse,
    type ProjectDbMode,
    type ProjectView,
  } from './api';

  interface Props {
    open: boolean;
    project: ProjectView;
    onClose: () => void;
    onApplied: (res: ApplyDatabaseWizardResponse) => void;
  }

  let { open, project, onClose, onApplied }: Props = $props();

  type WizardStep = 1 | 2 | 3;

  let dialogEl: HTMLDialogElement | undefined = $state();
  let stepHeadingEl: HTMLElement | undefined = $state();

  let step = $state<WizardStep>(1);
  let dbMode = $state<ProjectDbMode>('shared_postgres');
  let envKey = $state('DATABASE_URL');
  let externalUrl = $state('');
  let showExternalUrl = $state(false);
  let sharedNetwork = $state(true);
  let networkAlias = $state('');
  let migrateCommand = $state('');
  let provisionNow = $state(true);

  let submitting = $state(false);
  let errorMsg = $state<string | null>(null);
  let copiedToml = $state(false);

  const MODE_OPTIONS: Array<{
    id: ProjectDbMode;
    title: string;
    badge: string;
    ramHint: string;
    desc: string;
  }> = [
    {
      id: 'shared_postgres',
      title: 'Shared PostgreSQL',
      badge: 'Recommended',
      ramHint: '~15 MiB extra',
      desc: 'Isolated database & user on the single rustops-postgres server (REVOKE ALL FROM PUBLIC). Best for multi-project VPS hosts.',
    },
    {
      id: 'dedicated_postgres',
      title: 'Dedicated PostgreSQL',
      badge: 'Isolated container',
      ramHint: '~64–80 MiB',
      desc: 'Dedicated rustops-pg-<slug> container with its own volume & independent lifecycle. Ideal for heavy or isolated workloads.',
    },
    {
      id: 'external',
      title: 'External Database URL',
      badge: 'BYO DB',
      ramHint: '0 MiB local',
      desc: 'Connect to Supabase, Neon, RDS, or an existing host PostgreSQL/MySQL server. Stored encrypted in project secrets.',
    },
    {
      id: 'none',
      title: 'No Managed Database',
      badge: 'Stateless / SQLite',
      ramHint: '0 MiB',
      desc: 'Skip database provisioning entirely (static apps, APIs without DB, or SQLite on a named Docker volume).',
    },
  ];

  const MIGRATE_PRESETS = [
    { label: 'Prisma', cmd: 'npx prisma migrate deploy' },
    { label: 'Alembic', cmd: 'alembic upgrade head' },
    { label: 'Drizzle', cmd: 'npx drizzle-kit migrate' },
    { label: 'Django', cmd: 'python manage.py migrate --noinput' },
  ];

  let wasOpen = false;

  // Sync dialog open/close with native showModal() and seed form state once per open transition.
  $effect(() => {
    const el = dialogEl;
    const isOpen = open;
    if (!el) return;
    if (isOpen && !wasOpen) {
      wasOpen = true;
      const initialMode: ProjectDbMode =
        project.db_mode === 'auto' ? 'shared_postgres' : project.db_mode;
      step = 1;
      dbMode = initialMode;
      envKey = project.db_env_key || 'DATABASE_URL';
      externalUrl = '';
      showExternalUrl = false;
      sharedNetwork =
        project.shared_network ||
        initialMode === 'shared_postgres' ||
        initialMode === 'dedicated_postgres';
      networkAlias = project.network_alias || project.slug.replace(/_/g, '-');
      migrateCommand = project.migrate_command || '';
      provisionNow = true;
      errorMsg = null;
      copiedToml = false;
      if (!el.open) {
        el.showModal();
      }
    } else if (!isOpen && wasOpen) {
      wasOpen = false;
      if (el.open) {
        el.close();
      }
    }
  });

  // Automatically enable rustops-shared when a managed Postgres mode is chosen.
  $effect(() => {
    if (dbMode === 'shared_postgres' || dbMode === 'dedicated_postgres') {
      sharedNetwork = true;
    }
  });

  async function goToStep(next: WizardStep) {
    errorMsg = null;
    if (next > step && step === 2) {
      const k = envKey.trim();
      if (dbMode !== 'none' && (!k || !/^[A-Z0-9_]+$/.test(k))) {
        errorMsg = 'Environment variable key must be UPPER_SNAKE_CASE (e.g. DATABASE_URL).';
        return;
      }
      if (dbMode === 'external' && !externalUrl.trim()) {
        errorMsg = 'Enter an external connection URL (or switch mode).';
        return;
      }
      const alias = networkAlias.trim().toLowerCase();
      if (sharedNetwork && alias && !/^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(alias)) {
        errorMsg = 'Network alias must be a single lowercase DNS label (a-z, 0-9, hyphens).';
        return;
      }
    }
    step = next;
    await tick();
    stepHeadingEl?.focus();
  }

  function handleDialogClose() {
    if (dialogEl) dialogEl.returnValue = '';
    if (open) onClose();
  }

  let tomlPreview = $derived.by(() => {
    const lines: string[] = [
      'schema_version = 1',
      '',
      '[project]',
      `name = "${project.slug}"`,
      `runtime = "${project.runtime || 'auto'}"`,
    ];
    const cleanAlias = networkAlias.trim().toLowerCase();
    if (project.port || sharedNetwork) {
      lines.push('', '[network]');
      if (project.port) lines.push(`port = ${project.port}`);
      if (sharedNetwork) {
        lines.push('shared_network = true');
        if (cleanAlias) lines.push(`alias = "${cleanAlias}"`);
      }
    }
    if (dbMode === 'shared_postgres' || dbMode === 'dedicated_postgres') {
      const k = envKey.trim() || 'DATABASE_URL';
      lines.push('', '[services.postgres]');
      lines.push('enabled = true');
      lines.push(`mode = "${dbMode === 'dedicated_postgres' ? 'dedicated' : 'shared'}"`);
      if (k !== 'DATABASE_URL') lines.push(`env = "${k}"`);
    }
    if (dbMode !== 'none') {
      const k = envKey.trim() || 'DATABASE_URL';
      lines.push('', '[env]');
      lines.push(`required = ["${k}"]`);
    }
    if (migrateCommand.trim()) {
      lines.push('', '[deployment]');
      lines.push(`migrate_command = "${migrateCommand.trim().replace(/"/g, '\\"')}"`);
    }
    return lines.join('\n');
  });

  async function copyToml() {
    try {
      await navigator.clipboard.writeText(tomlPreview);
      copiedToml = true;
      setTimeout(() => {
        copiedToml = false;
      }, 1800);
    } catch {
      // Clipboard unavailable
    }
  }

  async function handleSubmit(e: SubmitEvent) {
    e.preventDefault();
    if (step < 3) {
      await goToStep((step + 1) as WizardStep);
      return;
    }
    if (submitting) return;
    submitting = true;
    errorMsg = null;

    try {
      const res = await applyProjectDatabaseWizard(project.slug, {
        db_mode: dbMode,
        db_env_key: dbMode === 'none' ? '' : envKey.trim() || 'DATABASE_URL',
        external_url: dbMode === 'external' ? externalUrl.trim() : undefined,
        shared_network: sharedNetwork,
        network_alias: sharedNetwork ? networkAlias.trim().toLowerCase() : '',
        migrate_command: migrateCommand.trim(),
        provision_now:
          provisionNow && (dbMode === 'shared_postgres' || dbMode === 'dedicated_postgres'),
      });
      onApplied(res);
      onClose();
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : 'Failed applying database configuration.';
    } finally {
      submitting = false;
    }
  }
</script>

<dialog
  bind:this={dialogEl}
  class="ro-modal"
  aria-labelledby="db-wizard-title"
  onclose={handleDialogClose}
>
  <form method="POST" onsubmit={handleSubmit} class="flex flex-col flex-1 min-h-0 max-h-full">
    <!-- Header -->
    <header class="px-5 py-4 border-b flex items-start justify-between gap-3 shrink-0">
      <div class="min-w-0">
        <div class="flex items-center gap-2">
          <h1 id="db-wizard-title" class="text-base font-semibold tracking-tight truncate">
            Database &amp; Network Wizard
          </h1>
          <span
            class="rounded-md border px-2 py-0.5 text-[11px] mono-tabular shrink-0"
            style="background-color: var(--surface-elevated); color: var(--muted);"
          >
            {project.slug}
          </span>
        </div>
        <p class="text-xs mt-0.5" style="color: var(--muted);">
          Choose shared or dedicated PostgreSQL, wire internal networking, and configure migrations.
        </p>
      </div>
      <button
        type="button"
        class="btn-secondary rounded-lg px-2.5 py-1 text-xs font-medium shrink-0"
        onclick={onClose}
        aria-label="Close wizard"
      >
        Close
      </button>
    </header>

    <!-- Progress Indicator -->
    <nav aria-label="Wizard progress" class="px-5 py-2.5 border-b shrink-0" style="background-color: var(--bg);">
      <ol class="flex items-center gap-2 text-xs">
        {#each [
          { num: 1 as WizardStep, label: '1. Database Mode' },
          { num: 2 as WizardStep, label: '2. Network & Migrate' },
          { num: 3 as WizardStep, label: '3. Review & Apply' },
        ] as item (item.num)}
          <li
            aria-current={step === item.num ? 'step' : undefined}
            class="flex items-center gap-1.5"
          >
            <button
              type="button"
              onclick={() => goToStep(item.num)}
              disabled={submitting}
              class="rounded-md px-2.5 py-1 text-xs font-medium transition-colors"
              style={step === item.num
                ? 'background-color: var(--accent-soft); color: var(--text); border: 1px solid var(--accent-border);'
                : step > item.num
                  ? 'color: var(--ok); border: 1px solid transparent;'
                  : 'color: var(--muted); border: 1px solid transparent;'}
            >
              {item.label}
            </button>
          </li>
        {/each}
      </ol>
    </nav>

    <!-- Scrollable Step Content -->
    <div class="p-5 overflow-y-auto space-y-4 flex-1 min-h-0">
      {#if errorMsg}
        <div
          role="alert"
          aria-live="assertive"
          class="rounded-lg border px-3.5 py-2.5 text-xs wrap-anywhere"
          style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
        >
          {errorMsg}
        </div>
      {/if}

      {#if step === 1}
        <h2
          bind:this={stepHeadingEl}
          tabindex="-1"
          class="text-sm font-semibold focus:outline-none"
        >
          How should <span class="mono-tabular">{project.name}</span> store its data?
        </h2>

        <fieldset class="space-y-2.5">
          <legend class="visually-hidden">Database mode</legend>
          {#each MODE_OPTIONS as opt (opt.id)}
            <label
              class="choice-card block p-3.5 cursor-pointer"
              data-selected={dbMode === opt.id ? 'true' : 'false'}
            >
              <input
                type="radio"
                name="db_mode"
                value={opt.id}
                checked={dbMode === opt.id}
                onchange={() => (dbMode = opt.id)}
                class="visually-hidden"
              />
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0">
                  <div class="flex items-center gap-2 flex-wrap">
                    <span class="text-sm font-medium">{opt.title}</span>
                    <span
                      class="rounded-full border px-2 py-0.5 text-[10px] font-medium"
                      style={opt.id === 'shared_postgres'
                        ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                        : 'background-color: var(--surface-elevated); color: var(--muted);'}
                    >
                      {opt.badge}
                    </span>
                  </div>
                  <p class="text-xs mt-1 leading-relaxed" style="color: var(--muted);">
                    {opt.desc}
                  </p>
                </div>
                <span
                  class="text-[11px] mono-tabular shrink-0 whitespace-nowrap"
                  style="color: var(--muted);"
                >
                  {opt.ramHint}
                </span>
              </div>
            </label>
          {/each}
        </fieldset>
      {:else if step === 2}
        <h2
          bind:this={stepHeadingEl}
          tabindex="-1"
          class="text-sm font-semibold focus:outline-none"
        >
          Configure connection, internal DNS &amp; migrations
        </h2>

        {#if dbMode !== 'none'}
          <div class="space-y-1.5">
            <label for="wiz-env-key" class="block text-xs font-medium">
              Environment Variable Key
            </label>
            <input
              id="wiz-env-key"
              name="db_env_key"
              type="text"
              bind:value={envKey}
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
              placeholder="DATABASE_URL"
              class="field-input mono-tabular"
            />
            <p class="text-[11px]" style="color: var(--muted);">
              RustOps injects the encrypted connection string into this key inside <code>.env</code>.
            </p>
          </div>
        {/if}

        {#if dbMode === 'external'}
          <div class="space-y-1.5">
            <div class="flex items-center justify-between gap-2">
              <label for="wiz-ext-url" class="block text-xs font-medium">
                External Connection URL <span aria-hidden="true">*</span>
              </label>
              <button
                type="button"
                aria-pressed={showExternalUrl}
                class="text-[11px] underline"
                style="color: var(--muted);"
                onclick={() => (showExternalUrl = !showExternalUrl)}
              >
                {showExternalUrl ? 'Hide URL' : 'Show URL'}
              </button>
            </div>
            <input
              id="wiz-ext-url"
              name="external_url"
              type={showExternalUrl ? 'text' : 'password'}
              bind:value={externalUrl}
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
              autocomplete="off"
              placeholder="postgres://user:password@db.example.com:5432/mydb"
              class="field-input mono-tabular"
            />
          </div>
        {/if}

        <div class="panel-card p-3.5 space-y-3" style="background-color: var(--bg);">
          <div class="flex items-start gap-2.5">
            <input
              id="wiz-shared-net"
              type="checkbox"
              bind:checked={sharedNetwork}
              disabled={dbMode === 'shared_postgres' || dbMode === 'dedicated_postgres'}
              class="mt-0.5 h-4 w-4 accent-[var(--accent)]"
            />
            <div class="min-w-0">
              <label for="wiz-shared-net" class="block text-xs font-medium cursor-pointer">
                Join shared internal Docker network (<code>rustops-shared</code>)
              </label>
              <p class="text-[11px] mt-0.5" style="color: var(--muted);">
                Lets sibling projects call this project privately via DNS (e.g.
                <code>http://{networkAlias || project.slug}:{project.port || 3000}</code>).
              </p>
            </div>
          </div>

          {#if sharedNetwork}
            <div class="space-y-1.5">
              <label for="wiz-alias" class="block text-xs font-medium">
                Internal DNS Alias
              </label>
              <input
                id="wiz-alias"
                name="network_alias"
                type="text"
                bind:value={networkAlias}
                autocorrect="off"
                autocapitalize="none"
                spellcheck="false"
                placeholder={project.slug.replace(/_/g, '-')}
                class="field-input mono-tabular"
              />
            </div>
          {/if}
        </div>

        <div class="space-y-2">
          <label for="wiz-migrate" class="block text-xs font-medium">
            Post-Deploy Migration Command <span style="color: var(--muted);">(optional)</span>
          </label>
          <input
            id="wiz-migrate"
            name="migrate_command"
            type="text"
            bind:value={migrateCommand}
            autocorrect="off"
            autocapitalize="none"
            spellcheck="false"
            placeholder="e.g. npx prisma migrate deploy"
            class="field-input mono-tabular"
          />
          <div class="flex items-center gap-1.5 flex-wrap">
            <span class="text-[11px]" style="color: var(--muted);">Presets:</span>
            {#each MIGRATE_PRESETS as p (p.label)}
              <button
                type="button"
                class="btn-secondary rounded-md px-2 py-0.5 text-[11px]"
                onclick={() => (migrateCommand = p.cmd)}
              >
                {p.label}
              </button>
            {/each}
          </div>
          <p class="text-[11px]" style="color: var(--muted);">
            Runs automatically inside the primary app container right after activation, and can be
            triggered on-demand anytime.
          </p>
        </div>
      {:else}
        <h2
          bind:this={stepHeadingEl}
          tabindex="-1"
          class="text-sm font-semibold focus:outline-none"
        >
          Review &amp; apply configuration
        </h2>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5 text-xs">
          <div class="panel-card p-3" style="background-color: var(--bg);">
            <div class="text-[11px]" style="color: var(--muted);">Database Mode</div>
            <div class="font-medium mt-0.5 mono-tabular">{dbMode}</div>
          </div>
          <div class="panel-card p-3" style="background-color: var(--bg);">
            <div class="text-[11px]" style="color: var(--muted);">Internal Network</div>
            <div class="font-medium mt-0.5 mono-tabular">
              {sharedNetwork ? `rustops-shared (${networkAlias || project.slug})` : 'Isolated'}
            </div>
          </div>
          <div class="panel-card p-3" style="background-color: var(--bg);">
            <div class="text-[11px]" style="color: var(--muted);">Env Variable</div>
            <div class="font-medium mt-0.5 mono-tabular">
              {dbMode === 'none' ? '—' : envKey || 'DATABASE_URL'}
            </div>
          </div>
          <div class="panel-card p-3" style="background-color: var(--bg);">
            <div class="text-[11px]" style="color: var(--muted);">Migration Command</div>
            <div class="font-medium mt-0.5 mono-tabular truncate" title={migrateCommand || 'None'}>
              {migrateCommand.trim() || 'None'}
            </div>
          </div>
        </div>

        {#if dbMode === 'shared_postgres' || dbMode === 'dedicated_postgres'}
          <label class="flex items-start gap-2.5 panel-card p-3 cursor-pointer" style="background-color: var(--bg);">
            <input
              type="checkbox"
              bind:checked={provisionNow}
              class="mt-0.5 h-4 w-4 accent-[var(--accent)]"
            />
            <div class="text-xs">
              <div class="font-medium">Provision PostgreSQL &amp; save secret right now</div>
              <p class="text-[11px] mt-0.5" style="color: var(--muted);">
                Starts {dbMode === 'dedicated_postgres'
                  ? `rustops-pg-${project.slug.replace(/_/g, '-')}`
                  : 'rustops-postgres'}, creates the isolated database &amp; role, and saves encrypted
                <code>{envKey || 'DATABASE_URL'}</code> immediately.
              </p>
            </div>
          </label>
        {/if}

        <div class="space-y-1.5">
          <div class="flex items-center justify-between gap-2">
            <span class="text-xs font-medium">Optional <code>rustops.toml</code> snippet</span>
            <button
              type="button"
              class="btn-secondary rounded-md px-2.5 py-1 text-[11px] font-medium"
              onclick={copyToml}
            >
              {copiedToml ? 'Copied' : 'Copy snippet'}
            </button>
          </div>
          <pre
            class="rounded-lg border p-3 text-[11px] mono-tabular overflow-x-auto leading-relaxed"
            style="background-color: var(--bg); color: var(--text);"
          >{tomlPreview}</pre>
        </div>
      {/if}
    </div>

    <!-- Footer Actions -->
    <footer class="px-5 py-3.5 border-t flex items-center justify-between gap-2 shrink-0">
      <div>
        {#if step > 1}
          <button
            type="button"
            class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
            disabled={submitting}
            onclick={() => goToStep((step - 1) as WizardStep)}
          >
            Back
          </button>
        {/if}
      </div>
      <div class="flex items-center gap-2">
        <button
          type="button"
          class="btn-secondary rounded-lg px-3.5 py-2 text-xs font-medium"
          disabled={submitting}
          onclick={onClose}
        >
          Cancel
        </button>
        <button
          type="submit"
          class="btn-primary rounded-lg px-4 py-2 text-xs font-medium disabled:opacity-60"
          disabled={submitting}
        >
          {#if submitting}
            Provisioning…
          {:else if step < 3}
            Next
          {:else if provisionNow && (dbMode === 'shared_postgres' || dbMode === 'dedicated_postgres')}
            Provision &amp; Save
          {:else}
            Save Configuration
          {/if}
        </button>
      </div>
    </footer>
  </form>
</dialog>
