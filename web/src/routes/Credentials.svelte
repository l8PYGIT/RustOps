<script lang="ts">
  import { onMount } from 'svelte';
  import ActionMenu, { type ActionMenuItem } from '../lib/ActionMenu.svelte';
  import {
    ApiClientError,
    createCredential,
    createRegistryCredential,
    deleteCredential,
    deleteRegistryCredential,
    formatTimestamp,
    isAbortError,
    listCredentials,
    listRegistryCredentials,
    revealCredential,
    revealRegistryCredential,
    updateCredential,
    updateRegistryCredential,
    type CredentialView,
    type RegistryCredentialView,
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
  let revealedSecrets = $state<Record<string, string>>({});
  let revealingCredIds = $state<Record<string, boolean>>({});

  // Container Registry Credentials state
  let regViewState = $state<ViewState>('loading');
  let registries = $state<RegistryCredentialView[]>([]);
  let regErrorMessage = $state<string | null>(null);
  let showAddRegistryForm = $state(false);
  let savingRegistry = $state(false);
  let regName = $state('');
  let regPreset = $state<'ghcr.io' | 'docker.io' | 'custom'>('ghcr.io');
  let regCustomHost = $state('');
  let regUsername = $state('');
  let regToken = $state('');
  let regIsDefault = $state(false);

  let rotatingRegId = $state<string | null>(null);
  let rotateRegSecret = $state('');
  let rotateRegSaving = $state(false);
  let togglingRegDefaultId = $state<string | null>(null);
  let confirmingDeleteRegId = $state<string | null>(null);
  let deletingRegId = $state<string | null>(null);
  let revealedRegSecrets = $state<Record<string, string>>({});
  let revealingRegIds = $state<Record<string, boolean>>({});

  let copiedKey = $state<string | null>(null);
  let copyTimer: ReturnType<typeof setTimeout> | null = null;

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  function usernamePlaceholder(p: string): string {
    if (p === 'github') return 'Default: x-access-token';
    if (p === 'gitlab') return 'Default: oauth2';
    return 'Default: git';
  }

  function registryTokenPlaceholder(preset: string): string {
    if (preset === 'ghcr.io') return 'ghp_... or github_pat_... (read:packages)';
    if (preset === 'docker.io') return 'dckr_pat_... or Docker Hub password';
    return 'Registry password or access token';
  }

  async function loadCredentials(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      regViewState = 'loading';
      errorMessage = null;
      regErrorMessage = null;
    }

    const [gitRes, regRes] = await Promise.allSettled([
      listCredentials(controller.signal),
      listRegistryCredentials(controller.signal),
    ]);
    if (seq !== loadSeq) return;

    if (gitRes.status === 'fulfilled') {
      credentials = gitRes.value.credentials;
      const validIds = new Set(credentials.map((c) => c.id));
      revealedSecrets = Object.fromEntries(
        Object.entries(revealedSecrets).filter(([id]) => validIds.has(id)),
      );
      viewState = gitRes.value.credentials.length === 0 ? 'empty' : 'synced';
    } else {
      const err = gitRes.reason;
      if (!isAbortError(err) && !(err instanceof ApiClientError && err.status === 401)) {
        errorMessage = err instanceof Error ? err.message : 'Failed to load credentials.';
        viewState = 'error';
      }
    }

    if (regRes.status === 'fulfilled') {
      registries = regRes.value.registry_credentials;
      const validIds = new Set(registries.map((r) => r.id));
      revealedRegSecrets = Object.fromEntries(
        Object.entries(revealedRegSecrets).filter(([id]) => validIds.has(id)),
      );
      regViewState = regRes.value.registry_credentials.length === 0 ? 'empty' : 'synced';
    } else {
      const err = regRes.reason;
      if (!isAbortError(err) && !(err instanceof ApiClientError && err.status === 401)) {
        regErrorMessage = err instanceof Error ? err.message : 'Failed to load registry credentials.';
        regViewState = 'error';
      }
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
      clearRevealedCredential(id);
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
      clearRevealedCredential(id);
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

  async function handleCreateRegistry(event: SubmitEvent) {
    event.preventDefault();
    if (savingRegistry) return;
    const registryHost = regPreset === 'custom' ? regCustomHost.trim() : regPreset;
    if (!registryHost) {
      feedback = { kind: 'err', text: 'Please enter a container registry host (e.g. registry.example.com).' };
      return;
    }
    savingRegistry = true;
    feedback = null;

    try {
      const res = await createRegistryCredential({
        name: regName.trim(),
        registry: registryHost,
        username: regUsername.trim(),
        password_or_token: regToken.trim(),
        is_default: regIsDefault,
      });
      feedback = {
        kind: 'ok',
        text: `Saved encrypted registry credential '${res.registry_credential.name}' (${res.registry_credential.registry}).`,
      };
      regName = '';
      regCustomHost = '';
      regUsername = '';
      regToken = '';
      regIsDefault = false;
      showAddRegistryForm = false;
      await loadCredentials(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to save registry credential.',
      };
    } finally {
      savingRegistry = false;
    }
  }

  async function handleRotateRegistry(id: string) {
    if (!rotateRegSecret.trim() || rotateRegSaving) return;
    rotateRegSaving = true;
    feedback = null;
    try {
      const res = await updateRegistryCredential(id, {
        password_or_token: rotateRegSecret.trim(),
      });
      feedback = {
        kind: 'ok',
        text: `Rotated token for registry '${res.registry_credential.name}'.`,
      };
      rotatingRegId = null;
      rotateRegSecret = '';
      clearRevealedRegistry(id);
      await loadCredentials(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to rotate registry token.',
      };
    } finally {
      rotateRegSaving = false;
    }
  }

  async function handleToggleRegistryDefault(reg: RegistryCredentialView) {
    if (togglingRegDefaultId) return;
    togglingRegDefaultId = reg.id;
    feedback = null;
    try {
      const res = await updateRegistryCredential(reg.id, { is_default: !reg.is_default });
      feedback = {
        kind: 'ok',
        text: res.registry_credential.is_default
          ? `'${reg.name}' is now the global default for ${reg.registry}.`
          : `Removed global default flag from '${reg.name}'.`,
      };
      await loadCredentials(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to update default registry.',
      };
    } finally {
      togglingRegDefaultId = null;
    }
  }

  async function handleDeleteRegistry(id: string, label: string) {
    if (deletingRegId) return;
    deletingRegId = id;
    feedback = null;
    try {
      await deleteRegistryCredential(id);
      feedback = {
        kind: 'ok',
        text: `Deleted registry credential '${label}'. Linked projects were safely detached.`,
      };
      confirmingDeleteRegId = null;
      clearRevealedRegistry(id);
      await loadCredentials(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to delete registry credential.',
      };
    } finally {
      deletingRegId = null;
    }
  }

  function clearRevealedCredential(id: string) {
    if (revealedSecrets[id] === undefined) return;
    const next = { ...revealedSecrets };
    delete next[id];
    revealedSecrets = next;
  }

  function clearRevealedRegistry(id: string) {
    if (revealedRegSecrets[id] === undefined) return;
    const next = { ...revealedRegSecrets };
    delete next[id];
    revealedRegSecrets = next;
  }

  async function copySecretValue(key: string, value: string, label: string): Promise<boolean> {
    if (typeof navigator === 'undefined' || !navigator.clipboard?.writeText) {
      feedback = {
        kind: 'err',
        text: `Clipboard unavailable in this browser context. '${label}' is revealed below so you can copy it manually.`,
      };
      return false;
    }
    try {
      await navigator.clipboard.writeText(value);
      copiedKey = key;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        if (copiedKey === key) copiedKey = null;
        copyTimer = null;
      }, 1800);
      return true;
    } catch {
      feedback = {
        kind: 'err',
        text: `Clipboard denied. '${label}' is revealed below so you can copy it manually.`,
      };
      return false;
    }
  }

  async function handleToggleRevealCredential(cred: CredentialView) {
    if (revealedSecrets[cred.id] !== undefined) {
      clearRevealedCredential(cred.id);
      return;
    }
    if (revealingCredIds[cred.id]) return;
    revealingCredIds = { ...revealingCredIds, [cred.id]: true };
    feedback = null;
    try {
      const res = await revealCredential(cred.id);
      revealedSecrets = { ...revealedSecrets, [cred.id]: res.secret };
      if (rotatingId === cred.id) {
        rotatingId = null;
        rotateSecret = '';
      }
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to reveal token for '${cred.name}'.`,
      };
    } finally {
      const next = { ...revealingCredIds };
      delete next[cred.id];
      revealingCredIds = next;
    }
  }

  async function handleCopyCredential(cred: CredentialView) {
    const existing = revealedSecrets[cred.id];
    if (existing !== undefined) {
      await copySecretValue(`cred:${cred.id}`, existing, cred.name);
      return;
    }
    if (revealingCredIds[cred.id]) return;
    revealingCredIds = { ...revealingCredIds, [cred.id]: true };
    feedback = null;
    try {
      const res = await revealCredential(cred.id);
      const copied = await copySecretValue(`cred:${cred.id}`, res.secret, cred.name);
      if (copied) {
        feedback = { kind: 'ok', text: `Copied token for '${cred.name}' to clipboard.` };
      } else {
        revealedSecrets = { ...revealedSecrets, [cred.id]: res.secret };
      }
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to copy token for '${cred.name}'.`,
      };
    } finally {
      const next = { ...revealingCredIds };
      delete next[cred.id];
      revealingCredIds = next;
    }
  }

  async function handleToggleRevealRegistry(reg: RegistryCredentialView) {
    if (revealedRegSecrets[reg.id] !== undefined) {
      clearRevealedRegistry(reg.id);
      return;
    }
    if (revealingRegIds[reg.id]) return;
    revealingRegIds = { ...revealingRegIds, [reg.id]: true };
    feedback = null;
    try {
      const res = await revealRegistryCredential(reg.id);
      revealedRegSecrets = { ...revealedRegSecrets, [reg.id]: res.password_or_token };
      if (rotatingRegId === reg.id) {
        rotatingRegId = null;
        rotateRegSecret = '';
      }
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to reveal token for '${reg.name}'.`,
      };
    } finally {
      const next = { ...revealingRegIds };
      delete next[reg.id];
      revealingRegIds = next;
    }
  }

  async function handleCopyRegistry(reg: RegistryCredentialView) {
    const existing = revealedRegSecrets[reg.id];
    if (existing !== undefined) {
      await copySecretValue(`reg:${reg.id}`, existing, reg.name);
      return;
    }
    if (revealingRegIds[reg.id]) return;
    revealingRegIds = { ...revealingRegIds, [reg.id]: true };
    feedback = null;
    try {
      const res = await revealRegistryCredential(reg.id);
      const copied = await copySecretValue(`reg:${reg.id}`, res.password_or_token, reg.name);
      if (copied) {
        feedback = { kind: 'ok', text: `Copied token for registry '${reg.name}' to clipboard.` };
      } else {
        revealedRegSecrets = { ...revealedRegSecrets, [reg.id]: res.password_or_token };
      }
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : `Failed to copy token for '${reg.name}'.`,
      };
    } finally {
      const next = { ...revealingRegIds };
      delete next[reg.id];
      revealingRegIds = next;
    }
  }

  function buildCredMenu(cred: CredentialView): ActionMenuItem[] {
    const isRevealed = revealedSecrets[cred.id] !== undefined;
    const isBusy = Boolean(revealingCredIds[cred.id]);
    return [
      {
        id: 'reveal',
        label: isRevealed ? 'Hide token' : 'Reveal token',
        disabled: isBusy,
        onSelect: () => void handleToggleRevealCredential(cred),
      },
      {
        id: 'copy',
        label: copiedKey === `cred:${cred.id}` ? 'Copied!' : 'Copy token',
        disabled: isBusy,
        onSelect: () => void handleCopyCredential(cred),
      },
      {
        id: 'rotate',
        label: rotatingId === cred.id ? 'Close rotate' : 'Rotate token',
        onSelect: () => {
          rotatingId = rotatingId === cred.id ? null : cred.id;
          rotateSecret = '';
          if (rotatingId === cred.id) clearRevealedCredential(cred.id);
        },
      },
      {
        id: 'delete',
        label: 'Delete credential…',
        tone: 'danger',
        dividerBefore: true,
        onSelect: () => {
          confirmingDeleteId = cred.id;
        },
      },
    ];
  }

  function buildRegistryMenu(reg: RegistryCredentialView): ActionMenuItem[] {
    const isRevealed = revealedRegSecrets[reg.id] !== undefined;
    const isBusy = Boolean(revealingRegIds[reg.id]);
    return [
      {
        id: 'reveal',
        label: isRevealed ? 'Hide token' : 'Reveal token',
        disabled: isBusy,
        onSelect: () => void handleToggleRevealRegistry(reg),
      },
      {
        id: 'copy',
        label: copiedKey === `reg:${reg.id}` ? 'Copied!' : 'Copy token',
        disabled: isBusy,
        onSelect: () => void handleCopyRegistry(reg),
      },
      {
        id: 'default',
        label: reg.is_default ? 'Unset global default' : 'Set as global default',
        disabled: togglingRegDefaultId === reg.id,
        onSelect: () => void handleToggleRegistryDefault(reg),
      },
      {
        id: 'rotate',
        label: rotatingRegId === reg.id ? 'Close rotate' : 'Rotate token',
        onSelect: () => {
          rotatingRegId = rotatingRegId === reg.id ? null : reg.id;
          rotateRegSecret = '';
          if (rotatingRegId === reg.id) clearRevealedRegistry(reg.id);
        },
      },
      {
        id: 'delete',
        label: 'Delete registry…',
        tone: 'danger',
        dividerBefore: true,
        onSelect: () => {
          confirmingDeleteRegId = reg.id;
        },
      },
    ];
  }

  onMount(() => {
    void loadCredentials();
    return () => {
      activeController?.abort();
      if (copyTimer) clearTimeout(copyTimer);
      revealedSecrets = {};
      revealedRegSecrets = {};
    };
  });
</script>

<section class="space-y-6" aria-labelledby="credentials-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="credentials-heading" class="text-xl font-semibold tracking-tight">Credentials &amp; Registries</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Save Git PATs and private Container Registry logins (GHCR, Docker Hub, custom) encrypted at rest with XChaCha20-Poly1305.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2.5">
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium"
        onclick={() => {
          showAddForm = !showAddForm;
          if (showAddForm) showAddRegistryForm = false;
        }}
      >
        {showAddForm ? 'Close Git Form' : '+ Add Git Credential'}
      </button>
      <button
        type="button"
        class="btn-secondary rounded-md px-3.5 py-2 text-xs font-medium"
        onclick={() => {
          showAddRegistryForm = !showAddRegistryForm;
          if (showAddRegistryForm) showAddForm = false;
        }}
      >
        {showAddRegistryForm ? 'Close Registry Form' : '+ Add Container Registry'}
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
            autocomplete="new-password"
            autocorrect="off"
            autocapitalize="none"
            spellcheck="false"
            data-1p-ignore
            data-lpignore="true"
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
                  {#if revealedSecrets[cred.id] !== undefined}
                    <span
                      class="inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium"
                      style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
                    >
                      Revealed (v{cred.key_version})
                    </span>
                  {:else}
                    •••••••• (v{cred.key_version})
                  {/if}
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">
                  {cred.projects_count}
                </td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                  {formatTimestamp(cred.updated_at)}
                </td>
                <td class="py-3 px-4 whitespace-nowrap text-right">
                  <div class="inline-flex items-center gap-1.5">
                    {#if confirmingDeleteId === cred.id}
                      <button
                        type="button"
                        class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
                        style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                        onclick={() => handleDelete(cred.id, cred.name)}
                        disabled={deletingId === cred.id}
                      >
                        {deletingId === cred.id ? 'Deleting…' : 'Confirm'}
                      </button>
                      <button
                        type="button"
                        class="btn-secondary h-7 rounded-md px-2 text-xs font-medium"
                        onclick={() => (confirmingDeleteId = null)}
                      >
                        Cancel
                      </button>
                    {:else}
                      <button
                        type="button"
                        class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
                        onclick={() => void handleToggleRevealCredential(cred)}
                        disabled={Boolean(revealingCredIds[cred.id])}
                      >
                        {#if revealingCredIds[cred.id]}
                          Revealing…
                        {:else if revealedSecrets[cred.id] !== undefined}
                          Hide
                        {:else}
                          Reveal
                        {/if}
                      </button>
                      <ActionMenu
                        label={`Actions for credential ${cred.name}`}
                        items={buildCredMenu(cred)}
                        compact
                      />
                    {/if}
                  </div>
                </td>
              </tr>
              {#if revealedSecrets[cred.id] !== undefined}
                <tr>
                  <td colspan="6" class="px-4 py-3" style="background-color: var(--bg);">
                    <div class="space-y-1.5">
                      <div class="flex flex-wrap items-center gap-2">
                        <input
                          type="text"
                          readonly
                          autocomplete="off"
                          spellcheck="false"
                          aria-label="Revealed token for {cred.name}"
                          value={revealedSecrets[cred.id]}
                          onclick={(e) => e.currentTarget.select()}
                          class="flex-1 min-w-56 rounded-md border px-3 py-1.5 text-xs mono-tabular"
                          style="background-color: var(--surface); color: var(--text);"
                        />
                        <button
                          type="button"
                          class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
                          onclick={() =>
                            void copySecretValue(
                              `cred:${cred.id}`,
                              revealedSecrets[cred.id],
                              cred.name,
                            )}
                        >
                          {copiedKey === `cred:${cred.id}` ? 'Copied' : 'Copy'}
                        </button>
                        <button
                          type="button"
                          class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
                          onclick={() => clearRevealedCredential(cred.id)}
                        >
                          Hide
                        </button>
                      </div>
                      <p class="text-[11px]" style="color: var(--muted);">
                        Decrypted in memory · Recorded in audit log
                      </p>
                    </div>
                  </td>
                </tr>
              {/if}
              {#if rotatingId === cred.id}
                <tr>
                  <td colspan="6" class="px-4 py-3" style="background-color: var(--bg);">
                    <div class="flex flex-wrap items-center gap-2">
                      <input
                        type="password"
                        autocomplete="new-password"
                        autocorrect="off"
                        autocapitalize="none"
                        spellcheck="false"
                        data-1p-ignore
                        data-lpignore="true"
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

  <!-- Private Container Registries Section -->
  <div class="pt-4 border-t space-y-4">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div>
        <h2 class="text-base font-semibold tracking-tight">Container Registries</h2>
        <p class="text-xs mt-0.5" style="color: var(--muted);">
          Pull private Docker images from GHCR, Docker Hub, or custom registries without manual <code>docker login</code> on the host. Credentials are injected per-deploy into an ephemeral <code>0600</code> Docker config and wiped immediately after activation.
        </p>
      </div>
      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium"
        onclick={() => {
          showAddRegistryForm = !showAddRegistryForm;
          if (showAddRegistryForm) showAddForm = false;
        }}
      >
        {showAddRegistryForm ? 'Close Form' : '+ Add Container Registry'}
      </button>
    </div>

    {#if showAddRegistryForm}
      <form class="panel-card p-5 space-y-4" onsubmit={handleCreateRegistry}>
        <div class="flex flex-wrap items-center justify-between gap-2">
          <h3 class="text-sm font-semibold">Add Private Container Registry Credential</h3>
          <span class="text-xs" style="color: var(--muted);">
            GHCR PATs need <code>read:packages</code>. Docker Hub accepts Read-only Access Tokens.
          </span>
        </div>

        <div class="grid grid-cols-1 md:grid-cols-2 gap-3.5">
          <div>
            <label for="reg-name" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Label / Credential Name
            </label>
            <input
              id="reg-name"
              type="text"
              required
              placeholder="GHCR Private Images"
              bind:value={regName}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>

          <div>
            <label for="reg-preset" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Registry Provider
            </label>
            <select
              id="reg-preset"
              bind:value={regPreset}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
              style="background-color: var(--bg); color: var(--text);"
            >
              <option value="ghcr.io">GitHub Container Registry (ghcr.io)</option>
              <option value="docker.io">Docker Hub (docker.io)</option>
              <option value="custom">Custom Registry Host</option>
            </select>
          </div>

          {#if regPreset === 'custom'}
            <div class="md:col-span-2">
              <label for="reg-custom-host" class="block text-xs font-medium mb-1" style="color: var(--muted);">
                Custom Registry Host
              </label>
              <input
                id="reg-custom-host"
                type="text"
                required
                placeholder="registry.example.com or registry.internal:5000"
                bind:value={regCustomHost}
                class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
                style="background-color: var(--bg); color: var(--text);"
              />
            </div>
          {/if}

          <div>
            <label for="reg-username" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Registry Username
            </label>
            <input
              id="reg-username"
              type="text"
              required
              placeholder={regPreset === 'ghcr.io' ? 'GitHub username' : 'Registry username'}
              bind:value={regUsername}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>

          <div>
            <label for="reg-token" class="block text-xs font-medium mb-1" style="color: var(--muted);">
              Password or Access Token
            </label>
            <input
              id="reg-token"
              type="password"
              autocomplete="new-password"
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
              data-1p-ignore
              data-lpignore="true"
              required
              placeholder={registryTokenPlaceholder(regPreset)}
              bind:value={regToken}
              class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
              style="background-color: var(--bg); color: var(--text);"
            />
          </div>
        </div>

        <div class="flex flex-wrap items-center justify-between gap-3 pt-1">
          <label class="inline-flex items-center gap-2 text-xs cursor-pointer">
            <input id="reg-default" type="checkbox" bind:checked={regIsDefault} />
            <span>Use as global default fallback for this registry across all projects</span>
          </label>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
              onclick={() => (showAddRegistryForm = false)}
            >
              Cancel
            </button>
            <button
              type="submit"
              class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
              disabled={savingRegistry}
            >
              {savingRegistry ? 'Encrypting…' : 'Save Registry Credential'}
            </button>
          </div>
        </div>
      </form>
    {/if}

    {#if regViewState === 'loading'}
      <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
        {#each [1, 2] as row (row)}
          <div class="h-10 rounded" style="background-color: var(--surface-elevated);"></div>
        {/each}
      </div>
    {:else if regViewState === 'error'}
      <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
        <h3 class="text-sm font-semibold" style="color: var(--err);">Unable to load container registries</h3>
        <p class="mt-1 text-sm">{regErrorMessage}</p>
        <button type="button" class="btn-secondary mt-4 rounded-md px-3.5 py-1.5 text-xs font-medium" onclick={() => loadCredentials()}>
          Retry
        </button>
      </div>
    {:else if regViewState === 'empty'}
      <div class="panel-card p-7 text-center space-y-3">
        <h3 class="text-sm font-medium">No container registry credentials yet</h3>
        <p class="text-xs max-w-md mx-auto" style="color: var(--muted);">
          Add GHCR, Docker Hub, or a custom registry login once here so Compose and Docker projects can pull private images automatically.
        </p>
        <button
          type="button"
          class="btn-secondary rounded-md px-4 py-2 text-xs font-medium"
          onclick={() => (showAddRegistryForm = true)}
        >
          + Add Container Registry
        </button>
      </div>
    {:else}
      <div class="panel-card overflow-hidden">
        <div class="table-scroll-region" role="region" aria-label="Container registries table">
          <table class="w-full text-left border-collapse text-sm">
            <thead>
              <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
                <th class="py-3 px-4 font-medium">Name</th>
                <th class="py-3 px-4 font-medium">Registry</th>
                <th class="py-3 px-4 font-medium">Token</th>
                <th class="py-3 px-4 font-medium">Linked Projects</th>
                <th class="py-3 px-4 font-medium">Updated</th>
                <th class="py-3 px-4 font-medium text-right">Actions</th>
              </tr>
            </thead>
            <tbody class="divide-y">
              {#each registries as reg (reg.id)}
                <tr class="table-row">
                  <td class="py-3 px-4">
                    <div class="flex items-center gap-2">
                      <span class="text-xs font-medium">{reg.name}</span>
                      {#if reg.is_default}
                        <span
                          class="inline-flex items-center rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                          style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
                        >
                          Default
                        </span>
                      {/if}
                    </div>
                    <div class="mono-tabular text-[11px]" style="color: var(--muted);">{reg.username}</div>
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap">
                    <span
                      class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium mono-tabular"
                      style="background-color: var(--surface-elevated); color: var(--muted);"
                    >
                      {reg.registry}
                    </span>
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                    {#if revealedRegSecrets[reg.id] !== undefined}
                      <span
                        class="inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium"
                        style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
                      >
                        Revealed (v{reg.key_version})
                      </span>
                    {:else}
                      •••••••• (v{reg.key_version})
                    {/if}
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">
                    {reg.projects_count}
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs" style="color: var(--muted);">
                    {formatTimestamp(reg.updated_at)}
                  </td>
                  <td class="py-3 px-4 whitespace-nowrap text-right">
                    <div class="inline-flex items-center gap-1.5">
                      {#if confirmingDeleteRegId === reg.id}
                        <button
                          type="button"
                          class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
                          style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--err);"
                          onclick={() => handleDeleteRegistry(reg.id, reg.name)}
                          disabled={deletingRegId === reg.id}
                        >
                          {deletingRegId === reg.id ? 'Deleting…' : 'Confirm'}
                        </button>
                        <button
                          type="button"
                          class="btn-secondary h-7 rounded-md px-2 text-xs font-medium"
                          onclick={() => (confirmingDeleteRegId = null)}
                        >
                          Cancel
                        </button>
                      {:else}
                        <button
                          type="button"
                          class="btn-secondary h-7 rounded-md px-2.5 text-xs font-medium disabled:opacity-60"
                          onclick={() => void handleToggleRevealRegistry(reg)}
                          disabled={Boolean(revealingRegIds[reg.id])}
                        >
                          {#if revealingRegIds[reg.id]}
                            Revealing…
                          {:else if revealedRegSecrets[reg.id] !== undefined}
                            Hide
                          {:else}
                            Reveal
                          {/if}
                        </button>
                        <ActionMenu
                          label={`Actions for registry ${reg.name}`}
                          items={buildRegistryMenu(reg)}
                          compact
                        />
                      {/if}
                    </div>
                  </td>
                </tr>
                {#if revealedRegSecrets[reg.id] !== undefined}
                  <tr>
                    <td colspan="6" class="px-4 py-3" style="background-color: var(--bg);">
                      <div class="space-y-1.5">
                        <div class="flex flex-wrap items-center gap-2">
                          <input
                            type="text"
                            readonly
                            autocomplete="off"
                            spellcheck="false"
                            aria-label="Revealed token for {reg.name}"
                            value={revealedRegSecrets[reg.id]}
                            onclick={(e) => e.currentTarget.select()}
                            class="flex-1 min-w-56 rounded-md border px-3 py-1.5 text-xs mono-tabular"
                            style="background-color: var(--surface); color: var(--text);"
                          />
                          <button
                            type="button"
                            class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
                            onclick={() =>
                              void copySecretValue(
                                `reg:${reg.id}`,
                                revealedRegSecrets[reg.id],
                                reg.name,
                              )}
                          >
                            {copiedKey === `reg:${reg.id}` ? 'Copied' : 'Copy'}
                          </button>
                          <button
                            type="button"
                            class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
                            onclick={() => clearRevealedRegistry(reg.id)}
                          >
                            Hide
                          </button>
                        </div>
                        <p class="text-[11px]" style="color: var(--muted);">
                          Decrypted in memory · Recorded in audit log
                        </p>
                      </div>
                    </td>
                  </tr>
                {/if}
                {#if rotatingRegId === reg.id}
                  <tr>
                    <td colspan="6" class="px-4 py-3" style="background-color: var(--bg);">
                      <div class="flex flex-wrap items-center gap-2">
                        <input
                          type="password"
                          autocomplete="new-password"
                          autocorrect="off"
                          autocapitalize="none"
                          spellcheck="false"
                          data-1p-ignore
                          data-lpignore="true"
                          aria-label="New registry token for {reg.name}"
                          placeholder="Paste new registry password or token…"
                          bind:value={rotateRegSecret}
                          class="flex-1 min-w-56 rounded-md border px-3 py-1.5 text-xs mono-tabular"
                          style="background-color: var(--surface); color: var(--text);"
                        />
                        <button
                          type="button"
                          class="btn-primary rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-60"
                          onclick={() => handleRotateRegistry(reg.id)}
                          disabled={rotateRegSaving || !rotateRegSecret.trim()}
                        >
                          {rotateRegSaving ? 'Updating…' : 'Save New Token'}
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
  </div>
</section>
