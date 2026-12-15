<script lang="ts">
  import { onMount } from 'svelte';
  import {
    applyProjectRedis,
    backupProjectRedis,
    formatBytes,
    formatCompactCount,
    formatCount,
    formatUptime,
    getProjectRedis,
    getProjectRedisMetrics,
    isAbortError,
    rotateProjectRedisPassword,
    testProjectRedis,
    type DetectedRedisServiceView,
    type ProjectRedisConfig,
    type ProjectView,
    type RedisEngine,
    type RedisMetricsSnapshot,
    type RedisMode,
  } from './api';

  interface Props {
    project: ProjectView;
  }

  let { project }: Props = $props();

  let loading = $state(true);
  let saving = $state(false);
  let testing = $state(false);
  let rotating = $state(false);
  let backingUp = $state(false);
  let loadingMetrics = $state(false);

  let config = $state<ProjectRedisConfig | null>(null);
  let detected = $state<DetectedRedisServiceView[]>([]);
  let metrics = $state<RedisMetricsSnapshot | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  // Wizard form fields
  let enabled = $state(false);
  let mode = $state<RedisMode>('dedicated');
  let engine = $state<RedisEngine>('redis');
  let image = $state('redis:7.4-alpine');
  let maxmemory = $state('64mb');
  let evictionPolicy = $state('allkeys-lru');
  let persistence = $state(false);
  let appendonly = $state(false);
  let envKey = $state('REDIS_URL');
  let required = $state(false);
  let unixSocketPath = $state('/run/rustops-redis/redis.sock');
  let externalUrl = $state('');

  let controller: AbortController | null = null;

  async function loadRedis() {
    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    loading = true;
    try {
      const res = await getProjectRedis(project.slug, ctrl.signal);
      if (ctrl.signal.aborted) return;
      config = res.config;
      detected = res.detected_compose_redis;
      if (res.config) {
        enabled = res.config.enabled;
        mode = res.config.mode;
        engine = res.config.engine;
        image = res.config.image;
        maxmemory = res.config.maxmemory;
        evictionPolicy = res.config.eviction_policy;
        persistence = res.config.persistence;
        appendonly = res.config.appendonly;
        envKey = res.config.env_key;
        required = res.config.required;
        unixSocketPath = res.config.unix_socket_path ?? '/run/rustops-redis/redis.sock';
      } else if (detected.length > 0) {
        const d = detected[0];
        enabled = true;
        mode = 'existing';
        engine = d.engine;
        image = d.image ?? 'redis:7.4-alpine';
        maxmemory = d.maxmemory ?? '64mb';
        evictionPolicy = d.eviction_policy ?? 'allkeys-lru';
        persistence = d.persistence_enabled;
        appendonly = d.appendonly;
        unixSocketPath = d.unix_socket_path ?? '/run/rustops-redis/redis.sock';
      }
    } catch (err) {
      if (isAbortError(err)) return;
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed loading Redis configuration',
      };
    } finally {
      if (controller === ctrl) loading = false;
    }
  }

  async function handleApply() {
    if (saving) return;
    saving = true;
    feedback = null;
    try {
      const res = await applyProjectRedis(project.slug, {
        enabled,
        mode,
        engine,
        image,
        connection: mode === 'unix' ? 'unix' : 'tcp',
        maxmemory,
        eviction_policy: evictionPolicy,
        persistence,
        appendonly,
        env_key: envKey,
        required,
        unix_socket_path: mode === 'unix' ? unixSocketPath : undefined,
        external_url: mode === 'external' ? externalUrl : undefined,
      });
      config = res.config;
      feedback = { kind: 'ok', text: res.detail };
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed applying Redis configuration',
      };
    } finally {
      saving = false;
    }
  }

  async function handleTest() {
    if (testing) return;
    testing = true;
    feedback = null;
    try {
      const res = await testProjectRedis(project.slug);
      feedback = {
        kind: res.reachable ? 'ok' : 'err',
        text: `${res.detail} (${res.latency_ms.toFixed(2)} ms)`,
      };
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Connection test failed' };
    } finally {
      testing = false;
    }
  }

  async function handleMetrics() {
    if (loadingMetrics) return;
    loadingMetrics = true;
    try {
      metrics = await getProjectRedisMetrics(project.slug);
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Failed fetching Redis metrics' };
    } finally {
      loadingMetrics = false;
    }
  }

  async function handleRotate() {
    if (rotating) return;
    rotating = true;
    try {
      const res = await rotateProjectRedisPassword(project.slug);
      feedback = { kind: 'ok', text: `${res.detail} (${res.env_key} updated)` };
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Rotation failed' };
    } finally {
      rotating = false;
    }
  }

  async function handleBackup() {
    if (backingUp) return;
    backingUp = true;
    try {
      const res = await backupProjectRedis(project.slug);
      feedback = { kind: 'ok', text: `Redis backup created: ${res.filename} (${formatBytes(res.size_bytes)})` };
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Backup failed' };
    } finally {
      backingUp = false;
    }
  }

  $effect(() => {
    const _slug = project.slug;
    if (_slug) {
      void loadRedis();
    }
  });

  onMount(() => () => controller?.abort());
</script>

<section class="panel-card p-5 space-y-4" aria-label="Native Managed Redis Wizard">
  <div class="flex flex-wrap items-start justify-between gap-3">
    <div>
      <h3 class="text-sm font-semibold">Redis &amp; Valkey Cache Wizard</h3>
      <p class="text-xs mt-0.5" style="color: var(--muted);">
        Private by default (no public host ports, no unrestricted command console). Supports existing
        Compose Redis, Dedicated, Shared (ACL + DB isolated), Unix socket, Valkey, and External URLs.
      </p>
    </div>
    <div class="flex flex-wrap items-center gap-1.5">
      <button
        type="button"
        class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
        disabled={testing}
        onclick={handleTest}
      >
        {testing ? 'Testing…' : 'Test Connection'}
      </button>
      <button
        type="button"
        class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
        disabled={loadingMetrics}
        onclick={handleMetrics}
      >
        {loadingMetrics ? 'Loading…' : 'Redis Metrics'}
      </button>
      {#if config && (config.mode === 'dedicated' || config.mode === 'shared')}
        <button
          type="button"
          class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
          disabled={rotating}
          onclick={handleRotate}
        >
          {rotating ? 'Rotating…' : 'Rotate Password'}
        </button>
        {#if config.persistence}
          <button
            type="button"
            class="btn-secondary rounded px-2.5 py-1 text-xs font-medium disabled:opacity-60"
            disabled={backingUp}
            onclick={handleBackup}
          >
            {backingUp ? 'Backing up…' : 'Backup Now'}
          </button>
        {/if}
      {/if}
    </div>
  </div>

  {#if detected.length > 0}
    <div
      class="rounded-md border px-3.5 py-2.5 text-xs space-y-1"
      style="border-color: var(--ok-border); background-color: var(--ok-bg);"
    >
      <div class="font-medium" style="color: var(--ok);">
        Existing Repository Redis Detected (Duplicate Provisioning Prevented)
      </div>
      {#each detected as d (d.service_name)}
        <div class="mono-tabular" style="color: var(--text);">
          Service <strong>{d.service_name}</strong> ({d.engine}, {d.image ?? 'image'}) —
          {d.connection === 'unix'
            ? `Unix socket ${d.unix_socket_path ?? ''}${d.tcp_disabled ? ' (TCP disabled)' : ''}`
            : 'Private TCP'},
          maxmemory={d.maxmemory ?? 'default'}, policy={d.eviction_policy ?? 'default'},
          persistence={d.persistence_enabled ? 'on' : 'off'}
        </div>
      {/each}
    </div>
  {/if}

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="rounded-md border px-3 py-2 text-xs"
      style={feedback.kind === 'ok'
        ? 'border-color: var(--ok-border); background-color: var(--ok-bg); color: var(--ok);'
        : 'border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);'}
    >
      {feedback.text}
    </div>
  {/if}

  {#if loading}
    <p class="text-xs" style="color: var(--muted);">Loading Redis configuration…</p>
  {:else}
    <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3 text-xs">
      <label class="space-y-1">
        <span style="color: var(--muted);">Mode</span>
        <select class="field-input" bind:value={mode}>
          <option value="existing">Existing repository Redis</option>
          <option value="dedicated">Dedicated managed container (private TCP)</option>
          <option value="unix">Dedicated Unix socket (TCP disabled)</option>
          <option value="shared">Shared managed Redis (ACL + DB isolated)</option>
          <option value="external">External Redis URL</option>
        </select>
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Engine</span>
        <select
          class="field-input"
          bind:value={engine}
          onchange={() => {
            image = engine === 'valkey' ? 'valkey/valkey:8-alpine' : 'redis:7.4-alpine';
          }}
        >
          <option value="redis">Redis</option>
          <option value="valkey">Valkey (Redis-compatible)</option>
        </select>
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Image</span>
        <input type="text" maxlength="200" class="field-input mono-tabular" bind:value={image} />
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Max Memory</span>
        <input type="text" maxlength="32" class="field-input mono-tabular" bind:value={maxmemory} placeholder="64mb" />
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Eviction Policy</span>
        <select class="field-input mono-tabular" bind:value={evictionPolicy}>
          <option value="allkeys-lru">allkeys-lru (cache)</option>
          <option value="volatile-lru">volatile-lru</option>
          <option value="allkeys-lfu">allkeys-lfu</option>
          <option value="noeviction">noeviction (queues/state)</option>
          <option value="volatile-ttl">volatile-ttl</option>
        </select>
      </label>

      <label class="space-y-1">
        <span style="color: var(--muted);">Env Variable Key</span>
        <input type="text" maxlength="64" class="field-input mono-tabular" bind:value={envKey} placeholder="REDIS_URL" />
      </label>

      {#if mode === 'unix'}
        <label class="space-y-1 sm:col-span-2">
          <span style="color: var(--muted);">Unix Socket Path</span>
          <input type="text" maxlength="255" class="field-input mono-tabular" bind:value={unixSocketPath} />
        </label>
      {/if}

      {#if mode === 'external'}
        <label class="space-y-1 sm:col-span-2">
          <span style="color: var(--muted);">External Redis URL (stored encrypted)</span>
          <input
            type="password"
            autocomplete="new-password"
            autocorrect="off"
            autocapitalize="none"
            spellcheck="false"
            data-1p-ignore
            data-lpignore="true"
            maxlength="512"
            class="field-input mono-tabular"
            bind:value={externalUrl}
            placeholder="rediss://user:pass@host:6379/0"
          />
        </label>
      {/if}
    </div>

    <div class="flex flex-wrap items-center gap-4 text-xs pt-1">
      <label class="inline-flex items-center gap-1.5">
        <input type="checkbox" bind:checked={enabled} />
        <span>Enabled</span>
      </label>
      <label class="inline-flex items-center gap-1.5">
        <input type="checkbox" bind:checked={persistence} />
        <span>Persistent mode (RDB)</span>
      </label>
      <label class="inline-flex items-center gap-1.5">
        <input type="checkbox" bind:checked={appendonly} disabled={!persistence} />
        <span>Enable AOF</span>
      </label>
      <label class="inline-flex items-center gap-1.5">
        <input type="checkbox" bind:checked={required} />
        <span>Required dependency (unchecked = Degraded on outage)</span>
      </label>

      <button
        type="button"
        class="btn-primary rounded-md px-3.5 py-1.5 text-xs font-medium ml-auto disabled:opacity-60"
        disabled={saving}
        onclick={handleApply}
      >
        {saving ? 'Applying…' : 'Apply Redis Configuration'}
      </button>
    </div>

    {#if metrics}
      <div class="pt-3 border-t space-y-2">
        <div class="text-xs font-semibold">
          Live Redis Metrics — <span class="mono-tabular">{metrics.container_name}</span>
        </div>
        <div class="grid grid-cols-2 sm:grid-cols-4 lg:grid-cols-6 gap-2.5 text-xs">
          <div class="rounded border p-2.5">
            <div class="text-[10px]" style="color: var(--muted);">Used / Peak / Max</div>
            <div class="mono-tabular font-medium">
              {formatBytes(metrics.used_memory_bytes)} / {formatBytes(metrics.peak_memory_bytes)} /
              {metrics.maxmemory_bytes > 0 ? formatBytes(metrics.maxmemory_bytes) : '∞'}
            </div>
          </div>
          <div class="rounded border p-2.5 min-w-0">
            <div class="text-[10px]" style="color: var(--muted);">Hit Ratio</div>
            <div class="mono-tabular font-medium">
              {Math.max(0, Math.min(100, metrics.hit_ratio)).toFixed(1)}%
            </div>
            <div
              class="text-[10px] mono-tabular truncate"
              title={`Hits: ${formatCount(metrics.keyspace_hits)} / Misses: ${formatCount(metrics.keyspace_misses)}`}
              style="color: var(--muted);"
            >
              {formatCompactCount(metrics.keyspace_hits)} hits / {formatCompactCount(metrics.keyspace_misses)} miss
            </div>
          </div>
          <div class="rounded border p-2.5 min-w-0">
            <div class="text-[10px]" style="color: var(--muted);">Clients / Ops/s</div>
            <div
              class="mono-tabular font-medium truncate"
              title={`${formatCount(metrics.connected_clients)} clients / ${formatCount(metrics.ops_per_sec)} ops/s`}
            >
              {formatCount(metrics.connected_clients)} / {formatCompactCount(metrics.ops_per_sec)}
            </div>
          </div>
          <div class="rounded border p-2.5 min-w-0">
            <div class="text-[10px]" style="color: var(--muted);">Evicted / Expired</div>
            <div
              class="mono-tabular font-medium truncate"
              title={`Evicted: ${formatCount(metrics.evicted_keys)} / Expired: ${formatCount(metrics.expired_keys)}`}
            >
              {formatCompactCount(metrics.evicted_keys)} / {formatCompactCount(metrics.expired_keys)}
            </div>
          </div>
          <div class="rounded border p-2.5 min-w-0">
            <div class="text-[10px]" style="color: var(--muted);">Frag / Latency</div>
            <div class="mono-tabular font-medium">
              {metrics.fragmentation_ratio.toFixed(2)}x / {metrics.ping_latency_ms.toFixed(2)}ms
            </div>
          </div>
          <div class="rounded border p-2.5">
            <div class="text-[10px]" style="color: var(--muted);">Uptime / Persist</div>
            <div class="mono-tabular font-medium">{formatUptime(metrics.uptime_secs)}</div>
            <div class="text-[10px] truncate" title={metrics.persistence_status} style="color: var(--muted);">
              {metrics.persistence_status}
            </div>
          </div>
        </div>
      </div>
    {/if}
  {/if}
</section>
