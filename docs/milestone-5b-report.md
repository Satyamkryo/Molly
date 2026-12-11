# Milestone 5b report: UI rebuild and wiring

Branch `milestone-5b-ui`, from `milestone-5`. The plain test-harness UI is
gone; the app shell and every screen now follow `design/ui/` and
`design/design-system/`, and every control calls the Rust core. The
`.dc.html` runtime was not copied; screens were rebuilt in React with
design tokens only.

## Screenshots

Captured from the running window at a 1440x900 viewport (WebView2 CDP
`Page.captureScreenshot`; the window itself was also exercised through
`tauri:dev` earlier in the session). Data came from a seeded store
(`seed_m5b_showcase`, an ignored Rust test) holding the chest workspace
(messages, brief, reference card with two versions, a two-version GLB
asset, one pending job), a robot workspace, and saved profiles.

- `docs/screens/ui-main.png` — opening screen, connected state
- `docs/screens/ui-conversation.png` — brief card + reference card + running job card
- `docs/screens/ui-image-modal.png` — marked area, comment panel
- `docs/screens/ui-podium.png` — chest GLB in the podium, floating controls
- `docs/screens/ui-settings-models.png` — the three connection cards
- `docs/screens/ui-gallery.png` — All tab (1 image, 3 GLB versions)
- `docs/screens/ui-appearance.png` — Charcoal Teal selected
- `docs/screens/ui-appearance-light.png` — Ivory Orange (light) selected
- `docs/screens/ui-podium-full.png` — podium full view
- `docs/screens/ui-connect-a-model.png` — opening screen with no chat model connected
- `docs/screens/ui-main-900x600.png`, `ui-conversation-900x600.png`,
  `ui-podium-900x600.png`, `ui-settings-models-900x600.png` — minimum window size

Smoke tests run against the seeded store through the real UI: Export GLB
created `Worn-treasure-chest-v2.glb` in the Downloads folder with the
confirmation bar (file removed afterwards); theme choice survived
clearing the local cache and reloading (restored from the store).

## Per screen: what was built, and deviations from the designs

### App shell

Dark window (`--podium`), main area as an inset rounded panel, sidebar
with icon rail + chat list, the single soft-fade separator between rail
and list, podium toggle top-right. Fonts are bundled locally
(`src/assets/fonts/`, Instrument Sans 400/500/600 and JetBrains Mono
400/500/600, latin + latin-ext woff2, SIL OFL recorded in
`docs/dependency-licenses.md`); no remote loading, CSP unchanged.

- The design artboards draw 1px outlines on panels, cards and inputs.
  Per AGENTS.md ("no borders") and the brief's check, these are built
  with tone changes and shadows instead; the only `border` property in
  `src/` outside `src/design-system/` is `border: none`. The selected
  theme card is ringed with an inset accent shadow for the same reason.
- Sidebar width follows the artboards: 320px generally, 248px while the
  podium is open. The design's Filter icon became the collapse toggle
  (the design-system Sidebar note says "Collapsible"); Search is a real
  filter over the chat list. Chat rows show a status word only for the
  open chat (Running/Ready, computed from real state) — no invented
  statuses for other chats. Rename is on each row (hover/focus) and
  persists through a new `rename_workspace` command.

### Main / opening

Cube mark, "What would you like to make?", the two example chips, and
the two-tier floating composer (context row, + attach left, model
dropdown + round send right). Exactly per design, with these wirings:

- Example chips fill the composer and focus it (they do not send).
- The model dropdown lists real catalog models (vision-capable only)
  grouped by saved chat profile; picking one calls `set_chat_model`,
  which saves it on the profile and remembers that profile in the
  store, so replies use the choice.
- With no chat profile naming a model, the composer is replaced by the
  design's "Connect a model" card; typed drafts are kept in state.

### Conversation

User bubbles right, Molly's replies plain, confirmed brief summary
(For / Must have / Look / Preference), reference card, running job card
with Cancel, stop-reply while streaming, and a composer with + on the
field. Delivery rules from Milestone 3 are unchanged (card moves, draft
and caret survive job events).

- The brief card is summary-first like the design, with an Edit mode
  exposing the same validated fields the Milestone 3 card had (needed
  to wire brief editing). The "Confirmed" badge appears after "Make
  it" succeeds in this session.
- The reference card adds an Approve button and a version count
  (approve/revision wiring is required; the design puts approve only
  in the modal). Version numbering is now honest after reload: a new
  `list_image_card_versions` command returns every version of the
  card's asset.
- Job card: determinate bar only for real reported percent, otherwise
  the indeterminate slide; failures render through the design-system
  ConnectionBanner with a Settings action when the message is about a
  connection. Still-running jobs from the store are reconstructed as
  job cards on workspace load (new `list_jobs` command), so reopening
  a workspace during generation shows the card again.
- Reconnect banners: the core's reconnects happen inside provider
  calls and emit no event, so there is no live reconnect-attempt
  trigger to show yet; the banner component is used for job errors
  and connection notices.

### Image modal

Enlarged picture over the dark stage, comment panel on the right,
drag to mark an area (dashed region + numbered badge), Send to Molly,
Cancel, Esc closes.

- An "Approve this picture" button is included (required wiring; the
  design shows only Send/Cancel). Other versions are pills at the top
  and can be viewed/commented/approved individually. The info text
  says "This version stays available" instead of naming version 1.

### Podium

Viewport fills the panel; asset name and version/triangles meta float
top-left; version dropdown, full-view toggle and collapse float
top-right; Export GLB floats bottom-centre; axis gizmo bottom-right.
Full view takes the whole main area (Esc or the toggle leaves it).
Collapsing unmounts the viewer, as before.

- **Deviation (required): the design's "Rig" and "Clean up mesh"
  buttons and the rig-offer chat card are not built or shown** — they
  are later-spec features. The export row leaves layout room for them
  (noted in code).
- Milestone 5 controls the artboard doesn't show are kept, compactly:
  preset views (Iso/Front/Right/Top/Fit) above Export, and "Download
  the exact original" beside Export when not viewing version 1.
- The export-folder setting moved out of the podium footer into
  Settings → Models (the podium stays viewport-only, per design).
- The empty state is a solid tone block instead of the design's dashed
  outline (no-border rule). A viewer error boundary was added: a GLB
  that fails to load (found in testing: asset-protocol 403 for a store
  outside the allowed scope) previously unmounted the whole UI; now
  the podium shows a plain message and keeps its controls.

### Settings → Models

Three cards (vision language model / image generation / 3D asset
generation), each with provider name, connection type, URL/endpoint,
masked API key, model, Test connection and Save. Design provider lists
were placeholders and are replaced with the real supported kinds:

- Chat: "OpenAI-compatible endpoint" or "Local server" (same provider;
  the choice is stored in the profile options and sets the URL hint).
- Image: Molly service protocol (the workflow adapter cannot make
  pictures; the disabled option says so).
- 3D: Molly service protocol or workflow server adapter (with the
  existing optional workflow-file field).

Backend mapping: chat card = `chat` profile; the two generation cards
share `generation` profiles distinguished by a `role`
(image/model/both) saved in the profile's options JSON, resolved in
Rust (`resolve_image_profile` / `resolve_model_profile`, used by
reference-image and generation flows). A single legacy generation
profile answers for both cards and says so on each card. Each card
also has a Connection selector when saved connections exist, plus the
Milestone 2 tools (fetch models, add a model by hand, "What it takes",
delete with confirmation). Status badges are honest: Saved, Connected
(after a live test this session), Needs attention, Not connected.
Below the cards: Export folder setting and the per-conversation token
budget (moved from the old chat panel).

### Gallery

All images and 3D assets across workspaces from a new `list_gallery`
command, with All / Images / 3D assets tabs (filtering is unit-tested).
Image tiles are the real pictures; clicking opens the image modal in
its workspace. 3D tiles show a cube glyph, name/version caption and a
"3D" badge — no per-tile rendered thumbnails (deviation: the design
mock used illustration thumbnails; rendering every GLB on demand was
not wired). The bottom composer ("Describe something new") creates a
new chat and sends the text.

### Settings → Appearance

All eight themes as preview cards (each previewed with its own token
colours from `tokens.ts`). Picking applies immediately, persists to
the store (`theme` setting via `get_theme`/`set_theme`) and to the
local cache that `main.tsx` applies before first render; the stored
copy is restored on startup after the cache applies. Verified by
clearing the cache and reloading (Ivory Orange restored).

### Attach (+)

Every composer’s + and drag-and-drop import a picture for real: native
file picker (plugin-dialog) or browser file fallback, sent to a new
`import_reference_image` command that validates size/type, stores the
bytes as a new image version and creates a ready reference card that
joins the normal comment/approve flow.

### Keyboard / accessibility

Visible focus rings in the accent token, aria-labels on icon buttons,
Esc closes the modal and exits podium full view, Enter sends and
Shift+Enter inserts a newline (unit-tested), motion is disabled under
`prefers-reduced-motion`, and a screen-reader status region announces
exports and load failures.

### Measurement hooks

The Milestone 0 measurement script relied on the spike page’s
auto-load/chat/render sequence, which earlier milestones already
removed (pre-existing). The Rust measurement commands remain; the
viewer HUD (triangles/fps) now shows only in dev builds with
`?measure=1`. No measurement buttons exist in the shipped UI.

## Verification

- `npm run build` — pass
- `npm test` — pass (46 tests; added composer keys, theme
  apply/persist, sidebar contrast against tokens.json, sidebar
  filtering/selection, gallery building/filtering, podium toggle and
  workspace-reset tests)
- `cargo test` — pass (146 passed, 3 ignored: credential-manager smoke
  test and the two manual seed tests)
- `cargo clippy --all-targets -- -D warnings` — pass
- `cargo fmt --check` — pass
- No hardcoded hex/rgb outside `src/design-system/`; no `border`
  property except `none` (checked by grep).
- Screenshots above, inspected against the designs; differences fixed
  (composer row layout, podium control placement, sidebar truncation,
  image version badges, running-state leak across workspaces).
- End-to-end smoke tests in the running app: export created a real
  validated GLB in Downloads; theme persisted in the store across
  reload with the cache cleared.

## Review fix pass (m5b-fix1)

- **Sidebar contrast:** inactive chat names rendered in the UA default
  button colour (near-black on dark), because buttons do not inherit
  `color`. Buttons now inherit, and chat rows explicitly use
  `var(--ink-muted)`. A new test reads `design/design-system/tokens.json`
  and asserts `--ink-muted`, `--running` and `--ink` are all >= 4.5:1
  against the `--podium` sidebar background in all 8 themes (minima:
  ink-muted 5.25, running 4.53, ink 13.0), and that the generated
  `tokens.ts` copy matches. The sidebar "Ready" status uses `--ink`
  because the success token is 3.99:1 on the light theme's podium
  background; the word carries the state. All affected screenshots
  re-captured and checked.
- **Copy:** the reference card note now punctuates the stage sentence
  ("Reference image ready. Comment on it, …"). Every user-visible
  string in the new screens was re-read; no other missing-punctuation
  or duplicated-word cases were found.
- **Gizmo overlap:** the axis gizmo now sits higher in its corner
  (margin 196px from the bottom), clear of the preset/export rows at
  1440x900, in full view, and at 900x600 (where the preset row is
  hidden so the taller wrapped controls cannot reach it). The fit
  margin was raised (1.05 → 1.25, camera test updated) after the
  full-view fit cropped the model.
- **900x600 pass:** captured Main, Conversation, Podium and Settings
  at the minimum size. Fixed: sidebar becomes rail-only at <=1024px
  (its list would starve the panels), the chat/podium split shares the
  width (chat min 260px, podium basis 340px), and the podium preset
  row hides at small widths. No horizontal overflow at 900px
  (measured `scrollWidth == clientWidth` on each screen).
- **Connect-a-model state and podium full view:** captured and
  inspected (`ui-connect-a-model.png`, `ui-podium-full.png`); both
  match the designs, and the connect card's button navigates to
  Settings and back without losing the opening screen.

## Still unverified

- Live provider round-trips (chat streaming, generation, reference
  images, test-connection against real services): the seeded profiles
  point at localhost placeholders with nothing listening.
- Sending a chat message, confirming a brief, and commenting on an
  image against a live generation service (same reason); the UI paths
  are wired to the existing Milestone 2/3 commands, which have their
  own Rust-side tests with mock servers.
- The native attach picker dialog in the packaged app (the browser
  fallback path is code-complete but was not driven end-to-end).
- "Show in folder" (opens Explorer) was not clicked during smoke tests.
- A full screen-reader pass (labels/focus/live region are in place).
