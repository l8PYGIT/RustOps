<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    getMe,
    logout,
    setCsrfToken,
    setUnauthorizedHandler,
    type AuthResponse,
    type User,
  } from './lib/api';
  import Audit from './routes/Audit.svelte';
  import Jobs from './routes/Jobs.svelte';
  import Login from './routes/Login.svelte';
  import Overview from './routes/Overview.svelte';

  type Route = 'overview' | 'jobs' | 'audit';
  type AuthPhase = 'checking' | 'unauthenticated' | 'authenticated' | 'error';

  const ROUTE_PATHS: Record<Route, string> = {
    overview: '/',
    jobs: '/jobs',
    audit: '/audit',
  };

  function routeFromPath(pathname: string): Route {
    if (pathname.startsWith('/jobs')) return 'jobs';
    if (pathname.startsWith('/audit')) return 'audit';
    return 'overview';
  }

  function initialTheme(): 'dark' | 'light' {
    if (typeof document !== 'undefined') {
      return document.documentElement.dataset.theme === 'light' ? 'light' : 'dark';
    }
    return 'dark';
  }

  let authPhase = $state<AuthPhase>('checking');
  let authError = $state<string | null>(null);
  let user = $state<User | null>(null);
  let activeRoute = $state<Route>(
    typeof window !== 'undefined' ? routeFromPath(window.location.pathname) : 'overview',
  );
  let theme = $state<'dark' | 'light'>(initialTheme());
  let signingOut = $state(false);

  function applyTheme(next: 'dark' | 'light') {
    theme = next;
    if (typeof document !== 'undefined') {
      document.documentElement.dataset.theme = next;
      const meta = document.querySelector('meta[name="color-scheme"]');
      if (meta) {
        meta.setAttribute('content', next);
      }
    }
    try {
      localStorage.setItem('rustops_theme', next);
    } catch {
      // Ignore storage failures in restricted contexts.
    }
  }

  function toggleTheme() {
    applyTheme(theme === 'dark' ? 'light' : 'dark');
  }

  function navigate(route: Route) {
    activeRoute = route;
    const targetPath = ROUTE_PATHS[route];
    if (typeof window !== 'undefined' && window.location.pathname !== targetPath) {
      window.history.pushState({}, '', targetPath);
    }
  }

  async function verifySession() {
    authPhase = 'checking';
    authError = null;
    try {
      const me = await getMe();
      user = me.user;
      authPhase = 'authenticated';
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) {
        user = null;
        setCsrfToken(null);
        authPhase = 'unauthenticated';
      } else {
        authError = err instanceof Error ? err.message : 'Unable to reach RustOps server.';
        authPhase = 'error';
      }
    }
  }

  function handleLoginSuccess(auth: AuthResponse) {
    user = auth.user;
    setCsrfToken(auth.csrf_token);
    authPhase = 'authenticated';
  }

  async function handleSignOut() {
    if (signingOut) return;
    signingOut = true;
    try {
      await logout();
    } finally {
      signingOut = false;
      user = null;
      setCsrfToken(null);
      authPhase = 'unauthenticated';
    }
  }

  onMount(() => {
    setUnauthorizedHandler(() => {
      user = null;
      setCsrfToken(null);
      authPhase = 'unauthenticated';
    });

    const onPopState = () => {
      activeRoute = routeFromPath(window.location.pathname);
    };

    const onStorage = (event: StorageEvent) => {
      if (event.key === 'rustops_theme') {
        applyTheme(event.newValue === 'light' ? 'light' : 'dark');
      }
    };

    window.addEventListener('popstate', onPopState);
    window.addEventListener('storage', onStorage);
    void verifySession();

    return () => {
      window.removeEventListener('popstate', onPopState);
      window.removeEventListener('storage', onStorage);
    };
  });
</script>

{#if authPhase === 'checking'}
  <div class="min-h-screen flex items-center justify-center p-6">
    <div class="panel-card px-6 py-4 text-sm" style="color: var(--muted);">
      Checking session…
    </div>
  </div>
{:else if authPhase === 'error'}
  <div class="min-h-screen flex items-center justify-center p-6">
    <div
      role="alert"
      class="panel-card max-w-md w-full p-6 space-y-3"
      style="border-color: var(--err-border); background-color: var(--err-bg);"
    >
      <h1 class="text-base font-semibold" style="color: var(--err);">Connection error</h1>
      <p class="text-sm">{authError}</p>
      <button
        type="button"
        class="btn-secondary rounded-md px-3.5 py-1.5 text-xs font-medium"
        onclick={verifySession}
      >
        Retry
      </button>
    </div>
  </div>
{:else if authPhase === 'unauthenticated' || !user}
  <Login onSuccess={handleLoginSuccess} {theme} onToggleTheme={toggleTheme} />
{:else}
  <div class="min-h-screen flex flex-col md:flex-row">
    <aside
      class="w-full md:w-60 md:min-h-screen shrink-0 border-b md:border-b-0 md:border-r flex flex-col justify-between p-4"
      style="background-color: var(--surface);"
    >
      <div class="space-y-6">
        <div class="flex items-center justify-between px-2">
          <div class="flex items-center gap-2.5">
            <span
              class="inline-flex h-7 w-7 items-center justify-center rounded-md text-xs font-bold"
              style="background-color: var(--accent); color: var(--accent-text);"
              aria-hidden="true"
            >
              RO
            </span>
            <div>
              <div class="text-sm font-semibold leading-tight">RustOps</div>
              <div class="text-[11px] tabular-nums" style="color: var(--muted);">v0.1 Foundation</div>
            </div>
          </div>
        </div>

        <nav aria-label="Primary" class="flex md:flex-col gap-1">
          <a
            href="/"
            onclick={(e) => {
              e.preventDefault();
              navigate('overview');
            }}
            aria-current={activeRoute === 'overview' ? 'page' : undefined}
            class="rounded-md px-3 py-2 text-sm font-medium transition-colors"
            style={activeRoute === 'overview'
              ? 'background-color: var(--surface-elevated); color: var(--text); border: 1px solid var(--border);'
              : 'color: var(--muted); border: 1px solid transparent;'}
          >
            Overview
          </a>
          <a
            href="/jobs"
            onclick={(e) => {
              e.preventDefault();
              navigate('jobs');
            }}
            aria-current={activeRoute === 'jobs' ? 'page' : undefined}
            class="rounded-md px-3 py-2 text-sm font-medium transition-colors"
            style={activeRoute === 'jobs'
              ? 'background-color: var(--surface-elevated); color: var(--text); border: 1px solid var(--border);'
              : 'color: var(--muted); border: 1px solid transparent;'}
          >
            Jobs
          </a>
          <a
            href="/audit"
            onclick={(e) => {
              e.preventDefault();
              navigate('audit');
            }}
            aria-current={activeRoute === 'audit' ? 'page' : undefined}
            class="rounded-md px-3 py-2 text-sm font-medium transition-colors"
            style={activeRoute === 'audit'
              ? 'background-color: var(--surface-elevated); color: var(--text); border: 1px solid var(--border);'
              : 'color: var(--muted); border: 1px solid transparent;'}
          >
            Audit Log
          </a>
        </nav>
      </div>

      <div class="pt-4 mt-4 border-t space-y-3">
        <div class="px-2 flex items-center justify-between text-xs">
          <span class="font-medium truncate">{user.username}</span>
          <span
            class="rounded px-1.5 py-0.5 text-[11px] border"
            style="background-color: var(--surface-elevated); color: var(--muted);"
          >
            {user.role}
          </span>
        </div>

        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn-secondary flex-1 rounded-md px-2.5 py-1.5 text-xs font-medium"
            onclick={toggleTheme}
            aria-label={theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
          >
            {theme === 'dark' ? 'Light theme' : 'Dark theme'}
          </button>
          <button
            type="button"
            class="btn-secondary flex-1 rounded-md px-2.5 py-1.5 text-xs font-medium disabled:opacity-60"
            onclick={handleSignOut}
            disabled={signingOut}
          >
            {signingOut ? 'Signing out…' : 'Sign out'}
          </button>
        </div>
      </div>
    </aside>

    <main class="flex-1 min-w-0 p-5 md:p-8 max-w-6xl w-full mx-auto">
      {#if activeRoute === 'overview'}
        <Overview onNavigate={navigate} />
      {:else if activeRoute === 'jobs'}
        <Jobs />
      {:else}
        <Audit />
      {/if}
    </main>
  </div>
{/if}
