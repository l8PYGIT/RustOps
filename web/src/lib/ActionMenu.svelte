<script lang="ts">
  import { onDestroy, tick } from 'svelte';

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
  let originX = $state(180);
  let flippedUp = $state(false);

  function positionMenu() {
    if (!triggerEl) return;
    const rect = triggerEl.getBoundingClientRect();
    const menuWidth = 200;
    const dividerCount = items.filter((i) => i.dividerBefore).length;
    const estHeight = Math.min(340, items.length * 34 + dividerCount * 10 + 12);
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

  function enabledButtons(): HTMLButtonElement[] {
    if (!menuEl) return [];
    return [...menuEl.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)')];
  }

  function closeMenu(restoreFocus = false) {
    open = false;
    if (restoreFocus) {
      triggerEl?.focus();
    }
  }

  async function openMenu(focusFirst = false) {
    if (disabled) return;
    positionMenu();
    open = true;
    if (focusFirst) {
      await tick();
      enabledButtons()[0]?.focus({ preventScroll: true });
    }
  }

  function toggleMenu(e: MouseEvent) {
    e.stopPropagation();
    if (disabled) return;
    if (open) {
      closeMenu(false);
      return;
    }
    void openMenu(e.detail === 0);
  }

  function handleTriggerKeyDown(e: KeyboardEvent) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!open) {
        void openMenu(true);
      } else {
        const list = enabledButtons();
        const target = e.key === 'ArrowUp' ? list[list.length - 1] : list[0];
        target?.focus({ preventScroll: true });
      }
    }
  }

  function handleMenuKeyDown(e: KeyboardEvent) {
    if (!open) return;
    if (e.key === 'Tab') {
      closeMenu(false);
      return;
    }
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;

    const list = enabledButtons();
    if (list.length === 0) return;
    e.preventDefault();
    const activeIdx = list.indexOf(document.activeElement as HTMLButtonElement);
    let nextIdx = 0;
    if (e.key === 'Home') nextIdx = 0;
    else if (e.key === 'End') nextIdx = list.length - 1;
    else if (e.key === 'ArrowDown') nextIdx = activeIdx < 0 ? 0 : (activeIdx + 1) % list.length;
    else if (e.key === 'ArrowUp') nextIdx = activeIdx <= 0 ? list.length - 1 : activeIdx - 1;
    list[nextIdx]?.focus({ preventScroll: true });
  }

  function handleSelect(item: ActionMenuItem) {
    if (item.disabled) return;
    closeMenu(false);
    item.onSelect();
  }

  function handleWindowPointerDown(e: PointerEvent) {
    if (!open) return;
    const target = e.target as Node | null;
    if (target && (triggerEl?.contains(target) || menuEl?.contains(target))) {
      return;
    }
    closeMenu(false);
  }

  function handleWindowKeyDown(e: KeyboardEvent) {
    if (open && e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      closeMenu(true);
    }
  }

  function handleWindowScrollOrResize() {
    if (open) {
      closeMenu(false);
    }
  }

  $effect(() => {
    if (!open) return;
    window.addEventListener('pointerdown', handleWindowPointerDown, true);
    window.addEventListener('keydown', handleWindowKeyDown, true);
    window.addEventListener('scroll', handleWindowScrollOrResize, true);
    window.addEventListener('resize', handleWindowScrollOrResize);
    return () => {
      window.removeEventListener('pointerdown', handleWindowPointerDown, true);
      window.removeEventListener('keydown', handleWindowKeyDown, true);
      window.removeEventListener('scroll', handleWindowScrollOrResize, true);
      window.removeEventListener('resize', handleWindowScrollOrResize);
    };
  });

  onDestroy(() => {
    open = false;
  });

  function portalToBody(node: HTMLElement) {
    document.body.appendChild(node);
    return {
      destroy() {
        node.remove();
      },
    };
  }

  function itemColor(tone?: 'default' | 'warn' | 'danger'): string {
    if (tone === 'danger') return 'color: var(--err);';
    if (tone === 'warn') return 'color: var(--warn);';
    return 'color: var(--text);';
  }
</script>

<button
  bind:this={triggerEl}
  type="button"
  class={`btn-secondary inline-flex items-center justify-center rounded-md font-medium disabled:opacity-60 shrink-0 ${
    compact ? 'h-7 w-7 text-xs' : 'h-8 w-8 text-sm'
  }`}
  aria-label={label}
  aria-haspopup="menu"
  aria-expanded={open}
  {disabled}
  onpointerdown={(e) => e.stopPropagation()}
  onclick={toggleMenu}
  onkeydown={handleTriggerKeyDown}
>
  <svg width="15" height="15" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
    <circle cx="3" cy="8" r="1.25" />
    <circle cx="8" cy="8" r="1.25" />
    <circle cx="13" cy="8" r="1.25" />
  </svg>
</button>

{#if open}
  <div
    use:portalToBody
    bind:this={menuEl}
    role="menu"
    tabindex="-1"
    aria-label={label}
    class="ro-menu"
    style={`top: ${menuTop}px; left: ${menuLeft}px; transform-origin: ${originX}px ${flippedUp ? '100%' : '0%'};`}
    onkeydown={handleMenuKeyDown}
  >
    {#each items as item (item.id)}
      {#if item.dividerBefore}
        <hr class="my-1 border-0 border-t" style="border-color: var(--border);" aria-hidden="true" />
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
