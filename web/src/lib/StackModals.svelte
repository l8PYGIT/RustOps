<script lang="ts">
  import {
    bulkSetStackSecrets,
    createStack,
    getStackDotenv,
    setStackMembers,
    updateStack,
    type ProjectView,
    type StackMemberAssignment,
    type StackNetworkMode,
    type StackOverviewView,
  } from './api';

  export type StackModalMode =
    | { kind: 'create' }
    | { kind: 'edit'; overview: StackOverviewView }
    | { kind: 'members'; overview: StackOverviewView }
    | { kind: 'env'; overview: StackOverviewView };

  interface Props {
    mode: StackModalMode | null;
    allProjects: ProjectView[];
    onClose: () => void;
    onSaved: (message: string) => void;
  }

  let { mode, allProjects, onClose, onSaved }: Props = $props();

  let dialogEl = $state<HTMLDialogElement | null>(null);
  let saving = $state(false);
  let errorText = $state<string | null>(null);

  // Create / Edit state
  let name = $state('');
  let slug = $state('');
  let slugTouched = $state(false);
  let description = $state('');
  let networkMode = $state<StackNetworkMode>('isolated');

  // Members state (used in both create & members modes)
  interface EditableMember {
    project_id: string;
    slug: string;
    name: string;
    alias: string;
    selected: boolean;
    deploy_order: number;
    other_stack_id: string | null;
  }
  let editableMembers = $state<EditableMember[]>([]);

  // Shared Env state
  let loadingEnv = $state(false);
  let envText = $state('');
  let envReplaceAll = $state(true);

  let envLineCount = $derived(
    envText
      .split('\n')
      .map((l) => l.trim())
      .filter((l) => l.length > 0 && !l.startsWith('#') && l.includes('=')).length,
  );

  function slugify(raw: string): string {
    return raw
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .slice(0, 40);
  }

  $effect(() => {
    if (!mode) {
      if (dialogEl?.open) dialogEl.close();
      return;
    }

    errorText = null;
    saving = false;

    if (mode.kind === 'create') {
      name = '';
      slug = '';
      slugTouched = false;
      description = '';
      networkMode = 'isolated';
      editableMembers = allProjects.map((p, idx) => ({
        project_id: p.id,
        slug: p.slug,
        name: p.name,
        alias: (p.network_alias ?? p.slug.replace(/_/g, '-')).toLowerCase(),
        selected: false,
        deploy_order: (idx + 1) * 10,
        other_stack_id: p.stack_id,
      }));
    } else if (mode.kind === 'edit') {
      name = mode.overview.stack.name;
      slug = mode.overview.stack.slug;
      slugTouched = true;
      description = mode.overview.stack.description ?? '';
      networkMode = mode.overview.stack.network_mode;
    } else if (mode.kind === 'members') {
      const currentOrder = new Map(
        mode.overview.members.map((m) => [m.project.id, m.project.deploy_order]),
      );
      const list = allProjects.map((p) => {
        const inThis = currentOrder.has(p.id);
        return {
          project_id: p.id,
          slug: p.slug,
          name: p.name,
          alias: (p.network_alias ?? p.slug.replace(/_/g, '-')).toLowerCase(),
          selected: inThis,
          deploy_order: currentOrder.get(p.id) ?? 100,
          other_stack_id: inThis ? null : p.stack_id,
        };
      });
      list.sort((a, b) => {
        if (a.selected !== b.selected) return a.selected ? -1 : 1;
        if (a.deploy_order !== b.deploy_order) return a.deploy_order - b.deploy_order;
        return a.slug.localeCompare(b.slug);
      });
      editableMembers = list;
    } else if (mode.kind === 'env') {
      envText = '';
      envReplaceAll = true;
      void loadSharedEnv(mode.overview.stack.slug);
    }

    if (dialogEl && !dialogEl.open) {
      dialogEl.showModal();
    }
  });

  async function loadSharedEnv(stackSlug: string) {
    loadingEnv = true;
    errorText = null;
    try {
      const res = await getStackDotenv(stackSlug);
      envText = res.dotenv;
    } catch (err) {
      errorText = err instanceof Error ? err.message : 'Failed loading stack shared .env';
    } finally {
      loadingEnv = false;
    }
  }

  function nudgeOrder(idx: number, delta: number) {
    const next = [...editableMembers];
    const current = next[idx];
    if (!current) return;
    current.deploy_order = Math.max(1, Math.min(9999, current.deploy_order + delta));
    editableMembers = next;
  }

  function collectSelectedMembers(): StackMemberAssignment[] {
    return editableMembers
      .filter((m) => m.selected)
      .map((m) => ({
        project_id: m.project_id,
        deploy_order: Math.max(1, Math.min(9999, Number(m.deploy_order) || 100)),
      }));
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    if (!mode || saving) return;
    saving = true;
    errorText = null;

    try {
      if (mode.kind === 'create') {
        const finalSlug = (slug || slugify(name)).trim();
        await createStack({
          slug: finalSlug,
          name: name.trim(),
          description: description.trim() || undefined,
          network_mode: networkMode,
          members: collectSelectedMembers(),
        });
        onSaved(`Stack "${name.trim()}" created.`);
        onClose();
      } else if (mode.kind === 'edit') {
        await updateStack(mode.overview.stack.slug, {
          name: name.trim(),
          description: description.trim(),
          clear_description: description.trim().length === 0,
          network_mode: networkMode,
        });
        onSaved(`Stack "${name.trim()}" updated.`);
        onClose();
      } else if (mode.kind === 'members') {
        const selected = collectSelectedMembers();
        await setStackMembers(mode.overview.stack.slug, selected);
        onSaved(`Updated members (${selected.length}) for "${mode.overview.stack.name}".`);
        onClose();
      } else if (mode.kind === 'env') {
        const res = await bulkSetStackSecrets(
          mode.overview.stack.slug,
          envText,
          envReplaceAll,
        );
        envText = '';
        onSaved(
          `Saved ${res.imported} shared variable(s) for "${mode.overview.stack.name}". Redeploy affected members to apply.`,
        );
        onClose();
      }
    } catch (err) {
      errorText = err instanceof Error ? err.message : 'Operation failed.';
    } finally {
      saving = false;
    }
  }
</script>

<dialog
  bind:this={dialogEl}
  class="ro-modal"
  aria-labelledby="stack-modal-heading"
  oncancel={(e) => {
    e.preventDefault();
    if (!saving) onClose();
  }}
>
  {#if mode}
    <form class="flex flex-col max-h-[88dvh]" onsubmit={handleSubmit}>
      <header class="px-5 py-4 border-b flex items-center justify-between gap-3">
        <h1 id="stack-modal-heading" class="text-base font-semibold">
          {#if mode.kind === 'create'}
            New App Stack
          {:else if mode.kind === 'edit'}
            Edit Stack: {mode.overview.stack.name}
          {:else if mode.kind === 'members'}
            Members &amp; Deploy Order: {mode.overview.stack.name}
          {:else}
            Stack Shared Env: {mode.overview.stack.name}
          {/if}
        </h1>
        <button
          type="button"
          class="btn-secondary rounded-md px-2.5 py-1 text-xs font-medium"
          onclick={onClose}
          disabled={saving}
        >
          Close
        </button>
      </header>

      <div class="p-5 overflow-y-auto space-y-4 flex-1">
        {#if errorText}
          <div
            role="alert"
            class="rounded-md border px-3.5 py-2.5 text-xs wrap-anywhere"
            style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
          >
            {errorText}
          </div>
        {/if}

        {#if mode.kind === 'create' || mode.kind === 'edit'}
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <div>
              <label for="stack-name" class="block text-xs font-medium mb-1" style="color: var(--muted);">
                Stack Name
              </label>
              <!-- svelte-ignore a11y_autofocus -->
              <input
                id="stack-name"
                type="text"
                required
                autofocus
                placeholder="Shop Production"
                value={name}
                oninput={(e) => {
                  name = (e.currentTarget as HTMLInputElement).value;
                  if (mode.kind === 'create' && !slugTouched) {
                    slug = slugify(name);
                  }
                }}
                class="field-input"
              />
            </div>
            <div>
              <label for="stack-slug" class="block text-xs font-medium mb-1" style="color: var(--muted);">
                Stack Slug {mode.kind === 'edit' ? '(immutable)' : '(network suffix)'}
              </label>
              <input
                id="stack-slug"
                type="text"
                required
                disabled={mode.kind === 'edit'}
                placeholder="shop-prod"
                value={slug}
                oninput={(e) => {
                  slugTouched = true;
                  slug = (e.currentTarget as HTMLInputElement).value.toLowerCase();
                }}
                class="field-input mono-tabular disabled:opacity-60"
              />
            </div>
          </div>

          <div>
            <label for="stack-desc" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Description (optional)
            </label>
            <input
              id="stack-desc"
              type="text"
              placeholder="Backend API + Telegram Bot + Web storefront"
              bind:value={description}
              class="field-input"
            />
          </div>

          <fieldset class="space-y-2">
            <legend class="text-xs font-medium" style="color: var(--muted);">
              Docker Network Isolation
            </legend>
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <label
                class="choice-card p-3 cursor-pointer flex items-start gap-2.5"
                data-selected={networkMode === 'isolated'}
              >
                <input
                  type="radio"
                  name="stack-net-mode"
                  value="isolated"
                  checked={networkMode === 'isolated'}
                  onchange={() => (networkMode = 'isolated')}
                  class="mt-0.5"
                />
                <span class="min-w-0 space-y-0.5">
                  <span class="block text-xs font-semibold">Isolated per-stack bridge (Recommended)</span>
                  <span class="block text-[11px] mono-tabular wrap-anywhere" style="color: var(--muted);">
                    rustops-stack-{slug || 'my-stack'} — private DNS aliases scoped strictly to this stack.
                  </span>
                </span>
              </label>
              <label
                class="choice-card p-3 cursor-pointer flex items-start gap-2.5"
                data-selected={networkMode === 'shared'}
              >
                <input
                  type="radio"
                  name="stack-net-mode"
                  value="shared"
                  checked={networkMode === 'shared'}
                  onchange={() => (networkMode = 'shared')}
                  class="mt-0.5"
                />
                <span class="min-w-0 space-y-0.5">
                  <span class="block text-xs font-semibold">Global shared network</span>
                  <span class="block text-[11px] mono-tabular" style="color: var(--muted);">
                    rustops-shared — reachable by standalone projects outside this stack.
                  </span>
                </span>
              </label>
            </div>
          </fieldset>
        {/if}

        {#if mode.kind === 'create' || mode.kind === 'members'}
          <div class="space-y-2">
            <div class="flex items-center justify-between gap-2">
              <span class="text-xs font-medium" style="color: var(--muted);">
                Member Projects &amp; Deploy Order (lower deploys first; Stop runs in reverse)
              </span>
            </div>
            {#if editableMembers.length === 0}
              <p class="text-xs rounded-md border p-3" style="color: var(--muted); background-color: var(--bg);">
                No projects exist yet. Create projects first, then assign them here.
              </p>
            {:else}
              <div class="rounded-md border divide-y" style="background-color: var(--bg);">
                {#each editableMembers as m, idx (m.project_id)}
                  <div class="px-3 py-2.5 flex flex-wrap items-center justify-between gap-2">
                    <label class="flex items-center gap-2.5 min-w-0 flex-1 cursor-pointer">
                      <input type="checkbox" bind:checked={m.selected} />
                      <span class="min-w-0">
                        <span class="block text-xs font-medium truncate">{m.name}</span>
                        <span class="block text-[11px] mono-tabular" style="color: var(--muted);">
                          {m.slug} · alias: {m.alias}
                          {#if m.other_stack_id}
                            · (currently in another stack)
                          {/if}
                        </span>
                      </span>
                    </label>
                    {#if m.selected}
                      <div class="flex items-center gap-1 shrink-0">
                        <span class="text-[11px]" style="color: var(--muted);">Order</span>
                        <button
                          type="button"
                          class="btn-secondary rounded px-2 py-0.5 text-xs mono-tabular"
                          onclick={() => nudgeOrder(idx, -1)}
                          aria-label={`Decrease order for ${m.slug}`}
                        >
                          −
                        </button>
                        <input
                          type="number"
                          min="1"
                          max="9999"
                          bind:value={m.deploy_order}
                          class="w-16 rounded border px-2 py-0.5 text-xs mono-tabular text-center"
                          style="background-color: var(--surface); color: var(--text);"
                          aria-label={`Deploy order for ${m.slug}`}
                        />
                        <button
                          type="button"
                          class="btn-secondary rounded px-2 py-0.5 text-xs mono-tabular"
                          onclick={() => nudgeOrder(idx, 1)}
                          aria-label={`Increase order for ${m.slug}`}
                        >
                          +
                        </button>
                      </div>
                    {/if}
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        {/if}

        {#if mode.kind === 'env'}
          <div class="space-y-3">
            <p class="text-xs leading-relaxed" style="color: var(--muted);">
              Variables saved here are encrypted with XChaCha20-Poly1305 and inherited by every project in
              <strong>{mode.overview.stack.name}</strong> (project-specific secrets always take precedence).
              Projects can also reference them explicitly via <code class="mono-tabular">{'${{shared.KEY}}'}</code>.
            </p>
            {#if loadingEnv}
              <div class="h-40 rounded-md animate-pulse" style="background-color: var(--surface-elevated);"></div>
            {:else}
              <textarea
                rows="9"
                spellcheck="false"
                placeholder={'JWT_SECRET=...\nINTERNAL_API_KEY=...\nLOG_LEVEL=info'}
                bind:value={envText}
                class="w-full rounded-md border px-3 py-2.5 text-base sm:text-xs mono-tabular leading-relaxed"
                style="background-color: var(--bg); color: var(--text);"
              ></textarea>
              <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
                <label class="inline-flex items-center gap-2 cursor-pointer">
                  <input type="checkbox" bind:checked={envReplaceAll} />
                  <span>Replace all (delete keys removed from editor)</span>
                </label>
                <span class="mono-tabular" style="color: var(--muted);">
                  {envLineCount} variable{envLineCount === 1 ? '' : 's'}
                </span>
              </div>
            {/if}
          </div>
        {/if}
      </div>

      <footer class="px-5 py-3.5 border-t flex items-center justify-end gap-2">
        <button
          type="button"
          class="btn-secondary rounded-md px-3.5 py-2 text-xs font-medium"
          onclick={onClose}
          disabled={saving}
        >
          Cancel
        </button>
        <button
          type="submit"
          class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
          disabled={saving || loadingEnv}
        >
          {#if saving}
            Saving…
          {:else if mode.kind === 'create'}
            Create Stack
          {:else if mode.kind === 'edit'}
            Save Changes
          {:else if mode.kind === 'members'}
            Save Members
          {:else}
            Encrypt &amp; Save Shared Env
          {/if}
        </button>
      </footer>
    </form>
  {/if}
</dialog>
