<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    createCredential,
    deleteCredential,
    formatTimestamp,
    isAbortError,
    listCredentials,
    updateCredential,
    type CredentialView,
  } from '../lib/api';

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  let viewState = $state<ViewState>('loading');
  let credentials = $state<CredentialView[]>([]);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  let showAddForm = $state(false);
  let saving = $state(false);
  let name = $state('');
  let provider = $state<'github' | 'gitlab' | 'gitea' | 'generic'>('github');
  let username = $state('');
  let secret = $state('');

  let rotatingId = $state<string | null>(null);
  let rotateSecret = $state('');
  let rotateSaving = $state(false);
  let confirmingDeleteId = $state<string | null>(null);
  let deletingId = $state<string | null>(null);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  function usernamePlaceholder(p: string): string {
    if (p === 'github') return 'Default: x-access-token';
    if (p === 'gitlab') return 'Default: oauth2';
    return 'Default: git';
  }

  async function loadCredentials(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const res = await listCredentials(controller.signal);
      if (seq !== loadSeq) return;
      credentials = res.credentials;
      viewState = res.credentials.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load credentials.';
      viewState = 'error';
    }
  }

  async function handleCreate(event: SubmitEvent) {
    event.preventDefault();
    if (saving) return;
    saving = true;
    feedback = null;

    try {
      const res = await createCredential({
        name: name.trim(),
        provider,
        username: username.trim() || undefined,
        secret: secret.trim(),
      });
      feedback = {
        kind: 'ok',
        text: `Saved encrypted credential '${res.credential.name}'. You can now select it on any project.`,
      };
      name = '';
      username = '';
      secret = '';
      showAddForm = false;
      await loadCredentials(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to save credential.',
      };
    } finally {
      saving = false;
    }
  }

  async function handleRotate(id: string) {
    if (!rotateSecret.trim() || rotateSaving) return;
    rotateSaving = true;
    feedback = null;
    try {
      const res = await updateCredential(id, { secret: rotateSecret.trim() });
      feedback = {
        kind: 'ok',
        text: `Rotated token for '${res.credential.name}'.`,
      };
      rotatingId = null;
      rotateSecret = '';
      await loadCredentials(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to rotate token.',
      };
    } finally {
      rotateSaving = false;
    }
  }

  async function handleDelete(id: string, credName: string) {
    if (deletingId) return;
    deletingId = id;
    feedback = null;
    try {
      await deleteCredential(id);
      feedback = {
        kind: 'ok',
        text: `Deleted credential '${credName}'. Any linked projects were safely detached.`,
      };
      confirmingDeleteId = null;
      await loadCredentials(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to delete credential.',
      };
    } finally {
      deletingId = null;
    }
  }

  onMount(() => {
    void loadCredentials();
    return () => activeController?.abort();
  });
</script>

<section class="space-y-6" aria-labelledby="credentials-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="credentials-heading" class="text-xl font-semibold tracking-tight">Credentials</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Save GitHub, GitLab, or Gitea tokens once (XChaCha20-Poly1305 encrypted) and reuse across projects.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2.5">
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium"
        onclick={() => (showAddForm = !showAddForm)}
      >
        {showAddForm ? 'Close Form' : '+ Add Credential'}
      </button>
      <button
        type="button"
        class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
        onclick={() => loadCredentials()}
      >
        Refresh
      </button>
    </div>
  </header>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-md border px-4 py-3 text-sm"
      style={feedback.kind === 'ok'
        ? 'background-color: var(--ok-bg); border-color: var(--ok-border);'
        : 'background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);'}
    >
      {feedback.text}
    </div>
  {/if}

  {#if showAddForm}
    <form class="panel-card p-5 space-y-4" onsubmit={handleCreate}>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <h2 class="text-sm font-semibold">Add Reusable Git Credential</h2>
        <span class="text-xs" style="color: var(--muted);">
          Recommended for GitHub: Fine-grained PAT with <code>Contents: Read-only</code>.
        </span>
      </div>

      <div class="grid grid-cols-1 md:grid-cols-2 gap-3.5">
        <div>
          <label for="cred-name" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Label / Account Name
          </label>
          <input
            id="cred-name"
            type="text"
            required
            placeholder="My GitHub Account"
            bind:value={name}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>

        <div>
          <label for="cred-provider" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Provider
          </label>
          <select
            id="cred-provider"
            bind:value={provider}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
            style="background-color: var(--bg); color: var(--text);"
          >
            <option value="github">GitHub</option>
            <option value="gitlab">GitLab</option>
            <option value="gitea">Gitea / Forgejo</option>
            <option value="generic">Generic Git (HTTPS)</option>
          </select>
        </div>

        <div>
          <label for="cred-username" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Git Username (optional)
          </label>
          <input
            id="cred-username"
            type="text"
            placeholder={usernamePlaceholder(provider)}
            bind:value={username}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>

        <div>
          <label for="cred-secret" class="block text-xs font-medium mb-1" style="color: var(--muted);">
            Personal Access Token
          </label>
          <input
            id="cred-secret"
            type="password"
            required
            placeholder="github_pat_... or ghp_..."
            bind:value={secret}
            class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
            style="background-color: var(--bg); color: var(--text);"
          />
        </div>
      </div>

      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
          onclick={() => (showAddForm = false)}
        >
          Cancel
        </button>
        <button
          type="submit"
          class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
          disabled={saving}
        >
          {saving ? 'Encrypting…' : 'Save Credential'}
        </button>
      </div>
    </form>
  {/if}

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
      {#each [1, 2] as row (row)}
        <div class="h-10 rounded" style="background-color: var(--surface-elevated);"></div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load credentials</h2>
      <p class="mt-1 text-sm">{errorMessage}</p>
      <button type="button" class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium" onclick={() => loadCredentials()}>
        Retry
      </button>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center space-y-3">
      <h2 class="text-base font-medium">No saved credentials yet</h2>
      <p class="text-sm max-w-md mx-auto" style="color: var(--muted);">
        Add your GitHub or GitLab Personal Access Token once here, then select it from the dropdown on any private repository project.
      </p>
      <button
        type="button"
        class="btn-primary rounded-md px-4 py-2 text-xs font-medium"
        onclick={() => (showAddForm = true)}
      >
        + Add Credential
      </button>
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Credentials table">
        <table class="w-full text-left border-collapse text-sm">
          <thead>
            <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
              <th class="py-3 px-4 font-medium">Name</th>
              <th class="py-3 px-4 font-medium">Provider</th>
              <th class="py-3 px-4 font-medium">Token</th>
              <th class="py-3 px-4 font-medium">Linked Projects</th>
              <th class="py-3 px-4 font-medium">Updated</th>
              <th class="py-3 px-4 font-medium text-right">Actions</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            {#each credentials as cred (cred.id)}
              <tr class="table-row">
                <td class="py-3 px-4">
                  <div class="text-xs font-medium">{cred.name}</div>
                  {#if cred.username}
                    <div class="mono-tabular text-[11px]" style="color: var(--muted);">{cred.username}</div>
                  {/if}
                </td>
                <td class="py-3 px-4 whitespace-nowrap">
                  <span
                    class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium capitalize"
                    style="background-color: var(--surface-elevated); color: var(--muted);"
                  >
                    {cred.provider}
                  </span>
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  •••••••• (v{cred.key_version})
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">
                  {cred.projects_count}
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTimestamp(cred.updated_at)}
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-right space-x-1.5">
                  <button
                    type="button"
                    class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                    onclick={() => {
                      rotatingId = rotatingId === cred.id ? null : cred.id;
                      rotateSecret = '';
                    }}
                  >
                    {rotatingId === cred.id ? 'Close' : 'Rotate'}
                  </button>
                  {#if confirmingDeleteId === cred.id}
                    <button
                      type="button"
                      class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
                      style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                      onclick={() => handleDelete(cred.id, cred.name)}
                      disabled={deletingId === cred.id}
                    >
                      {deletingId === cred.id ? 'Deleting…' : 'Confirm'}
                    </button>
                    <button
                      type="button"
                      class="btn-secondary rounded px-2 py-1 text-xs font-medium"
                      onclick={() => (confirmingDeleteId = null)}
                    >
                      Cancel
                    </button>
                  {:else}
                    <button
                      type="button"
                      class="btn-secondary rounded px-2.5 py-1 text-xs font-medium"
                      style="color: var(--err);"
                      onclick={() => (confirmingDeleteId = cred.id)}
                    >
                      Delete
                    </button>
                  {/if}
                </td>
              </tr>
              {#if rotatingId === cred.id}
                <tr>
                  <td colspan="6" class="px-4 py-3" style="background-color: var(--bg);">
                    <div class="flex flex-wrap items-center gap-2">
                      <input
                        type="password"
                        aria-label="New token for {cred.name}"
                        placeholder="Paste new Personal Access Token…"
                        bind:value={rotateSecret}
                        class="flex-1 min-w-56 rounded-md border px-3 py-1.5 text-xs mono-tabular"
                        style="background-color: var(--surface); color: var(--text);"
                      />
                      <button
                        type="button"
                        class="btn-primary rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                        onclick={() => handleRotate(cred.id)}
                        disabled={rotateSaving || !rotateSecret.trim()}
                      >
                        {rotateSaving ? 'Updating…' : 'Save New Token'}
                      </button>
                    </div>
                  </td>
                </tr>
              {/if}
            {/each}
          </tbody>
        </table>
      </div>
    </div>
  {/if}
</section>
