<script lang="ts">
  import { onMount } from 'svelte';
  import ActionMenu, { type ActionMenuItem } from './ActionMenu.svelte';
  import {
    formatBytes,
    formatCount,
    formatUptime,
    type DomainView,
    type ProjectRuntimeService,
  } from './api';

  export interface StickyNote {
    id: string;
    x: number;
    y: number;
    text: string;
    color: 'amber' | 'blue' | 'emerald' | 'neutral';
  }

  interface NodePos {
    x: number;
    y: number;
  }

  interface SpatialBoardState {
    positions: Record<string, NodePos>;
    notes: StickyNote[];
  }

  interface Props {
    projectSlug: string;
    branchLabel: string;
    services: ProjectRuntimeService[];
    selectedServiceKey: string | null;
    busyKey: string | null;
    getServiceKey: (svc: ProjectRuntimeService) => string;
    getDomains: (svc: ProjectRuntimeService) => DomainView[];
    getInternalAddresses: (svc: ProjectRuntimeService) => string[];
    getMenuItems: (svc: ProjectRuntimeService) => ActionMenuItem[];
    onSelectService: (svc: ProjectRuntimeService) => void;
  }

  let {
    projectSlug,
    branchLabel,
    services,
    selectedServiceKey,
    busyKey,
    getServiceKey,
    getDomains,
    getInternalAddresses,
    getMenuItems,
    onSelectService,
  }: Props = $props();

  const GRID_STEP = 20;
  const CARD_W = 280;
  const CARD_H = 164;
  const NOTE_W = 220;
  const MIN_ZOOM = 0.5;
  const MAX_ZOOM = 1.5;

  let viewportEl = $state<HTMLDivElement | null>(null);
  let searchQuery = $state('');
  let viewMode = $state<'canvas' | 'list'>('canvas');

  // Viewport transform
  let panX = $state(32);
  let panY = $state(32);
  let zoom = $state(1);

  // Saved spatial state (per project in localStorage)
  let positions = $state<Record<string, NodePos>>({});
  let notes = $state<StickyNote[]>([]);

  // Active pointer interaction
  type DragState =
    | { kind: 'pan'; pointerId: number; startX: number; startY: number; origPanX: number; origPanY: number }
    | {
        kind: 'node';
        pointerId: number;
        serviceName: string;
        startX: number;
        startY: number;
        origX: number;
        origY: number;
        moved: boolean;
      }
    | {
        kind: 'note';
        pointerId: number;
        noteId: string;
        startX: number;
        startY: number;
        origX: number;
        origY: number;
        moved: boolean;
      };

  let drag = $state<DragState | null>(null);
  let activeDragNode = $derived(drag?.kind === 'node' ? drag.serviceName : null);
  let activeDragNote = $derived(drag?.kind === 'note' ? drag.noteId : null);

  function snap(val: number): number {
    return Math.round(val / GRID_STEP) * GRID_STEP;
  }

  function storageKey(slug: string): string {
    return `rustops:spatial-board:v2:${slug}`;
  }

  function computeColumnCount(count: number): number {
    const rect = viewportEl?.getBoundingClientRect();
    const availW = rect && rect.width > 0 ? rect.width : window.innerWidth;
    const availH = rect && rect.height > 0 ? rect.height : 560;
    const gapX = 32;
    const fitAt1x = Math.max(1, Math.floor((availW - 32 + gapX) / (CARD_W + gapX)));
    if (count <= fitAt1x) return Math.max(1, count);
    const aspect = Math.max(1.2, availW / Math.max(320, availH));
    const balanced = Math.ceil(Math.sqrt(count * aspect));
    return Math.min(6, Math.max(fitAt1x, Math.min(balanced, fitAt1x + 2)));
  }

  function defaultLayout(list: ProjectRuntimeService[]): Record<string, NodePos> {
    const out: Record<string, NodePos> = {};
    if (list.length === 0) return out;

    const maxCols = computeColumnCount(list.length);
    const depSet = new Set<string>();
    for (const s of list) {
      for (const d of s.depends_on) depSet.add(d);
    }

    const primaries = list.filter((s) => s.is_primary);
    const deps = list.filter((s) => !s.is_primary && depSet.has(s.service_name));
    const others = list.filter((s) => !s.is_primary && !depSet.has(s.service_name));

    // Order nodes logically: primaries -> dependencies -> remaining services
    const ordered = [...primaries, ...deps, ...others];

    const colStride = CARD_W + 32;
    const rowStride = CARD_H + 56;
    const cols = Math.max(1, Math.min(maxCols, ordered.length));

    ordered.forEach((svc, idx) => {
      const col = idx % cols;
      const row = Math.floor(idx / cols);
      out[svc.service_name] = {
        x: snap(20 + col * colStride),
        y: snap(20 + row * rowStride),
      };
    });
    return out;
  }

  function arrangeNotesBelowServices(
    servicePositions: Record<string, NodePos>,
    currentNotes: StickyNote[],
  ): StickyNote[] {
    if (currentNotes.length === 0) return currentNotes;
    const coords = Object.values(servicePositions);
    const maxServiceBottom =
      coords.length > 0 ? Math.max(...coords.map((p) => p.y)) + CARD_H + 24 : 20;
    const startY = snap(maxServiceBottom + 36);
    const availW = viewportEl?.getBoundingClientRect().width ?? 1120;
    const noteStrideX = NOTE_W + 28;
    const noteCols = Math.max(1, Math.min(6, Math.floor((availW - 48) / noteStrideX)));

    return currentNotes.map((note, idx) => ({
      ...note,
      x: snap(20 + (idx % noteCols) * noteStrideX),
      y: snap(startY + Math.floor(idx / noteCols) * 160),
    }));
  }

  function loadState(slug: string, list: ProjectRuntimeService[]) {
    const defaults = defaultLayout(list);
    try {
      const raw = localStorage.getItem(storageKey(slug));
      if (!raw) {
        positions = defaults;
        notes = [];
        return;
      }
      const parsed = JSON.parse(raw) as Partial<SpatialBoardState>;
      const savedPos = parsed.positions && typeof parsed.positions === 'object' ? parsed.positions : {};
      const merged: Record<string, NodePos> = {};
      for (const svc of list) {
        const p = savedPos[svc.service_name];
        if (p && typeof p.x === 'number' && typeof p.y === 'number') {
          merged[svc.service_name] = { x: p.x, y: p.y };
        } else {
          merged[svc.service_name] = defaults[svc.service_name] ?? { x: 20, y: 20 };
        }
      }
      positions = merged;
      notes = Array.isArray(parsed.notes)
        ? parsed.notes.filter(
            (n): n is StickyNote =>
              Boolean(n) &&
              typeof n.id === 'string' &&
              typeof n.x === 'number' &&
              typeof n.y === 'number' &&
              typeof n.text === 'string',
          )
        : [];
    } catch {
      positions = defaults;
      notes = [];
    }
  }

  function persistState() {
    try {
      const payload: SpatialBoardState = { positions, notes };
      localStorage.setItem(storageKey(projectSlug), JSON.stringify(payload));
    } catch {
      // Ignore storage quota/privacy mode errors
    }
  }

  function getPos(serviceName: string, idx: number): NodePos {
    return (
      positions[serviceName] ?? {
        x: snap(20 + (idx % 3) * 340),
        y: snap(20 + Math.floor(idx / 3) * 220),
      }
    );
  }

  // Ensure newly appearing services get default coordinates without overwriting existing ones
  $effect(() => {
    const slug = projectSlug;
    const list = services;
    if (!slug) return;
    // Auto-switch to list mode only when stress-testing huge unmanageable counts (>40)
    if (list.length > 40) {
      viewMode = 'list';
    }
    loadState(slug, list);
  });

  let onlineCount = $derived(services.filter((s) => s.state === 'running').length);

  // Search matching (highlights matches on board & filters in list mode)
  let trimmedQuery = $derived(searchQuery.trim().toLowerCase());

  function matchesSearch(svc: ProjectRuntimeService): boolean {
    if (!trimmedQuery) return true;
    const domains = getDomains(svc).map((d) => d.domain);
    const internals = getInternalAddresses(svc);
    const haystack = [
      svc.service_name,
      svc.container_name ?? '',
      svc.image ?? '',
      svc.state,
      ...domains,
      ...internals,
      ...svc.networks,
      ...svc.volumes.map((v) => `${v.source} ${v.destination}`),
    ]
      .join(' ')
      .toLowerCase();
    return haystack.includes(trimmedQuery);
  }

  let matchedCount = $derived(
    trimmedQuery ? services.filter((s) => matchesSearch(s)).length : services.length,
  );

  // Compute live SVG Bezier edges between services based on `depends_on`
  interface BoardEdge {
    id: string;
    from: string;
    to: string;
    path: string;
    midX: number;
    midY: number;
  }

  let edges = $derived.by<BoardEdge[]>(() => {
    const byName = new Map<string, number>();
    services.forEach((s, idx) => byName.set(s.service_name, idx));
    const list: BoardEdge[] = [];

    for (const svc of services) {
      const fromIdx = byName.get(svc.service_name);
      if (fromIdx === undefined) continue;
      const p1 = getPos(svc.service_name, fromIdx);

      for (const dep of svc.depends_on) {
        const toIdx = byName.get(dep);
        if (toIdx === undefined) continue;
        const p2 = getPos(dep, toIdx);

        // Choose nearest horizontal port anchors (right -> left or left -> right)
        const goRight = p2.x >= p1.x;
        const x1 = goRight ? p1.x + CARD_W : p1.x;
        const y1 = p1.y + CARD_H / 2;
        const x2 = goRight ? p2.x : p2.x + CARD_W;
        const y2 = p2.y + CARD_H / 2;
        const dx = Math.max(60, Math.abs(x2 - x1) * 0.45);
        const c1x = goRight ? x1 + dx : x1 - dx;
        const c2x = goRight ? x2 - dx : x2 + dx;

        list.push({
          id: `${svc.service_name}->${dep}`,
          from: svc.service_name,
          to: dep,
          path: `M ${x1} ${y1} C ${c1x} ${y1}, ${c2x} ${y2}, ${x2} ${y2}`,
          midX: (x1 + x2) / 2,
          midY: (y1 + y2) / 2,
        });
      }
    }
    return list;
  });

  // Canvas & Node Pointer Interactions
  function handleCanvasPointerDown(e: PointerEvent) {
    if (e.button !== 0 || drag) return;
    const target = e.target as HTMLElement | null;
    if (target?.closest('[data-board-interactive="true"]')) return;
    viewportEl?.setPointerCapture(e.pointerId);
    drag = {
      kind: 'pan',
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      origPanX: panX,
      origPanY: panY,
    };
  }

  function handleNodePointerDown(e: PointerEvent, svc: ProjectRuntimeService, idx: number) {
    if (e.button !== 0 || drag) return;
    const target = e.target as HTMLElement | null;
    if (target?.closest('button[aria-haspopup="menu"], a, input, textarea')) return;
    const pos = getPos(svc.service_name, idx);
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    drag = {
      kind: 'node',
      pointerId: e.pointerId,
      serviceName: svc.service_name,
      startX: e.clientX,
      startY: e.clientY,
      origX: pos.x,
      origY: pos.y,
      moved: false,
    };
  }

  function handleNotePointerDown(e: PointerEvent, note: StickyNote) {
    if (e.button !== 0 || drag) return;
    const target = e.target as HTMLElement | null;
    if (target?.closest('textarea, button')) return;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    drag = {
      kind: 'note',
      pointerId: e.pointerId,
      noteId: note.id,
      startX: e.clientX,
      startY: e.clientY,
      origX: note.x,
      origY: note.y,
      moved: false,
    };
  }

  function handlePointerMove(e: PointerEvent) {
    if (!drag || e.pointerId !== drag.pointerId) return;
    const dx = e.clientX - drag.startX;
    const dy = e.clientY - drag.startY;

    if (drag.kind === 'pan') {
      panX = drag.origPanX + dx;
      panY = drag.origPanY + dy;
      return;
    }

    if (!drag.moved && Math.hypot(dx, dy) > 4) {
      drag = { ...drag, moved: true };
    }
    if (!drag.moved) return;

    const worldDx = dx / zoom;
    const worldDy = dy / zoom;

    if (drag.kind === 'node') {
      positions = {
        ...positions,
        [drag.serviceName]: {
          x: drag.origX + worldDx,
          y: drag.origY + worldDy,
        },
      };
    } else if (drag.kind === 'note') {
      const targetId = drag.noteId;
      const nextX = drag.origX + worldDx;
      const nextY = drag.origY + worldDy;
      notes = notes.map((n) => (n.id === targetId ? { ...n, x: nextX, y: nextY } : n));
    }
  }

  function handlePointerUp(e: PointerEvent, clickedSvc?: ProjectRuntimeService) {
    if (!drag || e.pointerId !== drag.pointerId) return;
    const finished = drag;
    drag = null;

    if (finished.kind === 'node') {
      if (finished.moved) {
        const cur = positions[finished.serviceName];
        if (cur) {
          positions = {
            ...positions,
            [finished.serviceName]: { x: snap(cur.x), y: snap(cur.y) },
          };
          persistState();
        }
      } else if (clickedSvc) {
        onSelectService(clickedSvc);
      }
    } else if (finished.kind === 'note' && finished.moved) {
      notes = notes.map((n) =>
        n.id === finished.noteId ? { ...n, x: snap(n.x), y: snap(n.y) } : n,
      );
      persistState();
    }
  }

  function handleWheel(e: WheelEvent) {
    if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
      const factor = e.deltaY < 0 ? 1.08 : 0.92;
      setZoom(zoom * factor);
    }
  }

  function setZoom(next: number) {
    zoom = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, Math.round(next * 100) / 100));
  }

  function fitView() {
    if (!viewportEl) {
      panX = 32;
      panY = 32;
      zoom = 1;
      return;
    }
    const items: { x: number; y: number; w: number; h: number }[] = services.map((s, idx) => {
      const p = getPos(s.service_name, idx);
      return { x: p.x, y: p.y, w: CARD_W, h: CARD_H };
    });
    for (const n of notes) {
      items.push({ x: n.x, y: n.y, w: NOTE_W, h: 130 });
    }
    if (items.length === 0) {
      panX = 32;
      panY = 32;
      zoom = 1;
      return;
    }
    const minX = Math.min(...items.map((i) => i.x));
    const minY = Math.min(...items.map((i) => i.y));
    const maxX = Math.max(...items.map((i) => i.x + i.w));
    const maxY = Math.max(...items.map((i) => i.y + i.h));

    const rect = viewportEl.getBoundingClientRect();
    const pad = 48;
    const contentW = Math.max(200, maxX - minX);
    const contentH = Math.max(160, maxY - minY);
    const nextZoom = Math.max(
      MIN_ZOOM,
      Math.min(1, Math.min((rect.width - pad * 2) / contentW, (rect.height - pad * 2) / contentH)),
    );
    zoom = Math.round(nextZoom * 100) / 100;
    panX = Math.round((rect.width - contentW * zoom) / 2 - minX * zoom);
    panY = Math.round((rect.height - contentH * zoom) / 2 - minY * zoom);
  }

  function autoArrange() {
    const nextPositions = defaultLayout(services);
    positions = nextPositions;
    notes = arrangeNotesBelowServices(nextPositions, notes);
    persistState();
    fitView();
  }

  function focusMatchingNode() {
    if (!trimmedQuery || !viewportEl) return;
    const idx = services.findIndex((s) => matchesSearch(s));
    if (idx < 0) return;
    const pos = getPos(services[idx].service_name, idx);
    const rect = viewportEl.getBoundingClientRect();
    panX = Math.round(rect.width / 2 - (pos.x + CARD_W / 2) * zoom);
    panY = Math.round(rect.height / 2 - (pos.y + CARD_H / 2) * zoom);
  }

  // Freeform n8n-style Sticky Notes
  const NOTE_COLORS: StickyNote['color'][] = ['amber', 'blue', 'emerald', 'neutral'];

  function addStickyNote() {
    const nodeCoords = services.map((s, idx) => getPos(s.service_name, idx));
    const baseX = nodeCoords.length > 0 ? Math.min(...nodeCoords.map((p) => p.x)) : 40;
    const baseY =
      nodeCoords.length > 0 ? Math.max(...nodeCoords.map((p) => p.y)) + CARD_H + 28 : 40;
    const offset = (notes.length % 4) * 28;
    const next: StickyNote = {
      id: `note-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`,
      x: snap(baseX + offset),
      y: snap(baseY + (notes.length % 2) * 20),
      text: '',
      color: 'amber',
    };
    notes = [...notes, next];
    persistState();
  }

  function updateNoteText(id: string, text: string) {
    notes = notes.map((n) => (n.id === id ? { ...n, text } : n));
    persistState();
  }

  function cycleNoteColor(id: string) {
    notes = notes.map((n) => {
      if (n.id !== id) return n;
      const nextIdx = (NOTE_COLORS.indexOf(n.color) + 1) % NOTE_COLORS.length;
      return { ...n, color: NOTE_COLORS[nextIdx] };
    });
    persistState();
  }

  function deleteNote(id: string) {
    notes = notes.filter((n) => n.id !== id);
    persistState();
  }

  function noteColorStyle(color: StickyNote['color']): string {
    switch (color) {
      case 'amber':
        return 'background-color: color-mix(in srgb, var(--warn-bg) 75%, var(--surface)); border-color: var(--warn-border);';
      case 'blue':
        return 'background-color: color-mix(in srgb, var(--accent-soft) 75%, var(--surface)); border-color: var(--accent-border);';
      case 'emerald':
        return 'background-color: color-mix(in srgb, var(--ok-bg) 75%, var(--surface)); border-color: var(--ok-border);';
      default:
        return 'background-color: var(--surface-elevated); border-color: var(--border);';
    }
  }

  function stateDotColor(st: ProjectRuntimeService['state']): string {
    switch (st) {
      case 'running':
        return 'var(--ok)';
      case 'degraded':
      case 'drift':
      case 'starting':
      case 'restarting':
      case 'orphaned':
        return 'var(--warn)';
      case 'missing':
      case 'failed':
        return 'var(--err)';
      default:
        return 'var(--muted)';
    }
  }

  function shortImageLabel(image: string | null): string {
    if (!image) return '—';
    const parts = image.split('/');
    return parts[parts.length - 1] || image;
  }

  function memPercent(svc: ProjectRuntimeService): number | null {
    if (svc.stats.memory_bytes === null || !svc.stats.memory_limit_bytes) return null;
    return Math.min(100, Math.round((svc.stats.memory_bytes / svc.stats.memory_limit_bytes) * 100));
  }

  onMount(() => {
    // Give initial mount a gentle fit only if services overflow viewport
    const timer = setTimeout(() => {
      if (services.length > 0 && services.length <= 12) {
        fitView();
      }
    }, 30);
    return () => clearTimeout(timer);
  });
</script>

<!-- Top Board Bar (Branch pill, Search + Jump, Sticky Note button, Board/List toggle) -->
<div class="space-y-3">
  <div class="flex flex-wrap items-center justify-between gap-2.5 text-xs">
    <div class="flex flex-wrap items-center gap-2 min-w-0">
      <span
        class="inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] font-medium whitespace-nowrap"
        style="background-color: var(--surface); border-color: var(--border); color: var(--text);"
      >
        <span
          class="h-1.5 w-1.5 rounded-full shrink-0"
          style={`background-color: ${onlineCount > 0 ? 'var(--ok)' : 'var(--muted)'};`}
          aria-hidden="true"
        ></span>
        {branchLabel}
      </span>

      <span class="text-[11px] mono-tabular whitespace-nowrap" style="color: var(--muted);">
        {formatCount(onlineCount)}/{formatCount(services.length)} online
      </span>
    </div>

    <div class="flex flex-wrap items-center gap-2 flex-1 sm:flex-initial justify-end min-w-0">
      <!-- Search services / domains / internal addresses -->
      <div class="relative flex-1 sm:w-64 min-w-[11rem]">
        <svg
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
          class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2"
          style="color: var(--muted);"
          aria-hidden="true"
        >
          <circle cx="7" cy="7" r="4.5" />
          <path d="M10.5 10.5L14 14" />
        </svg>
        <input
          type="text"
          role="searchbox"
          bind:value={searchQuery}
          onkeydown={(e) => {
            if (e.key === 'Enter') focusMatchingNode();
          }}
          placeholder="Search services, domains, IPs…"
          aria-label="Search services on board"
          class="field-input h-8 !py-1 !pl-8 !pr-7 text-xs"
        />
        {#if searchQuery}
          <button
            type="button"
            class="absolute right-2 top-1/2 -translate-y-1/2 text-[11px] px-1 rounded"
            style="color: var(--muted);"
            aria-label="Clear board search"
            onclick={() => (searchQuery = '')}
          >
            ✕
          </button>
        {/if}
      </div>

      {#if viewMode === 'canvas'}
        <button
          type="button"
          class="btn-secondary h-8 rounded-md px-2.5 text-xs font-medium inline-flex items-center gap-1.5 whitespace-nowrap"
          onclick={addStickyNote}
        >
          <span aria-hidden="true">+</span>
          <span>Note</span>
        </button>
      {/if}

      <div
        class="inline-flex rounded-md border p-0.5 shrink-0"
        style="background-color: var(--surface); border-color: var(--border);"
        role="group"
        aria-label="Board view mode"
      >
        <button
          type="button"
          class="px-2.5 py-1 rounded text-[11px] font-medium transition-colors"
          style={viewMode === 'canvas'
            ? 'background-color: var(--surface-elevated); color: var(--text);'
            : 'color: var(--muted);'}
          aria-pressed={viewMode === 'canvas'}
          onclick={() => (viewMode = 'canvas')}
        >
          Canvas
        </button>
        <button
          type="button"
          class="px-2.5 py-1 rounded text-[11px] font-medium transition-colors"
          style={viewMode === 'list'
            ? 'background-color: var(--surface-elevated); color: var(--text);'
            : 'color: var(--muted);'}
          aria-pressed={viewMode === 'list'}
          onclick={() => (viewMode = 'list')}
        >
          Grid
        </button>
      </div>
    </div>
  </div>

  {#if viewMode === 'canvas'}
    <!-- Freeform Magnetic Canvas (Railway / n8n style) -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      bind:this={viewportEl}
      role="region"
      aria-label="Interactive spatial service board"
      class="spatial-viewport relative w-full rounded-2xl border overflow-hidden select-none"
      class:is-panning={drag?.kind === 'pan'}
      style={`height: min(68vh, 620px); min-height: 440px; border-color: var(--border); background-color: var(--bg); background-image: radial-gradient(color-mix(in srgb, var(--muted) 26%, transparent) 1px, transparent 1px); background-size: ${GRID_STEP * zoom}px ${GRID_STEP * zoom}px; background-position: ${panX}px ${panY}px;`}
      onpointerdown={handleCanvasPointerDown}
      onpointermove={handlePointerMove}
      onpointerup={(e) => handlePointerUp(e)}
      onpointercancel={(e) => handlePointerUp(e)}
      onwheel={handleWheel}
    >
      <!-- World Layer (transformed by panX, panY, zoom) -->
      <div
        class="spatial-world absolute top-0 left-0 origin-top-left"
        style={`transform: translate3d(${panX}px, ${panY}px, 0) scale(${zoom});`}
      >
        <!-- Live SVG Dependency Connector Lines -->
        <svg
          class="pointer-events-none absolute top-0 left-0 overflow-visible"
          width="1"
          height="1"
          aria-hidden="true"
        >
          <defs>
            <marker
              id="rw-arrow"
              viewBox="0 0 10 10"
              refX="8"
              refY="5"
              markerWidth="6"
              markerHeight="6"
              orient="auto-start-reverse"
            >
              <path d="M 1 2 L 8 5 L 1 8 z" fill="var(--muted)" opacity="0.7" />
            </marker>
          </defs>
          {#each edges as edge (edge.id)}
            <path
              d={edge.path}
              fill="none"
              stroke="var(--muted)"
              stroke-opacity="0.45"
              stroke-width="1.75"
              stroke-dasharray="5 5"
              marker-end="url(#rw-arrow)"
            />
          {/each}
        </svg>

        <!-- Freeform Sticky Notes (n8n / Miro style) -->
        {#each notes as note (note.id)}
          <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
          <div
            data-board-interactive="true"
            role="group"
            aria-label="Canvas sticky note"
            class="spatial-note absolute rounded-xl border shadow-lg flex flex-col"
            class:is-dragging={activeDragNote === note.id}
            style={`width: ${NOTE_W}px; transform: translate3d(${note.x}px, ${note.y}px, 0); ${noteColorStyle(note.color)}`}
            onpointerdown={(e) => handleNotePointerDown(e, note)}
            onpointermove={handlePointerMove}
            onpointerup={(e) => handlePointerUp(e)}
            onpointercancel={(e) => handlePointerUp(e)}
          >
            <div
              class="px-3 py-1.5 flex items-center justify-between gap-2 border-b cursor-grab active:cursor-grabbing"
              style="border-color: var(--border-subtle);"
            >
              <span class="text-[10px] font-semibold uppercase tracking-wider" style="color: var(--muted);">
                Note
              </span>
              <div class="flex items-center gap-1">
                <button
                  type="button"
                  class="h-5 w-5 rounded inline-flex items-center justify-center text-[10px] hover:opacity-100 opacity-70"
                  title="Change note color"
                  aria-label="Change note color"
                  onclick={() => cycleNoteColor(note.id)}
                >
                  ●
                </button>
                <button
                  type="button"
                  class="h-5 w-5 rounded inline-flex items-center justify-center text-[11px] hover:opacity-100 opacity-70"
                  title="Delete note"
                  aria-label="Delete note"
                  onclick={() => deleteNote(note.id)}
                >
                  ✕
                </button>
              </div>
            </div>
            <textarea
              rows="3"
              value={note.text}
              oninput={(e) => updateNoteText(note.id, (e.currentTarget as HTMLTextAreaElement).value)}
              placeholder="Write a note, port reminder, or ops checklist…"
              class="w-full bg-transparent px-3 py-2 text-xs focus:outline-none resize-y min-h-[4.5rem] select-text"
              style="color: var(--text);"
            ></textarea>
          </div>
        {/each}

        <!-- Freeform Draggable Service Nodes -->
        {#each services as svc, idx (getServiceKey(svc))}
          {@const key = getServiceKey(svc)}
          {@const pos = getPos(svc.service_name, idx)}
          {@const isSelected = selectedServiceKey === key}
          {@const isMatched = matchesSearch(svc)}
          {@const isDragging = activeDragNode === svc.service_name}
          {@const svcDomains = getDomains(svc)}
          {@const internals = getInternalAddresses(svc)}
          {@const pct = memPercent(svc)}
          {@const hasAttention = Boolean(
            svc.last_failure_reason || svc.drift_reasons.length > 0 || svc.oom_killed,
          )}

          <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
          <article
            data-board-interactive="true"
            data-service-node={svc.service_name}
            data-selected={isSelected ? 'true' : 'false'}
            class="rw-tile spatial-node absolute p-3.5 flex flex-col justify-between gap-2.5 cursor-grab active:cursor-grabbing"
            class:is-dragging={isDragging}
            class:is-dimmed={Boolean(trimmedQuery) && !isMatched}
            style={`width: ${CARD_W}px; min-height: ${CARD_H}px; transform: translate3d(${pos.x}px, ${pos.y}px, 0);`}
            onpointerdown={(e) => handleNodePointerDown(e, svc, idx)}
            onpointermove={handlePointerMove}
            onpointerup={(e) => handlePointerUp(e, svc)}
            onpointercancel={(e) => handlePointerUp(e)}
          >
            <!-- Node Header -->
            <div class="flex items-start justify-between gap-2 min-w-0">
              <div class="flex items-center gap-2.5 min-w-0 flex-1">
                <span
                  class="h-8 w-8 rounded-lg border inline-flex items-center justify-center shrink-0"
                  style={svc.is_primary
                    ? 'background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--accent);'
                    : svc.is_redis
                      ? 'background-color: var(--warn-bg); border-color: var(--warn-border); color: var(--warn);'
                      : 'background-color: var(--surface-elevated); border-color: var(--border); color: var(--muted);'}
                  aria-hidden="true"
                >
                  {#if svc.is_redis}
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                      <ellipse cx="12" cy="5" rx="9" ry="3" />
                      <path d="M3 5v14a9 3 0 0 0 18 0V5" />
                      <path d="M3 12a9 3 0 0 0 18 0" />
                    </svg>
                  {:else if svc.is_primary}
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                      <rect x="3" y="4" width="18" height="16" rx="3" />
                      <path d="M8 10l2.5 2-2.5 2" />
                      <path d="M13 14h3" />
                    </svg>
                  {:else}
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                      <circle cx="12" cy="12" r="3" />
                      <path d="M12 2v3m0 14v3M4.93 4.93l2.12 2.12m9.9 9.9 2.12 2.12M2 12h3m14 0h3M4.93 19.07l2.12-2.12m9.9-9.9 2.12-2.12" />
                    </svg>
                  {/if}
                </span>

                <div class="min-w-0 flex-1">
                  <div class="text-sm font-semibold mono-tabular truncate" title={svc.service_name}>
                    {svc.service_name}
                  </div>
                  <div
                    class="text-[11px] mono-tabular truncate"
                    style="color: var(--muted);"
                    title={svc.image ?? undefined}
                  >
                    {shortImageLabel(svc.image)}
                  </div>
                </div>
              </div>

              <ActionMenu
                label={`Actions for ${svc.service_name}`}
                items={getMenuItems(svc)}
                disabled={busyKey !== null}
                compact
              />
            </div>

            <!-- Public Domain & Internal Address Pills -->
            <div class="space-y-1.5 min-w-0">
              {#if svcDomains.length > 0}
                <div class="flex items-center gap-1.5 text-[11px] mono-tabular min-w-0">
                  <span
                    class="inline-flex items-center rounded px-1.5 py-0.5 border max-w-full truncate"
                    style="background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--accent);"
                    title={`${svcDomains[0].ssl_enabled ? 'https' : 'http'}://${svcDomains[0].domain}`}
                  >
                    <span class="truncate">{svcDomains[0].domain}</span>
                  </span>
                  {#if svcDomains.length > 1}
                    <span class="text-[10px] shrink-0" style="color: var(--muted);">
                      +{svcDomains.length - 1}
                    </span>
                  {/if}
                </div>
              {/if}

              <div class="flex flex-wrap items-center gap-1.5 text-[11px] mono-tabular min-w-0" style="color: var(--muted);">
                {#if internals.length > 0}
                  <span
                    class="rounded px-1.5 py-0.5 border truncate max-w-full"
                    style="background-color: var(--bg); border-color: var(--border);"
                    title={`Internal address: ${internals[0]}`}
                  >
                    {internals[0]}
                  </span>
                {/if}
                {#if hasAttention}
                  <span
                    class="rounded px-1.5 py-0.5 text-[10px] font-sans font-medium whitespace-nowrap shrink-0"
                    style="background-color: var(--warn-bg); color: var(--warn);"
                  >
                    {svc.oom_killed ? 'OOM' : 'Attention'}
                  </span>
                {/if}
              </div>
            </div>

            <!-- Node Footer -->
            <div
              class="pt-2.5 border-t flex items-center justify-between gap-2 text-xs min-w-0"
              style="border-color: var(--border-subtle);"
            >
              <span
                class="inline-flex items-center gap-1.5 font-medium capitalize min-w-0 truncate"
                style={`color: ${stateDotColor(svc.state)};`}
              >
                <span
                  class="h-2 w-2 rounded-full shrink-0"
                  style={`background-color: ${stateDotColor(svc.state)};`}
                  aria-hidden="true"
                ></span>
                <span class="shrink-0">{svc.state === 'running' ? 'Online' : svc.state}</span>
                <span class="font-normal mono-tabular truncate" style="color: var(--muted);">
                  · {formatUptime(svc.uptime_secs)}
                </span>
              </span>

              <span
                class="text-[11px] mono-tabular whitespace-nowrap shrink-0"
                style={pct !== null && pct >= 85 ? 'color: var(--err);' : 'color: var(--muted);'}
              >
                {svc.stats.memory_bytes !== null ? formatBytes(svc.stats.memory_bytes) : '—'}
              </span>
            </div>
          </article>
        {/each}
      </div>

      <!-- Search Match Pill (when filtering on canvas) -->
      {#if trimmedQuery}
        <div
          data-board-interactive="true"
          class="absolute top-3 left-3 z-20 rounded-lg border px-2.5 py-1 text-[11px] flex items-center gap-2"
          style="background-color: color-mix(in srgb, var(--surface) 92%, transparent); border-color: var(--border);"
        >
          {#if matchedCount === 0}
            <span style="color: var(--warn);">No services match "{searchQuery}"</span>
          {:else}
            <span class="mono-tabular">
              {matchedCount} {matchedCount === 1 ? 'match' : 'matches'}
            </span>
            <button
              type="button"
              class="underline font-medium"
              style="color: var(--accent);"
              onclick={focusMatchingNode}
            >
              Focus
            </button>
          {/if}
        </div>
      {/if}

      <!-- Bottom-Left n8n/Railway Floating Canvas Controls -->
      <div
        data-board-interactive="true"
        class="absolute bottom-3 left-3 z-20 inline-flex items-center gap-1 rounded-xl border p-1 shadow-lg"
        style="background-color: color-mix(in srgb, var(--surface) 90%, transparent); border-color: var(--border); backdrop-filter: blur(8px);"
        role="toolbar"
        aria-label="Canvas controls"
      >
        <button
          type="button"
          class="h-7 w-7 rounded-lg inline-flex items-center justify-center text-xs font-semibold hover:bg-[var(--surface-elevated)]"
          title="Zoom out"
          aria-label="Zoom out"
          onclick={() => setZoom(zoom - 0.1)}
        >
          −
        </button>
        <button
          type="button"
          class="h-7 px-2 rounded-lg text-[11px] mono-tabular font-medium hover:bg-[var(--surface-elevated)]"
          title="Reset zoom to 100%"
          onclick={() => setZoom(1)}
        >
          {Math.round(zoom * 100)}%
        </button>
        <button
          type="button"
          class="h-7 w-7 rounded-lg inline-flex items-center justify-center text-xs font-semibold hover:bg-[var(--surface-elevated)]"
          title="Zoom in"
          aria-label="Zoom in"
          onclick={() => setZoom(zoom + 0.1)}
        >
          +
        </button>
        <span class="h-4 w-px mx-0.5" style="background-color: var(--border);" aria-hidden="true"></span>
        <button
          type="button"
          class="h-7 px-2 rounded-lg text-[11px] font-medium hover:bg-[var(--surface-elevated)]"
          title="Fit all nodes in view"
          onclick={fitView}
        >
          Fit
        </button>
        <button
          type="button"
          class="h-7 px-2 rounded-lg text-[11px] font-medium hover:bg-[var(--surface-elevated)]"
          title="Auto-arrange nodes cleanly"
          onclick={autoArrange}
        >
          Arrange
        </button>
      </div>

      <!-- Subtle Drag Hint (bottom-right) -->
      <div
        class="pointer-events-none absolute bottom-3 right-3 z-10 hidden sm:block text-[10px] mono-tabular px-2 py-1 rounded-md"
        style="color: var(--muted); background-color: color-mix(in srgb, var(--bg) 78%, transparent);"
      >
        Drag canvas to pan · Drag nodes to snap · Click node to inspect
      </div>
    </div>
  {:else}
    <!-- Compact Grid Fallback (ideal for 40+ services or quick table scan) -->
    {@const filteredList = services.filter((s) => matchesSearch(s))}
    <div class="rw-canvas p-4 sm:p-5">
      {#if filteredList.length === 0}
        <div class="p-8 text-center space-y-2 text-xs">
          <div class="font-medium">No services match "{searchQuery}"</div>
          <button
            type="button"
            class="btn-secondary rounded-md px-3 py-1.5 text-xs font-medium"
            onclick={() => (searchQuery = '')}
          >
            Clear search
          </button>
        </div>
      {:else}
        <div class="rw-grid">
          {#each filteredList as svc (getServiceKey(svc))}
            {@const key = getServiceKey(svc)}
            {@const svcDomains = getDomains(svc)}
            {@const internals = getInternalAddresses(svc)}
            {@const pct = memPercent(svc)}
            <article
              class="rw-tile p-4 flex flex-col justify-between gap-3 min-w-0"
              data-selected={selectedServiceKey === key ? 'true' : 'false'}
            >
              <div class="flex items-start justify-between gap-2 min-w-0">
                <button
                  type="button"
                  class="min-w-0 flex-1 text-left"
                  onclick={() => onSelectService(svc)}
                >
                  <div class="text-sm font-semibold mono-tabular truncate">{svc.service_name}</div>
                  <div class="text-[11px] mono-tabular truncate" style="color: var(--muted);">
                    {shortImageLabel(svc.image)}
                  </div>
                </button>
                <ActionMenu
                  label={`Actions for ${svc.service_name}`}
                  items={getMenuItems(svc)}
                  disabled={busyKey !== null}
                  compact
                />
              </div>

              <button
                type="button"
                class="text-left space-y-2 min-w-0 w-full"
                onclick={() => onSelectService(svc)}
              >
                <div class="flex flex-wrap items-center gap-1.5 text-[11px] mono-tabular min-w-0">
                  {#if svcDomains.length > 0}
                    <span
                      class="rounded px-1.5 py-0.5 border truncate max-w-full"
                      style="background-color: var(--accent-soft); border-color: var(--accent-border); color: var(--accent);"
                    >
                      {svcDomains[0].domain}
                    </span>
                  {/if}
                  {#if internals.length > 0}
                    <span
                      class="rounded px-1.5 py-0.5 border truncate max-w-full"
                      style="background-color: var(--bg); border-color: var(--border); color: var(--muted);"
                    >
                      {internals[0]}
                    </span>
                  {/if}
                </div>

                <div
                  class="pt-2.5 border-t flex items-center justify-between gap-2 text-xs"
                  style="border-color: var(--border-subtle);"
                >
                  <span
                    class="inline-flex items-center gap-1.5 font-medium capitalize truncate"
                    style={`color: ${stateDotColor(svc.state)};`}
                  >
                    <span
                      class="h-2 w-2 rounded-full shrink-0"
                      style={`background-color: ${stateDotColor(svc.state)};`}
                    ></span>
                    {svc.state === 'running' ? 'Online' : svc.state} · {formatUptime(svc.uptime_secs)}
                  </span>
                  <span
                    class="text-[11px] mono-tabular shrink-0"
                    style={pct !== null && pct >= 85 ? 'color: var(--err);' : 'color: var(--muted);'}
                  >
                    {svc.stats.memory_bytes !== null ? formatBytes(svc.stats.memory_bytes) : '—'}
                  </span>
                </div>
              </button>
            </article>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .spatial-viewport {
    cursor: grab;
    touch-action: none;
  }

  .spatial-viewport.is-panning {
    cursor: grabbing;
  }

  .spatial-node {
    will-change: transform;
    z-index: 5;
  }

  .spatial-node.is-dragging {
    z-index: 30;
    border-color: var(--accent);
    box-shadow: 0 18px 44px rgba(0, 0, 0, 0.42);
  }

  .spatial-node.is-dimmed {
    opacity: 0.28;
    filter: saturate(0.4);
  }

  .spatial-note {
    will-change: transform;
    z-index: 6;
  }

  .spatial-note.is-dragging {
    z-index: 25;
    box-shadow: 0 16px 36px rgba(0, 0, 0, 0.36);
  }
</style>
