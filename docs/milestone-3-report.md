# Molly Milestone 3 report (Conversation)

Date: 2026-12-11. Branch: `milestone-3` (created from `milestone-2`,
local only, **not pushed**). One OpenCode session only.

## What was built

1. **Brief** (`src-tauri/src/agents/brief.rs`, migration 4 `briefs`):
   small structured object (title, intended use, must-haves,
   preferences, style, materials, polygon target), validated and
   persisted per workspace. Main Chat proposes/updates it from
   validated structured output (one repair attempt, then the old
   brief is kept); the user sees and can edit the brief card before
   any generation. Ordinary chat never authorizes a generation —
   only the explicit **Make it** confirmation (`confirm_generation`)
   reads the brief, freezes a copy into the job params, and starts
   a durable job. Later chat edits never reach the frozen copy
   (tested).
2. **Roles** (`agents/roles.rs`): Main Chat, Artist and Creator as
   prompt templates plus handlers that validate structured output
   (unknown fields, injected instructions and malformed JSON are
   rejected; see also persona layer 3 below). The model may request
   only registered tools and only with explicit consent — in
   ordinary chat consent is always false and requests are refused
   and recorded, never executed. Only Main Chat speaks to the user;
   persona/disclosure rules and data-not-instructions framing are in
   every role prompt. Creator in this milestone builds the
   generation prompt and the core selects the path by capability
   (text-to-3D vs image-required); no visual review (Milestone 4).
   The persona output filter (8.5 layer 3) now sits on the streamed
   reply: configured model id, internal identifiers, settings keys,
   addresses and long copied instruction runs are blocked
   (split-token tested), with a plain safe sentence substituted.
3. **LLM scheduler** (`agents/scheduler.rs`): single priority queue
   over the one configured model (Main Chat > Artist > Creator),
   FIFO within a priority, priority only between requests — a
   running stream is never preempted. Tokens are counted per
   conversation and per job separately from GPU attempts (recorded
   in the store `usage` table as `llm_tokens`); the configurable
   per-conversation budget (`set_llm_token_budget`, persisted,
   composer-row control in the UI) refuses admission *before* it
   would be exceeded, with a plain explanation. Stopping a reply
   never cancels a generation (tested end to end).
4. **Delivery queue** (`agents/delivery.rs`): pure state machine in
   the core, injected `Clock`, fed by user-sent / reply-started /
   reply-ended-failed-stopped / job-event. Idle (incl. typing a
   draft) delivers now; awaiting first token holds in order;
   streaming updates progress in place and holds completions,
   errors, card moves and podium opening; reply end releases held
   events exactly once in arrival order, to the conversation/job
   they belong to. A finished reference image emits exactly one
   `card_moved` event (the UI splices the same card out and
   re-inserts it — moved, not copied).
5. **Image cards** (`agents/conversation.rs`, `image_cards` +
   `image_approvals` tables): the card appears when the Artist
   starts (silhouette animation, stage label, a percentage only
   when the service reports real progress — never invented, no LLM
   tokens for animation). Clicking opens a larger view; the user
   drags a rectangle, types a comment, and Main Chat hands the
   exact version + region + comment to the Artist. Localized edit
   only when the service supports region edits; otherwise the user
   is told other details may change and a new version is made —
   the previous version stays available and an edit request never
   approves the new image. Only a user-approved version is handed
   to Creator on the image path. One reference image per request
   through the image service profile (protocol; the workflow
   adapter cannot make reference pictures and says so).
6. **Chat UI** (`src/chat/reducer.ts`, `BriefCard.tsx`,
   `ImageModal.tsx`, `App.tsx`): pure reducer — draft/caret/focus
   survive any job event (the delivery path never touches the
   draft), nothing appears between the user message and the reply
   start, a Stop reply button distinct from Cancel job, the job
   status card ("3D generation running in background") updating in
   place, the composer showing only the chosen model's name.
   Design tokens only; no borders/rules, no hardcoded colors
   (grep-checked).
7. **Missing service**: the brief is preserved, the relevant
   Settings action is offered ("Open Settings → Models"), and no
   placeholder is ever shown as success (`confirm_generation`
   returns `missingService`/`needsReferenceImage` outcomes and
   starts nothing).
8. **Mock servers** (`src-tauri/src/testsupport/`): the chat mock
   now answers structured role calls with valid JSON and has a long
   slow-drip mode; the protocol mock gained an image-service mode
   (PNG results, real progress). No GPL/AGPL dependencies; vitest
   (MIT, dev-only) added for frontend tests and recorded in
   `docs/dependency-licenses.md` (regenerated: 554 Rust crates,
   169 npm packages; only the two pre-existing `r-efi` flag strings).

## Tests and verification

| Command | Result |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml` | **pass**: 109 passed, 1 ignored (real Credential Manager smoke test from M1) |
| Race tests (pure + end-to-end over the mock servers): image success + 3D error (a) idle/typing, (b) awaiting first token, (c) mid-stream; exactly once at the boundary, arrival order, right conversation/job, card moved not copied; stop-reply does not cancel the job | **pass** (`agents::conversation::tests::race_image_success_and_3d_error_at_every_boundary`, `stop_reply_…`, plus `agents::delivery` unit tests) |
| Scheduler priority/no-preemption, budget stop-and-explain, role validation (malformed + injected), unauthorized tool refusal, frozen brief, capability routing (text vs image-required), brief persistence, image edit keeps previous version unapproved, output filter | **pass** |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | **pass** |
| `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check` | **pass** |
| `npm test` (vitest) | **pass**: 6 tests (draft survival, card moved not copied, in-place progress, podium-on-delivery, nothing between user and reply, single brief + edit≠approval) |
| `npm run build` | **pass** (tsc + Vite; pre-existing chunk-size warning only) |
| `npm run tauri:dev` once, temp `MOLLY_HOME` | **pass**: Vite ready on 1420, window titled "Molly" appeared, temp store reached schema version 4, process tree terminated afterwards, no `molly.exe` left running |

## Remaining issues and unverified

- **No real deployment run**: no real chat key or GPU service was
  available in this session. All verification is against the
  in-process mock servers and scripted providers. Persona probes
  (Architecture 8.5 acceptance list) against a live model, and a
  real reference-image → approved → 3D flow, remain owed; the
  `deploy/` recipes stay NOT ACCEPTED.
- **Token counts are estimates** (chars/4) because the streamed
  provider responses used here carry no usage totals; admission
  uses the same estimator on the request. Counting is exact as a
  ledger, approximate as a bill.
- **Brief extraction is a second Main Chat call per turn** (the
  first streams the natural reply). It is counted against the same
  budget; if it fails or is malformed after one repair, the
  previous brief is kept and the turn still succeeds.
- **Creator fallback**: with no chat model or a failed Creator
  call, the generation prompt is built deterministically from the
  validated brief rather than failing the confirmed job.
- **Image approval state on reload**: approvals are authoritative
  server-side (`image_approvals`), but the UI does not restore the
  "approved" badge after a restart — the user re-approves before
  Make-it, which is safe (confirmation re-checks server-side).
- **Workflow-adapter profiles cannot make reference pictures**
  (protocol only); the UI explains and offers Settings.
- Not built (later milestones/specs): review loop and renderer
  checklist (M4), podium polish and export changes beyond what
  exists (M5), anything from the version 2 / Optional Features
  specs.

## Changed files

New: `src-tauri/src/agents/brief.rs`, `delivery.rs`, `scheduler.rs`,
`roles.rs`, `conversation.rs`,
`src-tauri/src/store/migrations/0004_conversation.sql`,
`src/chat/reducer.ts` (+ tests), `src/chat/BriefCard.tsx`,
`src/chat/ImageModal.tsx`, `docs/milestone-3-report.md`.

Modified: `AGENTS.md`, `docs/dependency-licenses.md`,
`scripts/list_licenses.py`, `package.json` / `package-lock.json`
(vitest, MIT), `src-tauri/src/lib.rs` (conversation commands, app
state), `src-tauri/src/store/mod.rs` (migration 4 + conversation
accessors), `src-tauri/src/agents/mod.rs`,
`src-tauri/src/agents/persona.rs` (output filter),
`src-tauri/src/testsupport/mod.rs` (structured replies, image
service mode), `src/App.tsx`, `src/agents/chat.ts`, `src/styles.css`.

Unchanged and intentionally not committed here: pre-existing
working-tree items that were present before this milestone started
(untracked `design/`, `doc/Architecture.md`,
`doc/Optional Features Spec.md`, `hello_world.rs`, and the modified
`doc/version 2 product spec.md`).
