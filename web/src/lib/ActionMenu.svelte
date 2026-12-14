<script lang="ts">
  import { onDestroy } from 'svelte';

  export interface ActionMenuItem {
    id: string;
    label: string;
    tone?: 'default' | 'warn' | 'danger';
    disabled?: boolean;
    dividerBefore?: boolean;
    onSelect: () => void;
  }

  interface Props {
    label: string;
    items: ActionMenuItem[];
    disabled?: boolean;
    compact?: boolean;
  }

  let { label, items, disabled = false, compact = false }: Props = $props();

  let open = $state(false);
  let triggerEl = $state<HTMLButtonElement | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);
  let menuTop = $state(0);
  let menuLeft = $state(0);
  let originX = $state(176);
  let flippedUp = $state(false);

  function positionMenu() {
    if (!triggerEl) return;
    const rect = triggerEl.getBoundingClientRect();
    const menuWidth = 188;
    const estHeight = Math.min(320, items.length * 36 + 16);
    const gap = 6;
    const vw = window.innerWidth;
    const vh = window.innerHeight;

    const spaceBelow = vh - rect.bottom;
    const shouldFlip = spaceBelow < estHeight + gap && rect.top > estHeight + gap;
    flippedUp = shouldFlip;

    const top = shouldFlip ? Math.max(8, rect.top - estHeight - gap) : rect.bottom + gap;
    const rawLeft = rect.right - menuWidth;
    const left = Math.max(8, Math.min(rawLeft, vw - menuWidth - 8));

    const triggerCenterX = rect.left + rect.width / 2;
    originX = Math.round(Math.max(12, Math.min(menuWidth - 12, triggerCenterX - left)));
    menuTop = top;
    menuLeft = left;
  }

  function closeMenu() {
    open = false;
  }

  function toggleMenu(e: MouseEvent) {
    e.stopPropagation();
    if (disabled) return;
    if (open) {
      closeMenu();
      return;
    }
    positionMenu();
    open = true;
  }

  function handleSelect(item: ActionMenuItem) {
    if (item.disabled) return;
    closeMenu();
    item.onSelect();
  }

  function handleWindowPointerDown(e: PointerEvent) {
    if (!open) return;
    const target = e.target as Node | null;
    if (
      target &&
      (triggerEl?.contains(target) || menuEl?.contains(target))
    ) {
      return;
    }
    closeMenu();
  }

  function handleWindowKeyDown(e: KeyboardEvent) {
    if (open && e.key === 'Escape') {
      e.preventDefault();
      closeMenu();
      triggerEl?.focus();
    }
  }

  function handleWindowScrollOrResize() {
    if (open) {
      closeMenu();
    }
  }

  $effect(() => {
    if (!open) return;
    window.addEventListener('pointerdown', handleWindowPointerDown, true);
    window.addEventListener('keydown', handleWindowKeyDown);
    window.addEventListener('scroll', handleWindowScrollOrResize, true);
    window.addEventListener('resize', handleWindowScrollOrResize);
    return () => {
      window.removeEventListener('pointerdown', handleWindowPointerDown, true);
      window.removeEventListener('keydown', handleWindowKeyDown);
      window.removeEventListener('scroll', handleWindowScrollOrResize, true);
      window.removeEventListener('resize', handleWindowScrollOrResize);
    };
  });

  onDestroy(() => {
    open = false;
  });

  function itemColor(tone?: 'default' | 'warn' | 'danger'): string {
    if (tone === 'danger') return 'color: var(--err);';
    if (tone === 'warn') return 'color: var(--warn);';
    return 'color: var(--text);';
  }
</script>

<button
  bind:this={triggerEl}
  type="button"
  class={`btn-secondary inline-flex items-center justify-center rounded-md font-medium disabled:opacity-60 ${
    compact ? 'h-7 w-7 text-xs' : 'h-8 w-8 text-sm'
  }`}
  aria-label={label}
  aria-haspopup="menu"
  aria-expanded={open}
  {disabled}
  onclick={toggleMenu}
>
  <span aria-hidden="true" class="leading-none tracking-widest">⋯</span>
</button>

{#if open}
  <div
    bind:this={menuEl}
    role="menu"
    aria-label={label}
    class="ro-menu"
    style={`top: ${menuTop}px; left: ${menuLeft}px; transform-origin: ${originX}px ${flippedUp ? '100%' : '0%'};`}
  >
    {#each items as item (item.id)}
      {#if item.dividerBefore}
        <div class="my-1 border-t" role="separator"></div>
      {/if}
      <button
        type="button"
        role="menuitem"
        class="ro-menu-item"
        style={itemColor(item.tone)}
        disabled={item.disabled}
        onclick={() => handleSelect(item)}
      >
        {item.label}
      </button>
    {/each}
  </div>
{/if}
