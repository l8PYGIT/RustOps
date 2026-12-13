<script lang="ts">
  import { ApiClientError, login, type AuthResponse } from '../lib/api';

  interface Props {
    onSuccess: (auth: AuthResponse) => void;
    theme: 'dark' | 'light';
    onToggleTheme: () => void;
  }

  let { onSuccess, theme, onToggleTheme }: Props = $props();

  let username = $state('');
  let password = $state('');
  let submitting = $state(false);
  let errorBanner = $state<string | null>(null);
  let errorHint = $state<string | null>(null);

  async function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    if (submitting) return;

    const trimmedUser = username.trim();
    if (!trimmedUser || !password) {
      errorBanner = 'Enter both username and password.';
      errorHint = null;
      return;
    }

    submitting = true;
    errorBanner = null;
    errorHint = null;

    try {
      const auth = await login(trimmedUser, password);
      password = '';
      onSuccess(auth);
    } catch (err) {
      if (err instanceof ApiClientError) {
        if (err.status === 429) {
          const waitText = err.retryAfter
            ? ` Please wait ${err.retryAfter}s before trying again.`
            : ' Please wait a few minutes before trying again.';
          errorBanner = `Too many failed sign-in attempts.${waitText}`;
          errorHint = 'Login attempts are rate-limited per IP and username.';
        } else if (err.status === 401) {
          errorBanner = err.message || 'Invalid username or password.';
          if (err.message.toLowerCase().includes('init-admin')) {
            errorHint =
              'No admin account has been initialized yet. Run `rustops-server init-admin --username admin` on the host.';
          } else {
            errorHint = 'Verify your credentials and try again.';
          }
        } else if (err.status >= 500) {
          errorBanner = `Server error (${err.status}): ${err.message}`;
          errorHint = 'Check rustops-server logs and try again.';
        } else {
          errorBanner = err.message;
          errorHint = null;
        }
      } else {
        errorBanner = 'Unable to reach the RustOps server.';
        errorHint = 'Verify the server is running and accessible.';
      }
    } finally {
      submitting = false;
    }
  }
</script>

<div class="min-h-screen flex flex-col items-center justify-center px-4 py-8">
  <div class="w-full max-w-sm flex justify-end mb-3">
    <button
      type="button"
      class="btn-secondary px-3 py-1.5 rounded-md text-xs font-medium whitespace-nowrap"
      onclick={onToggleTheme}
      aria-label={theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
    >
      {theme === 'dark' ? 'Light theme' : 'Dark theme'}
    </button>
  </div>

  <main class="w-full max-w-sm panel-card p-6 shadow-lg">
    <div class="mb-6">
      <div class="flex items-center gap-2 mb-2">
        <span
          class="inline-flex h-7 w-7 items-center justify-center rounded-md text-xs font-bold"
          style="background-color: var(--accent); color: var(--accent-text);"
          aria-hidden="true"
        >
          RO
        </span>
        <h1 class="text-lg font-semibold tracking-tight">RustOps</h1>
        <span
          class="ml-auto text-[11px] font-medium px-2 py-0.5 rounded border tabular-nums"
          style="background-color: var(--surface-elevated); color: var(--muted);"
        >
          v0.1
        </span>
      </div>
      <p class="text-sm" style="color: var(--muted);">
        Sign in with an administrator account created via <code class="mono-tabular text-xs">init-admin</code>.
      </p>
    </div>

    {#if errorBanner}
      <div
        role="alert"
        class="mb-4 rounded-md border p-3 text-sm"
        style="background-color: var(--err-bg); border-color: var(--err-border); color: var(--text);"
      >
        <p class="font-medium" style="color: var(--err);">{errorBanner}</p>
        {#if errorHint}
          <p class="mt-1 text-xs" style="color: var(--muted);">{errorHint}</p>
        {/if}
      </div>
    {/if}

    <form class="space-y-4" onsubmit={handleSubmit} novalidate>
      <div>
        <label for="login-username" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
          Username
        </label>
        <input
          id="login-username"
          name="username"
          type="text"
          autocomplete="username"
          required
          disabled={submitting}
          bind:value={username}
          class="w-full rounded-md border px-3 py-2 text-base sm:text-sm transition-colors"
          style="background-color: var(--bg); color: var(--text);"
          placeholder="admin"
        />
      </div>

      <div>
        <label for="login-password" class="block text-xs font-medium mb-1.5" style="color: var(--muted);">
          Password
        </label>
        <input
          id="login-password"
          name="password"
          type="password"
          autocomplete="current-password"
          required
          disabled={submitting}
          bind:value={password}
          class="w-full rounded-md border px-3 py-2 text-base sm:text-sm transition-colors"
          style="background-color: var(--bg); color: var(--text);"
          placeholder="••••••••••••"
        />
      </div>

      <button
        type="submit"
        disabled={submitting}
        class="btn-primary w-full rounded-md px-4 py-2 text-sm font-medium disabled:opacity-60"
      >
        {submitting ? 'Signing in…' : 'Sign in'}
      </button>
    </form>
  </main>
</div>
