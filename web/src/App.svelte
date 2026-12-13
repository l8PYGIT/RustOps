<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    checkForUpdates,
    closeAllEventStreams,
    getMe,
    logout,
    openEventsStream,
    setCsrfToken,
    setUnauthorizedHandler,
    type AuthResponse,
    type SseEventType,
    type SseStatus,
    type SseSubscribe,
    type UpdateCheckResponse,
    type User,
  } from './lib/api';
  import Audit from './routes/Audit.svelte';
  import Backups from './routes/Backups.svelte';
  import Credentials from './routes/Credentials.svelte';
  import Deployments from './routes/Deployments.svelte';
  import Discovery from './routes/Discovery.svelte';
  import Domains from './routes/Domains.svelte';
  import Jobs from './routes/Jobs.svelte';
  import Login from './routes/Login.svelte';
  import Overview from './routes/Overview.svelte';
  import Projects from './routes/Projects.svelte';
  import Services from './routes/Services.svelte';

  type Route =
    | 'overview'
    | 'projects'
    | 'credentials'
    | 'discovery'
    | 'services'
    | 'deployments'
    | 'backups'
    | 'domains'
    | 'jobs'
    | 'audit';
  type AuthPhase = 'checking' | 'unauthenticated' | 'authenticated' | 'error';

  const ROUTE_PATHS: Record<Route, string> = {
    overview: '/',
    projects: '/projects',
    credentials: '/credentials',
    discovery: '/discovery',
    services: '/services',
    deployments: '/deployments',
    backups: '/backups',
    domains: '/domains',
    jobs: '/jobs',
    audit: '/audit',
  };

  function routeFromPath(pathname: string): Route {
    if (pathname.startsWith('/projects')) return 'projects';
    if (pathname.startsWith('/credentials')) return 'credentials';
    if (pathname.startsWith('/discovery')) return 'discovery';
    if (pathname.startsWith('/services')) return 'services';
    if (pathname.startsWith('/deployments')) return 'deployments';
    if (pathname.startsWith('/backups')) return 'backups';
    if (pathname.startsWith('/domains')) return 'domains';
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
  let sseStatus = $state<SseStatus>('disconnected');
  let updateInfo = $state<UpdateCheckResponse | null>(null);

  async function quietCheckUpdates() {
    try {
      updateInfo = await checkForUpdates();
    } catch {
      // Ignore offline/rate-limit errors during passive background check.
    }
  }

  const sseListeners: Record<SseEventType, Set<(data: string) => void>> = {
    'host.metrics': new Set(),
    'job.updated': new Set(),
    'audit.created': new Set(),
    'discovery.updated': new Set(),
    'service.updated': new Set(),
    'deployment.updated': new Set(),
  };

  let sharedEventSource: EventSource | null = null;

  const subscribeSse: SseSubscribe = (eventType, listener) => {
    sseListeners[eventType].add(listener);
    return () => {
      sseListeners[eventType].delete(listener);
    };
  };

  function stopSharedEvents() {
    if (sharedEventSource) {
      sharedEventSource.close();
      sharedEventSource = null;
    }
    sseStatus = 'disconnected';
  }

  function startSharedEvents() {
    if (sharedEventSource || typeof EventSource === 'undefined') return;
    const es = openEventsStream();
    sharedEventSource = es;
    sseStatus = 'reconnecting';

    es.onopen = () => {
      sseStatus = 'connected';
    };

    es.onerror = () => {
      sseStatus = es.readyState === EventSource.CLOSED ? 'disconnected' : 'reconnecting';
    };

    const eventTypes: SseEventType[] = [
      'host.metrics',
      'job.updated',
      'audit.created',
      'discovery.updated',
      'service.updated',
      'deployment.updated',
    ];
    for (const eventType of eventTypes) {
      es.addEventListener(eventType, (event) => {
        sseStatus = 'connected';
        const data = (event as MessageEvent<string>).data;
        for (const listener of sseListeners[eventType]) {
          listener(data);
        }
      });
    }
  }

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
      startSharedEvents();
      void quietCheckUpdates();
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) {
        stopSharedEvents();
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
    startSharedEvents();
    void quietCheckUpdates();
  }

  async function handleSignOut() {
    if (signingOut) return;
    signingOut = true;
    stopSharedEvents();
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
      stopSharedEvents();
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
      stopSharedEvents();
      closeAllEventStreams();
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
          <div class="flex items-center gap-2.5 min-w-0">
            <span
              class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-xs font-bold"
              style="background-color: var(--accent); color: var(--accent-text);"
              aria-hidden="true"
            >
              RO
            </span>
            <div class="min-w-0">
              <div class="text-sm font-semibold leading-tight truncate">RustOps</div>
              <div class="text-[11px] tabular-nums" style="color: var(--muted);">
                v{updateInfo?.current_version ?? '1.6.0'}
              </div>
            </div>
          </div>
          {#if updateInfo?.update_available}
            <button
              type="button"
              class="rounded-full border px-2 py-0.5 text-[10px] font-medium whitespace-nowrap shrink-0"
              style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
              onclick={() => navigate('overview')}
              title={`Update available: ${updateInfo.latest_tag}`}
            >
              {updateInfo.latest_tag} ↑
            </button>
          {/if}
        </div>

        <nav aria-label="Primary" class="flex md:flex-col gap-1 overflow-x-auto md:overflow-visible p-1 -m-1">
          <a
            href="/"
            onclick={(e) => {
              e.preventDefault();
              navigate('overview');
            }}
            aria-current={activeRoute === 'overview' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Overview
          </a>
          <a
            href="/projects"
            onclick={(e) => {
              e.preventDefault();
              navigate('projects');
            }}
            aria-current={activeRoute === 'projects' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Projects
          </a>
          <a
            href="/credentials"
            onclick={(e) => {
              e.preventDefault();
              navigate('credentials');
            }}
            aria-current={activeRoute === 'credentials' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Credentials
          </a>
          <a
            href="/discovery"
            onclick={(e) => {
              e.preventDefault();
              navigate('discovery');
            }}
            aria-current={activeRoute === 'discovery' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Discovery
          </a>
          <a
            href="/services"
            onclick={(e) => {
              e.preventDefault();
              navigate('services');
            }}
            aria-current={activeRoute === 'services' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Services
          </a>
          <a
            href="/deployments"
            onclick={(e) => {
              e.preventDefault();
              navigate('deployments');
            }}
            aria-current={activeRoute === 'deployments' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Deployments
          </a>
          <a
            href="/backups"
            onclick={(e) => {
              e.preventDefault();
              navigate('backups');
            }}
            aria-current={activeRoute === 'backups' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Backups
          </a>
          <a
            href="/domains"
            onclick={(e) => {
              e.preventDefault();
              navigate('domains');
            }}
            aria-current={activeRoute === 'domains' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Domains
          </a>
          <a
            href="/jobs"
            onclick={(e) => {
              e.preventDefault();
              navigate('jobs');
            }}
            aria-current={activeRoute === 'jobs' ? 'page' : undefined}
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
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
            class="nav-link rounded-md px-3 py-2 text-sm font-medium whitespace-nowrap"
          >
            Audit Log
          </a>
        </nav>
      </div>

      <div class="pt-4 mt-4 border-t space-y-3">
        <div class="px-2 flex items-center justify-between gap-2 text-xs">
          <span class="font-medium truncate min-w-0" title={user.username}>{user.username}</span>
          <span
            class="rounded px-1.5 py-0.5 text-[11px] border whitespace-nowrap shrink-0"
            style="background-color: var(--surface-elevated); color: var(--muted);"
          >
            {user.role}
          </span>
        </div>

        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn-secondary flex-1 rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap"
            onclick={toggleTheme}
            aria-label={theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
          >
            {theme === 'dark' ? 'Light theme' : 'Dark theme'}
          </button>
          <button
            type="button"
            class="btn-secondary flex-1 rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap disabled:opacity-60"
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
        <Overview
          onNavigate={navigate}
          {subscribeSse}
          {updateInfo}
          onUpdateInfo={(next) => (updateInfo = next)}
        />
      {:else if activeRoute === 'projects'}
        <Projects {subscribeSse} onOpenCredentials={() => navigate('credentials')} />
      {:else if activeRoute === 'credentials'}
        <Credentials />
      {:else if activeRoute === 'discovery'}
        <Discovery {subscribeSse} />
      {:else if activeRoute === 'services'}
        <Services {subscribeSse} />
      {:else if activeRoute === 'deployments'}
        <Deployments {subscribeSse} />
      {:else if activeRoute === 'backups'}
        <Backups />
      {:else if activeRoute === 'domains'}
        <Domains />
      {:else if activeRoute === 'jobs'}
        <Jobs {sseStatus} {subscribeSse} />
      {:else}
        <Audit {subscribeSse} />
      {/if}
    </main>
  </div>
{/if}
