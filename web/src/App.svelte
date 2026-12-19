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
  import Alerts from './routes/Alerts.svelte';
  import Audit from './routes/Audit.svelte';
  import Backups from './routes/Backups.svelte';
  import Credentials from './routes/Credentials.svelte';
  import CronJobs from './routes/CronJobs.svelte';
  import Databases from './routes/Databases.svelte';
  import Deployments from './routes/Deployments.svelte';
  import Discovery from './routes/Discovery.svelte';
  import Domains from './routes/Domains.svelte';
  import Jobs from './routes/Jobs.svelte';
  import Login from './routes/Login.svelte';
  import Monitoring from './routes/Monitoring.svelte';
  import Overview from './routes/Overview.svelte';
  import Projects from './routes/Projects.svelte';
  import Services from './routes/Services.svelte';
  import Supervisor from './routes/Supervisor.svelte';
  import Topology from './routes/Topology.svelte';
  import Volumes from './routes/Volumes.svelte';

  type Route =
    | 'overview'
    | 'projects'
    | 'credentials'
    | 'discovery'
    | 'services'
    | 'databases'
    | 'volumes'
    | 'topology'
    | 'monitoring'
    | 'alerts'
    | 'supervisor'
    | 'deployments'
    | 'backups'
    | 'domains'
    | 'cron'
    | 'jobs'
    | 'audit';
  type AuthPhase = 'checking' | 'unauthenticated' | 'authenticated' | 'error';

  interface NavItem {
    route: Route;
    label: string;
    href: string;
    icon: string;
  }

  interface NavGroup {
    title: string;
    items: NavItem[];
  }

  const ROUTE_PATHS: Record<Route, string> = {
    overview: '/',
    projects: '/projects',
    credentials: '/credentials',
    discovery: '/discovery',
    services: '/services',
    databases: '/databases',
    volumes: '/volumes',
    topology: '/topology',
    monitoring: '/monitoring',
    alerts: '/alerts',
    supervisor: '/supervisor',
    deployments: '/deployments',
    backups: '/backups',
    domains: '/domains',
    cron: '/cron',
    jobs: '/jobs',
    audit: '/audit',
  };

  const ROUTE_TITLES: Record<Route, string> = {
    overview: 'Overview',
    projects: 'Projects',
    credentials: 'Credentials',
    discovery: 'Discovery',
    services: 'Services',
    databases: 'Databases & Network',
    volumes: 'Volumes & Storage',
    topology: 'Dependency Topology',
    monitoring: 'Monitoring',
    alerts: 'Alerts & Notifications',
    supervisor: 'Supervisor',
    deployments: 'Deployments',
    backups: 'Backups',
    domains: 'Domains',
    cron: 'Cron Jobs',
    jobs: 'Jobs',
    audit: 'Audit Log',
  };

  const NAV_GROUPS: NavGroup[] = [
    {
      title: 'Workspace',
      items: [
        {
          route: 'overview',
          label: 'Overview',
          href: '/',
          icon: 'M3 12l2-2m0 0l7-7 7 7M5 10v10a1 1 0 001 1h3m10-11l2 2m-2-2v10a1 1 0 01-1 1h-3m-6 0a1 1 0 001-1v-4a1 1 0 011-1h2a1 1 0 011 1v4a1 1 0 001 1m-6 0h6',
        },
        {
          route: 'projects',
          label: 'Projects',
          href: '/projects',
          icon: 'M3 7a2 2 0 012-2h4l2 2h8a2 2 0 012 2v8a2 2 0 01-2 2H5a2 2 0 01-2-2V7z',
        },
        {
          route: 'deployments',
          label: 'Deployments',
          href: '/deployments',
          icon: 'M13 10V3L4 14h7v7l9-11h-7z',
        },
        {
          route: 'domains',
          label: 'Domains',
          href: '/domains',
          icon: 'M21 12a9 9 0 01-9 9m9-9a9 9 0 00-9-9m9 9H3m9 9a9 9 0 01-9-9m9 9c1.66 0 3-4.03 3-9s-1.34-9-3-9m0 18c-1.66 0-3-4.03-3-9s1.34-9 3-9',
        },
        {
          route: 'credentials',
          label: 'Credentials',
          href: '/credentials',
          icon: 'M15 7a2 2 0 012 2m4 0a6 6 0 01-7.74 5.74L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.59a1 1 0 01.29-.71l5.96-5.96A6 6 0 1121 9z',
        },
      ],
    },
    {
      title: 'Infrastructure',
      items: [
        {
          route: 'services',
          label: 'Services',
          href: '/services',
          icon: 'M5 12h14M5 12a2 2 0 01-2-2V6a2 2 0 012-2h14a2 2 0 012 2v4a2 2 0 01-2 2M5 12a2 2 0 00-2 2v4a2 2 0 002 2h14a2 2 0 002-2v-4a2 2 0 00-2-2',
        },
        {
          route: 'databases',
          label: 'Databases',
          href: '/databases',
          icon: 'M4 7c0 2.21 3.58 4 8 4s8-1.79 8-4M4 7c0-2.21 3.58-4 8-4s8 1.79 8 4M4 7v5c0 2.21 3.58 4 8 4s8-1.79 8-4V7M4 12v5c0 2.21 3.58 4 8 4s8-1.79 8-4v-5',
        },
        {
          route: 'volumes',
          label: 'Volumes',
          href: '/volumes',
          icon: 'M20 7l-8-4-8 4m16 0l-8 4m8-4v10l-8 4m0-10L4 7m8 4v10M4 7v10l8 4',
        },
        {
          route: 'topology',
          label: 'Topology',
          href: '/topology',
          icon: 'M7 12a3 3 0 100-6 3 3 0 000 6zm10 6a3 3 0 100-6 3 3 0 000 6zm0-12a3 3 0 100-6 3 3 0 000 6zM9.6 7.5l4.8-1.5M9.6 10.5l4.8 3.5',
        },
        {
          route: 'supervisor',
          label: 'Supervisor',
          href: '/supervisor',
          icon: 'M9 3v2m6-2v2M9 19v2m6-2v2M5 9H3m2 6H3m18-6h-2m2 6h-2M7 19h10a2 2 0 002-2V7a2 2 0 00-2-2H7a2 2 0 00-2 2v10a2 2 0 002 2zM9 9h6v6H9V9z',
        },
        {
          route: 'discovery',
          label: 'Discovery',
          href: '/discovery',
          icon: 'M21 21l-4.35-4.35M11 19a8 8 0 100-16 8 8 0 000 16z',
        },
        {
          route: 'backups',
          label: 'Backups',
          href: '/backups',
          icon: 'M4 7v10c0 2.21 3.58 4 8 4s8-1.79 8-4V7M4 7c0 2.21 3.58 4 8 4s8-1.79 8-4M4 7c0-2.21 3.58-4 8-4s8 1.79 8 4',
        },
      ],
    },
    {
      title: 'Operations',
      items: [
        {
          route: 'monitoring',
          label: 'Monitoring',
          href: '/monitoring',
          icon: 'M3 13h4l3-8 4 14 3-6h4',
        },
        {
          route: 'alerts',
          label: 'Alerts',
          href: '/alerts',
          icon: 'M15 17h5l-1.4-1.4A2 2 0 0118 14.2V11a6 6 0 10-12 0v3.2c0 .5-.2 1-.6 1.4L4 17h5m6 0v1a3 3 0 11-6 0v-1m6 0H9',
        },
        {
          route: 'cron',
          label: 'Cron Jobs',
          href: '/cron',
          icon: 'M12 8v4l3 3m6-3a9 9 0 11-18 0 9 9 0 0118 0z',
        },
        {
          route: 'jobs',
          label: 'Jobs',
          href: '/jobs',
          icon: 'M9 5H7a2 2 0 00-2 2v12a2 2 0 002 2h10a2 2 0 002-2V7a2 2 0 00-2-2h-2M9 5a2 2 0 002 2h2a2 2 0 002-2M9 5a2 2 0 012-2h2a2 2 0 012 2m-6 9l2 2 4-4',
        },
        {
          route: 'audit',
          label: 'Audit Log',
          href: '/audit',
          icon: 'M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.59a1 1 0 01.7.29l5.42 5.42a1 1 0 01.29.7V19a2 2 0 01-2 2z',
        },
      ],
    },
  ];

  function routeFromPath(pathname: string): Route {
    if (pathname.startsWith('/projects')) return 'projects';
    if (pathname.startsWith('/credentials')) return 'credentials';
    if (pathname.startsWith('/discovery')) return 'discovery';
    if (pathname.startsWith('/services')) return 'services';
    if (pathname.startsWith('/databases')) return 'databases';
    if (pathname.startsWith('/volumes')) return 'volumes';
    if (pathname.startsWith('/topology')) return 'topology';
    if (pathname.startsWith('/monitoring')) return 'monitoring';
    if (pathname.startsWith('/alerts')) return 'alerts';
    if (pathname.startsWith('/supervisor')) return 'supervisor';
    if (pathname.startsWith('/deployments')) return 'deployments';
    if (pathname.startsWith('/backups')) return 'backups';
    if (pathname.startsWith('/domains')) return 'domains';
    if (pathname.startsWith('/cron')) return 'cron';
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
  let mobileNavOpen = $state(false);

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
    'supervisor.updated': new Set(),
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
      'supervisor.updated',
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
      const themeMeta = document.querySelector('meta[name="theme-color"]');
      if (themeMeta) {
        themeMeta.setAttribute('content', next === 'light' ? '#f8fafc' : '#09090b');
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
    mobileNavOpen = false;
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
    mobileNavOpen = false;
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

  $effect(() => {
    if (typeof document === 'undefined') return;
    document.body.style.overflow = mobileNavOpen ? 'hidden' : '';
    return () => {
      document.body.style.overflow = '';
    };
  });

  onMount(() => {
    setUnauthorizedHandler(() => {
      stopSharedEvents();
      mobileNavOpen = false;
      user = null;
      setCsrfToken(null);
      authPhase = 'unauthenticated';
    });

    const onPopState = () => {
      activeRoute = routeFromPath(window.location.pathname);
      mobileNavOpen = false;
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && mobileNavOpen) {
        mobileNavOpen = false;
      }
    };

    const onStorage = (event: StorageEvent) => {
      if (event.key === 'rustops_theme') {
        applyTheme(event.newValue === 'light' ? 'light' : 'dark');
      }
    };

    window.addEventListener('popstate', onPopState);
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('storage', onStorage);
    void verifySession();

    return () => {
      window.removeEventListener('popstate', onPopState);
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('storage', onStorage);
      stopSharedEvents();
      closeAllEventStreams();
    };
  });
</script>

{#if authPhase === 'checking'}
  <div class="min-h-dvh flex items-center justify-center p-6">
    <div class="panel-card px-6 py-4 text-sm" style="color: var(--muted);">
      Checking session…
    </div>
  </div>
{:else if authPhase === 'error'}
  <div class="min-h-dvh flex items-center justify-center p-6">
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
  <div class="min-h-dvh flex flex-col lg:flex-row">
    <!-- Mobile & Tablet Sticky Header (< lg) -->
    <header class="mobile-topbar sticky top-0 z-30 flex items-center justify-between gap-3 border-b px-4 h-14 lg:hidden">
      <div class="flex items-center gap-2.5 min-w-0">
        <button
          type="button"
          class="btn-secondary inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg"
          aria-label="Open navigation menu"
          aria-expanded={mobileNavOpen}
          aria-controls="primary-sidebar"
          onclick={() => (mobileNavOpen = true)}
        >
          <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true">
            <path d="M4 7h16M4 12h16M4 17h16" />
          </svg>
        </button>

        <div class="flex items-center gap-2 min-w-0">
          <span
            class="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded text-[11px] font-bold"
            style="background-color: var(--accent); color: var(--accent-text);"
            aria-hidden="true"
          >
            RO
          </span>
          <span class="text-sm font-semibold truncate">{ROUTE_TITLES[activeRoute]}</span>
        </div>
      </div>

      <div class="flex items-center gap-2 shrink-0">
        {#if updateInfo?.update_available}
          <button
            type="button"
            class="rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap"
            style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
            onclick={() => navigate('overview')}
          >
            {updateInfo.latest_tag} ↑
          </button>
        {/if}
        <button
          type="button"
          class="btn-secondary inline-flex h-9 w-9 items-center justify-center rounded-lg"
          onclick={toggleTheme}
          aria-label={theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
        >
          {#if theme === 'dark'}
            <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <circle cx="12" cy="12" r="4" />
              <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
            </svg>
          {:else}
            <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M21 12.79A9 9 0 1111.21 3 7 7 0 0021 12.79z" />
            </svg>
          {/if}
        </button>
      </div>
    </header>

    <!-- Mobile Drawer Backdrop -->
    <div
      class={`drawer-backdrop fixed inset-0 z-40 lg:hidden ${
        mobileNavOpen ? 'opacity-100 pointer-events-auto' : 'opacity-0 pointer-events-none'
      }`}
      aria-hidden="true"
      onclick={() => (mobileNavOpen = false)}
    ></div>

    <!-- Single Responsive Sidebar (Slide-over Drawer on < lg, Sticky Rail on lg+) -->
    <aside
      id="primary-sidebar"
      class={`drawer-panel fixed inset-y-0 left-0 z-50 w-72 max-w-[85vw] border-r flex flex-col justify-between lg:sticky lg:top-0 lg:z-auto lg:h-dvh lg:w-64 lg:shrink-0 lg:translate-x-0 ${
        mobileNavOpen ? 'translate-x-0 shadow-2xl' : '-translate-x-full'
      }`}
    >
      <div class="flex flex-col min-h-0 flex-1">
        <!-- Brand Header -->
        <div class="flex items-center justify-between gap-2 px-4 h-14 border-b shrink-0">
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
              <div class="text-[11px] mono-tabular" style="color: var(--muted);">
                v{updateInfo?.current_version ?? '2.5.1'}
              </div>
            </div>
          </div>

          <div class="flex items-center gap-1.5 shrink-0">
            {#if updateInfo?.update_available}
              <button
                type="button"
                class="rounded-full border px-2 py-0.5 text-[10px] font-medium whitespace-nowrap"
                style="background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);"
                onclick={() => navigate('overview')}
                title={`Update available: ${updateInfo.latest_tag}`}
              >
                {updateInfo.latest_tag} ↑
              </button>
            {/if}
            <button
              type="button"
              class="btn-secondary inline-flex h-8 w-8 items-center justify-center rounded-md lg:hidden"
              aria-label="Close navigation menu"
              onclick={() => (mobileNavOpen = false)}
            >
              <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true">
                <path d="M18 6L6 18M6 6l12 12" />
              </svg>
            </button>
          </div>
        </div>

        <!-- Grouped Scrollable Navigation -->
        <nav
          aria-label="Primary"
          class="flex-1 overflow-y-auto px-3 py-4 space-y-5"
          style="overscroll-behavior: contain;"
        >
          {#each NAV_GROUPS as group (group.title)}
            <div class="space-y-1">
              <div
                class="px-2.5 pb-1 text-[10px] font-semibold uppercase tracking-wider"
                style="color: var(--muted);"
              >
                {group.title}
              </div>
              {#each group.items as item (item.route)}
                <a
                  href={item.href}
                  onclick={(e) => {
                    e.preventDefault();
                    navigate(item.route);
                  }}
                  aria-current={activeRoute === item.route ? 'page' : undefined}
                  class="nav-link flex items-center gap-2.5 rounded-lg px-2.5 py-2 text-[13px] font-medium whitespace-nowrap"
                >
                  <svg
                    class="h-4 w-4 shrink-0 opacity-85"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.75"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    aria-hidden="true"
                  >
                    <path d={item.icon} />
                  </svg>
                  <span class="truncate">{item.label}</span>
                </a>
              {/each}
            </div>
          {/each}
        </nav>
      </div>

      <!-- Pinned Sidebar Footer -->
      <div class="p-3 border-t space-y-2.5 shrink-0">
        <div class="px-2 flex items-center justify-between gap-2 text-xs">
          <div class="flex items-center gap-2 min-w-0">
            <span
              class="h-2 w-2 rounded-full shrink-0"
              title={`Live events: ${sseStatus}`}
              style={`background-color: ${
                sseStatus === 'connected'
                  ? 'var(--ok)'
                  : sseStatus === 'reconnecting'
                    ? 'var(--warn)'
                    : 'var(--muted)'
              };`}
            ></span>
            <span class="font-medium truncate min-w-0" title={user.username}>{user.username}</span>
          </div>
          <span
            class="rounded px-1.5 py-0.5 text-[10px] border whitespace-nowrap shrink-0 uppercase tracking-wide"
            style="background-color: var(--surface-elevated); color: var(--muted);"
          >
            {user.role}
          </span>
        </div>

        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn-secondary flex-1 rounded-lg px-2.5 py-1.5 text-xs font-medium whitespace-nowrap"
            onclick={toggleTheme}
            aria-label={theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
          >
            {theme === 'dark' ? 'Light theme' : 'Dark theme'}
          </button>
          <button
            type="button"
            class="btn-secondary flex-1 rounded-lg px-2.5 py-1.5 text-xs font-medium whitespace-nowrap disabled:opacity-60"
            onclick={handleSignOut}
            disabled={signingOut}
          >
            {signingOut ? 'Signing out…' : 'Sign out'}
          </button>
        </div>
      </div>
    </aside>

    <!-- Main Workspace Viewport -->
    <main class="flex-1 min-w-0 px-4 py-5 sm:px-6 lg:px-8 lg:py-7 max-w-6xl w-full mx-auto">
      {#if activeRoute === 'overview'}
        <Overview
          onNavigate={navigate}
          {subscribeSse}
          {updateInfo}
          onUpdateInfo={(next) => (updateInfo = next)}
        />
      {:else if activeRoute === 'projects'}
        <Projects
          {subscribeSse}
          onOpenCredentials={() => navigate('credentials')}
          onOpenDatabases={() => navigate('databases')}
        />
      {:else if activeRoute === 'credentials'}
        <Credentials />
      {:else if activeRoute === 'discovery'}
        <Discovery {subscribeSse} />
      {:else if activeRoute === 'services'}
        <Services {subscribeSse} />
      {:else if activeRoute === 'databases'}
        <Databases />
      {:else if activeRoute === 'volumes'}
        <Volumes />
      {:else if activeRoute === 'topology'}
        <Topology />
      {:else if activeRoute === 'monitoring'}
        <Monitoring />
      {:else if activeRoute === 'alerts'}
        <Alerts />
      {:else if activeRoute === 'supervisor'}
        <Supervisor {subscribeSse} />
      {:else if activeRoute === 'deployments'}
        <Deployments {subscribeSse} />
      {:else if activeRoute === 'backups'}
        <Backups />
      {:else if activeRoute === 'domains'}
        <Domains />
      {:else if activeRoute === 'cron'}
        <CronJobs />
      {:else if activeRoute === 'jobs'}
        <Jobs {sseStatus} {subscribeSse} />
      {:else}
        <Audit {subscribeSse} />
      {/if}
    </main>
  </div>
{/if}
