# RustOps UI Design Rules

Canonical UI/UX taste rules for the RustOps web panel (`web/`, Svelte 5 + Tailwind v4). Read this file before building or modifying any frontend component or route.

## Surfaces

- **Use the Railway design split across the panel: dot-grid canvas + tiles for infrastructure resources, clean single-line rows for operational tables, and a right-hand `SlideDrawer` for deep inspection.**
  Infrastructure resource views (`ProjectRuntimeServicesTab.svelte`, `StackCard.svelte` members, Standalone Projects in `Projects.svelte`, `Volumes.svelte`) use `.rw-canvas`, `.rw-grid`, and `.rw-tile` from `web/src/app.css` paired with `web/src/lib/SlideDrawer.svelte`. Operational lists (`Services.svelte`, `Domains.svelte`, `Supervisor.svelte`, `CronJobs.svelte`, `Databases.svelte`, `Credentials.svelte`, `Deployments.svelte`) use calm table rows paired with `SlideDrawer` and `ActionMenu`.
  Why: keeps primary views calm and scannable while surfacing full operational detail on demand without leaving the current page.
  <!-- 2026-12-15: "یدونه به سبک railway میتونی نشونم بدی" / "همشون و برو" -->

## Spacing & layout

- **Never render raw comma-separated technical arrays inline on cards or table rows.**
  Keep cards and table rows to high-signal identity, status, and primary endpoint pills. Move long technical lists (volumes, networks, published ports, digests, environment variables, build logs) into `web/src/lib/SlideDrawer.svelte` or native `<details>` disclosures with one item per row.
  Why: inline wrapped paragraphs of Docker paths and hashes make cards unreadable and incompatible with modern UI/UX.
  <!-- 2026-12-15: "خیلی از جاها اینجوریه متنا یتوهم و شلوغ و نامرتب" -->

- **Spatial board `Arrange` must size column counts from the live canvas width and aspect ratio (up to 6 columns on wide screens, never hardcoded to 2 columns), and always place sticky notes in a dedicated non-overlapping row below the lowest service node.**
  Implemented in `computeColumnCount` and `arrangeNotesBelowServices` inside `web/src/lib/SpatialServiceBoard.svelte`.
  Why: avoids wasting horizontal space on wide monitors when many services exist and prevents sticky notes from colliding with or hiding behind service cards.
  <!-- 2026-12-15: "نوت ها تو ارنج میرن تو سرویس ها و تو ارنج تعداد بالا بجای 2 ستونه سایز نمایشگر و در نظر بگیره برای ستون ها" -->

## Interaction

- **Never place more than 2 inline action buttons on any card or table row.**
  Place all secondary actions and all destructive actions inside `web/src/lib/ActionMenu.svelte` (`⋯`), separating destructive items behind a `<hr>` divider (`dividerBefore: true`, `tone: 'danger'`). `ActionMenu` portals its `[role="menu"]` to `document.body` so positioning remains exact inside transformed or `overflow: hidden` containers.
  Why: rows of 4–8 equal-weight buttons create visual clutter, high cognitive load, and accidental destructive clicks.
  <!-- 2026-12-15: "دکمه های زیاد اینا با ui ux و وب مدرن سازگار نیست" -->

- **Interactive service/architecture boards must be freeform 2D magnetic canvases (`SpatialServiceBoard.svelte`), never rigid HTML5 grid-reorder lists.**
  Provide pan and zoom on a dot-grid canvas, freeform pointer-driven node dragging with `20px` magnetic grid snapping, live SVG Bezier dependency connectors, freeform color-tinted draggable sticky notes (`+ Note`), search highlighting with jump-to-focus, and a `Canvas | Grid` toggle for large (>40) datasets.
  Why: matches the spatial mental model of magnetic whiteboards and node canvases like Railway and n8n.
  <!-- 2026-12-15: "این نوع تخته منظورم نبود منظورم مثل تخته های اهن ربایی و صفحه n8n و اینا بود" -->

## Copy

- **Always surface each runtime service's attached public domain(s) and copyable internal network address on both its node card and its inspector drawer.**
  Match public domains from `/api/v1/domains` (clickable `https://`/`http://` links with `Copy`) and derive copyable internal addresses (`service:port`, stack `network_alias:port`, Unix socket, or `127.0.0.1:host_port`).
  Why: operators need immediate one-click access to external URLs and internal service addresses without switching tabs.
  <!-- 2026-12-15: "فقط ادرس ها دامنه ها هم اضافه شه به توضیحات هر سرویس اگه داره ادرس داخخلیش" -->
