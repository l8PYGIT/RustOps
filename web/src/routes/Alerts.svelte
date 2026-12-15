<script lang="ts">
  import { onMount } from 'svelte';
  import {
    createNotificationChannel,
    deleteNotificationChannel,
    dispatchTestAlert,
    formatTimestamp,
    isAbortError,
    listAlertsAndChannels,
    type AlertEventView,
    type NotificationChannelView,
  } from '../lib/api';

  let loading = $state(true);
  let errorMessage = $state<string | null>(null);
  let feedback = $state<{ kind: 'ok' | 'err'; text: string } | null>(null);

  let channels = $state<NotificationChannelView[]>([]);
  let alerts = $state<AlertEventView[]>([]);
  let supportedEvents = $state<string[]>([]);

  // New channel form
  let name = $state('');
  let kind = $state<'telegram' | 'discord' | 'webhook' | 'email'>('telegram');
  let minSeverity = $state<'info' | 'warning' | 'critical'>('warning');
  let cooldownSecs = $state(300);
  let botToken = $state('');
  let chatId = $state('');
  let webhookUrl = $state('');
  let smtpUrl = $state('');
  let emailFrom = $state('');
  let emailTo = $state('');
  let creating = $state(false);
  let testing = $state(false);

  let controller: AbortController | null = null;

  async function loadAll() {
    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    loading = true;
    errorMessage = null;
    try {
      const res = await listAlertsAndChannels(ctrl.signal);
      if (ctrl.signal.aborted) return;
      channels = res.channels;
      alerts = res.alerts;
      supportedEvents = res.supported_events;
    } catch (err) {
      if (isAbortError(err)) return;
      errorMessage = err instanceof Error ? err.message : 'Failed loading alerts';
    } finally {
      if (controller === ctrl) loading = false;
    }
  }

  async function handleCreate(e: Event) {
    e.preventDefault();
    if (creating || !name.trim()) return;
    creating = true;
    feedback = null;
    const config: Record<string, string> =
      kind === 'telegram'
        ? { bot_token: botToken.trim(), chat_id: chatId.trim() }
        : kind === 'discord'
          ? { webhook_url: webhookUrl.trim() }
          : kind === 'webhook'
            ? { url: webhookUrl.trim() }
            : { smtp_url: smtpUrl.trim(), from: emailFrom.trim(), to: emailTo.trim() };

    try {
      await createNotificationChannel({
        name: name.trim(),
        kind,
        enabled: true,
        min_severity: minSeverity,
        cooldown_secs: Number(cooldownSecs) || 300,
        events: supportedEvents,
        config,
      });
      name = '';
      botToken = '';
      chatId = '';
      webhookUrl = '';
      feedback = { kind: 'ok', text: 'Notification channel saved (encrypted at rest).' };
      await loadAll();
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Failed creating channel' };
    } finally {
      creating = false;
    }
  }

  async function handleDelete(id: string) {
    try {
      await deleteNotificationChannel(id);
      await loadAll();
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Delete failed' };
    }
  }

  async function handleTestDispatch() {
    if (testing) return;
    testing = true;
    feedback = null;
    try {
      const res = await dispatchTestAlert({
        event_type: 'deployment_succeeded',
        severity: 'warning',
        title: 'RustOps Test Notification',
        message: 'Verification alert triggered by operator.',
      });
      feedback = { kind: 'ok', text: `Test alert status: ${res.alert.delivery_status}` };
      await loadAll();
    } catch (err) {
      feedback = { kind: 'err', text: err instanceof Error ? err.message : 'Test alert failed' };
    } finally {
      testing = false;
    }
  }

  onMount(() => {
    void loadAll();
    return () => controller?.abort();
  });
</script>

<div class="space-y-6">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div>
      <h1 class="text-xl font-semibold tracking-tight">Alerts &amp; Notifications</h1>
      <p class="text-xs mt-1" style="color: var(--muted);">
        Configure Telegram, Discord, Webhook, and Email channels with deduplication, cooldown,
        severity filtering, and automatic recovery messages.
      </p>
    </div>
    <button
      type="button"
      class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-60"
      disabled={testing}
      onclick={handleTestDispatch}
    >
      {testing ? 'Sending…' : 'Send Test Alert'}
    </button>
  </div>

  {#if feedback}
    <div
      role={feedback.kind === 'err' ? 'alert' : 'status'}
      class="panel-card px-4 py-3 text-xs"
      style={feedback.kind === 'ok'
        ? 'border-color: var(--ok-border); background-color: var(--ok-bg); color: var(--ok);'
        : 'border-color: var(--err-border); background-color: var(--err-bg); color: var(--err);'}
    >
      {feedback.text}
    </div>
  {/if}

  <div class="grid grid-cols-1 lg:grid-cols-2 gap-5">
    <form class="panel-card p-5 space-y-3 text-xs" onsubmit={handleCreate}>
      <h2 class="text-sm font-semibold">Add Notification Channel</h2>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="space-y-1">
          <span style="color: var(--muted);">Channel Name</span>
          <input type="text" class="field-input" bind:value={name} placeholder="Ops Telegram" required />
        </label>
        <label class="space-y-1">
          <span style="color: var(--muted);">Provider</span>
          <select class="field-input" bind:value={kind}>
            <option value="telegram">Telegram Bot</option>
            <option value="discord">Discord Webhook</option>
            <option value="webhook">Generic HTTPS Webhook</option>
            <option value="email">Email (SMTP)</option>
          </select>
        </label>
        <label class="space-y-1">
          <span style="color: var(--muted);">Min Severity</span>
          <select class="field-input" bind:value={minSeverity}>
            <option value="info">Info</option>
            <option value="warning">Warning</option>
            <option value="critical">Critical</option>
          </select>
        </label>
        <label class="space-y-1">
          <span style="color: var(--muted);">Cooldown (secs)</span>
          <input type="number" min="0" max="86400" class="field-input mono-tabular" bind:value={cooldownSecs} />
        </label>
      </div>

      {#if kind === 'telegram'}
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="space-y-1">
            <span style="color: var(--muted);">Bot Token (encrypted)</span>
            <input type="password" class="field-input mono-tabular" bind:value={botToken} required />
          </label>
          <label class="space-y-1">
            <span style="color: var(--muted);">Chat ID</span>
            <input type="text" class="field-input mono-tabular" bind:value={chatId} required />
          </label>
        </div>
      {:else if kind === 'discord' || kind === 'webhook'}
        <label class="block space-y-1">
          <span style="color: var(--muted);">HTTPS Webhook URL (encrypted)</span>
          <input type="password" class="field-input mono-tabular" bind:value={webhookUrl} placeholder="https://..." required />
        </label>
      {:else}
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
          <label class="space-y-1">
            <span style="color: var(--muted);">SMTP URL</span>
            <input type="text" class="field-input mono-tabular" bind:value={smtpUrl} placeholder="smtps://mail.example.com" required />
          </label>
          <label class="space-y-1">
            <span style="color: var(--muted);">From</span>
            <input type="email" class="field-input" bind:value={emailFrom} required />
          </label>
          <label class="space-y-1">
            <span style="color: var(--muted);">To</span>
            <input type="email" class="field-input" bind:value={emailTo} required />
          </label>
        </div>
      {/if}

      <button
        type="submit"
        class="btn-primary rounded-md px-4 py-2 text-xs font-medium disabled:opacity-60"
        disabled={creating}
      >
        {creating ? 'Saving…' : 'Save Channel'}
      </button>
    </form>

    <div class="panel-card p-5 space-y-3 text-xs">
      <h2 class="text-sm font-semibold">Configured Channels ({channels.length})</h2>
      {#if loading}
        <p style="color: var(--muted);">Loading channels…</p>
      {:else if errorMessage}
        <p style="color: var(--err);">{errorMessage}</p>
      {:else if channels.length === 0}
        <p style="color: var(--muted);">No alert channels configured yet.</p>
      {:else}
        <div class="space-y-2">
          {#each channels as ch (ch.id)}
            <div class="flex items-center justify-between gap-2 rounded border px-3 py-2">
              <div>
                <div class="font-medium">{ch.name}</div>
                <div class="mono-tabular text-[11px]" style="color: var(--muted);">
                  {ch.kind} · min={ch.min_severity} · cooldown={ch.cooldown_secs}s · {ch.events.length} events
                </div>
              </div>
              <button
                type="button"
                class="btn-secondary rounded px-2 py-1 text-xs"
                style="border-color: var(--err-border); color: var(--err);"
                onclick={() => handleDelete(ch.id)}
              >
                Delete
              </button>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  </div>

  <div class="panel-card p-5 space-y-3 text-xs">
    <h2 class="text-sm font-semibold">Alert &amp; Recovery History ({alerts.length})</h2>
    {#if alerts.length === 0}
      <p style="color: var(--muted);">No alert events recorded yet.</p>
    {:else}
      <div class="space-y-2">
        {#each alerts as ev (ev.id)}
          <div class="flex flex-wrap items-center justify-between gap-2 rounded border px-3 py-2">
            <div class="space-y-0.5">
              <div class="flex items-center gap-2">
                <span
                  class="rounded-full border px-2 py-0.5 text-[10px] uppercase font-medium"
                  style={ev.state === 'resolved'
                    ? 'background-color: var(--ok-bg); border-color: var(--ok-border); color: var(--ok);'
                    : 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);'}
                >
                  {ev.state}
                </span>
                <span class="font-medium">{ev.title}</span>
                <span class="mono-tabular text-[11px]" style="color: var(--muted);">
                  ({ev.event_type} · {ev.severity})
                </span>
              </div>
              <div style="color: var(--muted);">{ev.message} — {ev.delivery_status}</div>
            </div>
            <span class="mono-tabular" style="color: var(--muted);">
              {formatTimestamp(ev.created_at)}
            </span>
          </div>
        {/each}
      </div>
    {/if}
  </div>
</div>
