<script lang="ts">
  import type { Snippet } from 'svelte';

  interface Props {
    open: boolean;
    onClose: () => void;
    title: string;
    subtitle?: string | null;
    statusColor?: string | null;
    badge?: string | null;
    ariaLabel?: string;
    headerActions?: Snippet;
    tabs?: Snippet;
    children: Snippet;
  }

  let {
    open,
    onClose,
    title,
    subtitle = null,
    statusColor = null,
    badge = null,
    ariaLabel,
    headerActions,
    tabs,
    children,
  }: Props = $props();

  function handleWindowKeyDown(e: KeyboardEvent) {
    if (!open || e.key !== 'Escape') return;
    // Ignore Escape if a modal <dialog> is currently open on top of the drawer
    if (document.querySelector('dialog[open]')) return;
    e.preventDefault();
    onClose();
  }

  $effect(() => {
    if (!open) return;
    window.addEventListener('keydown', handleWindowKeyDown);
    return () => {
      window.removeEventListener('keydown', handleWindowKeyDown);
    };
  });
</script>

{#if open}
  <div class="rw-drawer-backdrop" role="presentation" onclick={onClose}></div>

  <aside
    class="rw-drawer flex flex-col"
    aria-label={ariaLabel ?? `${title} details`}
  >
    <div
      class="px-5 pt-4 pb-3 border-b space-y-3 shrink-0"
      style="border-color: var(--border);"
    >
      <div class="flex items-start justify-between gap-3">
        <div class="min-w-0 flex-1 space-y-1">
          <div class="flex flex-wrap items-center gap-2 min-w-0">
            {#if statusColor}
              <span
                class="h-2.5 w-2.5 rounded-full shrink-0"
                style={`background-color: ${statusColor};`}
                aria-hidden="true"
              ></span>
            {/if}
            <h2 class="text-base font-semibold mono-tabular tracking-tight truncate wrap-anywhere">
              {title}
            </h2>
            {#if badge}
              <span
                class="rounded px-1.5 py-0.5 text-[10px] font-medium whitespace-nowrap shrink-0"
                style="background-color: var(--surface-elevated); color: var(--muted);"
              >
                {badge}
              </span>
            {/if}
          </div>
          {#if subtitle}
            <div
              class="text-xs mono-tabular truncate"
              style="color: var(--muted);"
              title={subtitle}
            >
              {subtitle}
            </div>
          {/if}
        </div>

        <div class="flex items-center gap-1.5 shrink-0">
          {#if headerActions}
            {@render headerActions()}
          {/if}
          <button
            type="button"
            class="btn-secondary h-7 w-7 rounded-md inline-flex items-center justify-center text-xs shrink-0"
            aria-label="Close drawer"
            onclick={onClose}
          >
            <svg
              width="13"
              height="13"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              aria-hidden="true"
            >
              <path d="M4 4l8 8M12 4l-8 8" />
            </svg>
          </button>
        </div>
      </div>

      {#if tabs}
        <div class="-mb-3">
          {@render tabs()}
        </div>
      {/if}
    </div>

    <div class="p-5 overflow-y-auto flex-1 space-y-4 text-xs">
      {@render children()}
    </div>
  </aside>
{/if}
