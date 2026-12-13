<script lang="ts">
  import { onMount } from 'svelte';
  import {
    ApiClientError,
    createDomain,
    getSslStatus,
    isAbortError,
    listDomains,
    type DomainView,
  } from '../lib/api';

  type ViewState = 'loading' | 'error' | 'empty' | 'synced';

  let viewState = $state<ViewState>('loading');
  let domains = $state<DomainView[]>([]);
  let sslStatus = $state<{ certbot_available: boolean; detail: string } | null>(null);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  let newDomain = $state('');
  let newUpstream = $state('http://127.0.0.1:8000');
  let newSsl = $state(false);
  let submitting = $state(false);

  let activeController: AbortController | null = null;
  let loadSeq = 0;

  async function loadDomains(silent = false) {
    activeController?.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++loadSeq;

    if (!silent) {
      viewState = 'loading';
      errorMessage = null;
    }

    try {
      const [domRes, sslRes] = await Promise.all([
        listDomains(controller.signal),
        getSslStatus(controller.signal).catch(() => null),
      ]);
      if (seq !== loadSeq) return;
      domains = domRes.domains;
      sslStatus = sslRes;
      viewState = domRes.domains.length === 0 ? 'empty' : 'synced';
    } catch (err) {
      if (isAbortError(err) || seq !== loadSeq) return;
      if (err instanceof ApiClientError && err.status === 401) return;
      errorMessage = err instanceof Error ? err.message : 'Failed to load domains.';
      viewState = 'error';
    }
  }

  async function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    if (submitting) return;
    submitting = true;
    feedback = null;
    try {
      const res = await createDomain({
        domain: newDomain.trim(),
        upstream: newUpstream.trim(),
        ssl_enabled: newSsl,
      });
      feedback = {
        kind: 'ok',
        text: `Applied ${res.domain.domain} -> ${res.domain.upstream} (${res.reloaded ? 'Nginx reloaded' : 'saved'}).`,
      };
      newDomain = '';
      await loadDomains(true);
    } catch (err) {
      feedback = {
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to apply domain.',
      };
    } finally {
      submitting = false;
    }
  }

  onMount(() => {
    void loadDomains();
    return () => activeController?.abort();
  });
</script>

<section class="space-y-6" aria-labelledby="domains-heading">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <div>
      <h1 id="domains-heading" class="text-xl font-semibold tracking-tight">Domains & SSL</h1>
      <p class="text-sm mt-0.5" style="color: var(--muted);">
        Scoped Nginx includes validated with <code class="mono-tabular text-xs">nginx -t</code> and atomic rollback.
      </p>
    </div>

    <button
      type="button"
      class="btn-secondary rounded-md px-3 py-2 text-xs font-medium"
      onclick={() => loadDomains()}
    >
      Refresh
    </button>
  </header>

  {#if sslStatus}
    <div class="panel-card px-5 py-3.5 text-xs flex flex-wrap items-center justify-between gap-3">
      <div>
        <span class="font-medium">Certbot Renewal Audit:</span>
        <span class="ml-1.5 wrap-anywhere" style="color: var(--muted);">{sslStatus.detail}</span>
      </div>
      <span
        class="inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium whitespace-nowrap shrink-0"
        style={sslStatus.certbot_available
          ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
          : 'background-color: var(--surface-elevated); color: var(--muted);'}
      >
        {sslStatus.certbot_available ? 'Certbot Ready' : 'Certbot Not Installed'}
      </span>
    </div>
  {/if}

  <form class="panel-card p-5 grid grid-cols-1 md:grid-cols-4 gap-3 items-end" onsubmit={handleSubmit}>
    <div>
      <label for="domain-input" class="block text-xs font-medium mb-1" style="color: var(--muted);">Domain</label>
      <input
        id="domain-input"
        type="text"
        required
        placeholder="app.example.com"
        bind:value={newDomain}
        class="w-full rounded-md border px-3 py-2 text-base sm:text-xs"
        style="background-color: var(--bg); color: var(--text);"
      />
    </div>
    <div>
      <label for="upstream-input" class="block text-xs font-medium mb-1" style="color: var(--muted);">Loopback Upstream</label>
      <input
        id="upstream-input"
        type="text"
        required
        placeholder="http://127.0.0.1:8000"
        bind:value={newUpstream}
        class="w-full rounded-md border px-3 py-2 text-base sm:text-xs mono-tabular"
        style="background-color: var(--bg); color: var(--text);"
      />
    </div>
    <label class="inline-flex items-center gap-2 text-xs py-2 cursor-pointer">
      <input type="checkbox" bind:checked={newSsl} />
      <span>Enable existing Certbot SSL</span>
    </label>
    <button
      type="submit"
      class="btn-primary rounded-md px-3.5 py-2 text-xs font-medium disabled:opacity-60"
      disabled={submitting}
    >
      {submitting ? 'Validating…' : 'Apply Domain'}
    </button>
  </form>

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

  {#if viewState === 'loading'}
    <div class="panel-card p-6 space-y-3 animate-pulse" aria-busy="true">
      {#each [1, 2] as row (row)}
        <div class="h-8 rounded" style="background-color: var(--surface-elevated);"></div>
      {/each}
    </div>
  {:else if viewState === 'error'}
    <div role="alert" class="panel-card p-6 border" style="border-color: var(--err-border); background-color: var(--err-bg);">
      <h2 class="text-sm font-semibold" style="color: var(--err);">Unable to load domains</h2>
      <p class="mt-1 text-sm">{errorMessage}</p>
    </div>
  {:else if viewState === 'empty'}
    <div class="panel-card p-8 text-center space-y-2">
      <h2 class="text-base font-medium">No RustOps-managed domains yet</h2>
      <p class="text-sm" style="color: var(--muted);">
        Add a domain above to generate a validated, RustOps-scoped Nginx include without touching existing configs.
      </p>
    </div>
  {:else}
    <div class="panel-card overflow-hidden">
      <div class="table-scroll-region" role="region" aria-label="Domains table">
        <table class="w-full text-left border-collapse text-sm">
          <thead>
            <tr class="border-b text-xs uppercase tracking-wider" style="color: var(--muted); background-color: var(--surface-elevated);">
              <th class="py-3 px-4 font-medium">Domain</th>
              <th class="py-3 px-4 font-medium">Upstream</th>
              <th class="py-3 px-4 font-medium">SSL</th>
              <th class="py-3 px-4 font-medium">Config</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            {#each domains as d (d.id)}
              <tr class="table-row">
                <td class="py-3 px-4 whitespace-nowrap font-medium text-xs">{d.domain}</td>
                <td class="py-3 px-4 whitespace-nowrap mono-tabular text-xs">{d.upstream}</td>
                <td class="py-3 px-4 whitespace-nowrap text-xs">{d.ssl_enabled ? 'TLS' : 'HTTP'}</td>
                <td class="py-3 px-4 mono-tabular text-xs wrap-anywhere" style="color: var(--muted);">{d.config_path}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </div>
  {/if}
</section>
