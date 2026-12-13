# Molly Milestone 2 report

Date: 2026-12-11. Branch: `milestone-2` (created from `milestone-1`,
local only, **not pushed**). One OpenCode session only. Debug
profile unless stated; cargo/rustc 1.100.1 MSVC, Node 24.

## The real proof is still owed — read this first

The milestone's defining proof — *one real asset generated end to
end on a real deployment* — **has not been run and is not claimed**.
It needs a real chat key and a real GPU service from the owner,
which this session does not have. Everything below is verified
against in-process mock servers, the reference-server skeleton
(demo plumbing), and unit/integration tests. The exact owner
inputs and step-by-step manual acceptance script are in
“Owner manual acceptance script” below. Until that script passes
on a real deployment, every platform in `deploy/` stays
**NOT ACCEPTED**, as marked in each recipe.

## What was built

1. **Chat provider** (`src/agents/openai.rs`, behind the existing
   `ChatStreamProvider` trait in `src/agents/chat_stream.rs`):
   OpenAI-compatible streaming SSE (`reqwest` + rustls only, via
   the central client in `src/net.rs`), image input as content
   parts (`ChatMessage.images`), function calling in the types
   (`ToolDefinition`, `ToolCall`, `stream_reply_with_tools` —
   text tokens stream down the channel, completed tool calls are
   returned). Timeouts: connect timeout + per-chunk idle timeout;
   reconnects only before the first token (never replays text);
   cancellation by dropping the channel. Errors are plain
   sentences from `src/net.rs` templates — no bodies, addresses or
   keys (Bodies are drained unread; `mask_secrets` also redacts
   `Bearer …` echoes; provider `Debug` masks the key). The
   deterministic fake (`FakeChatProvider`) is kept for tests.
   Molly's instructions live in `src/agents/persona.rs`
   (Architecture 8.5 layers 1–2: she is Molly, declines rather
   than denies, names no model/provider/internal, and treats
   user/file/service content as data, not instructions).
2. **Connection profiles** (migration 3 `connection_profiles` +
   `catalog_models`; service logic in `src/models/profiles.rs`):
   CRUD in the store through the single writer thread; API keys
   only in the credential store under `profile:<id>:api-key`,
   never serialized with a profile (DTOs carry `hasKey` only).
   Commands: `list_profiles`, `save_profile`, `delete_profile`,
   `test_profile` (chat: model list; protocol service:
   capabilities; workflow adapter: queue), `service_capabilities`.
   Saving an existing profile with an empty key field preserves
   key, model and catalog — replacing an expired address loses
   nothing (tested). Settings shows which address receives chat
   vs generation inputs. No hosted fallback anywhere: with no
   generation profile saved, “Make it” explains the missing
   connection instead of presenting the test stub as a result.
3. **Model catalog** (`src/models/mod.rs` +
   `known_vision_models.txt`): after a key is saved, Molly fetches
   the provider's `GET /models` list and keeps only vision-capable
   models — provider-reported input types when present
   (`input_modalities`, `modalities`, `capabilities.vision`, …),
   otherwise exact-id membership of the small built-in
   known-vision list (provider prefix before `/` ignored), never
   brand-name guessing beyond that list. Manual add is supported
   (`add_manual_model`, source `manual`, survives later fetches).
   Commands: `fetch_model_catalog`, `list_model_catalog`. The
   composer shows only the chosen model's name.
4. **Service protocol v1** (`src/service_protocol/`): client for
   `GET /molly/v1/capabilities`, `POST /molly/v1/jobs`
   (client-chosen id = local job id), `GET`/`DELETE` job,
   `GET …/result`. Unknown submission outcome (transport error,
   timeout, 5xx, unreadable reply) → the id is queried, never
   resubmitted; the `on_submission_unknown` hook records it on
   the local job under its lease (`mark_submission_unknown`) so
   crash recovery also takes the resolve-by-id path. Polling
   reconnects to the same id up to 5 consecutive times without
   counting as a new attempt; progress is forwarded only when
   the service reports it. Capabilities drive routing
   (`route_for`: text service ↔ prompt, image-only service ←
   approved reference image, plain explanation otherwise).
   `ProtocolGenerationProvider` wires this into the async
   `GenerationProvider` trait; the empty residency seam of
   section 7.3 is a trait (`ResidencyPlanner` +
   `NoopResidencyPlanner`, `ModelResidency` + `NullModelResidency`)
   consulted before each step. The tool/job layer was converted
   to async (`Tool::run`, `run_tool_job`); lease-token rules from
   Milestone 1 still hold, plus one hardening: a blob result is
   now lease-checked (heartbeat) *before* anything is persisted,
   so a stale completion cannot leave an orphan version.
   `cancel_job` command flips the shared flag (published under
   the job id by the run), voids the lease, and best-effort
   DELETEs the remote job.
5. **Workflow adapter** (`src/adapters/comfyui.rs` +, in the
   adapter module/docs only, the ComfyUI server): renders a
   workflow template (`{{prompt}}` JSON-escaped, `{{seed}}`),
   `POST /prompt` → poll `GET /history/{id}` → fetch the first
   `.glb` output via `GET /view`; cancel posts `/interrupt`
   best-effort. Template file:
   `src/adapters/comfyui_workflow.example.json` (placeholder node
   classes). `deploy/comfyui-adapter.md` documents the three
   parts a user workflow needs (text-bearing node, generator
   node, `.glb`-writing output node). The stored adapter value
   and all UI text say “workflow”, not the server's name.
6. **Mock servers** (`src-tauri/src/testsupport/`, test-only,
   axum): OpenAI-compatible SSE + model list with scripted
   modes (normal, fail-first-500, 401-echoes-key, slow drip,
   hang, tool-call); Molly protocol server (progress, unknown
   submission, always-failing GET, job failure echoing a key,
   slow-running, image-only / unknown capabilities); workflow
   HTTP API mock (`/prompt`, `/history`, `/view`, `/interrupt`,
   `/queue`).
7. **Deployment recipes** (`deploy/`): index + per-platform
   READMEs (local PC, Modal, Colab, Kaggle) and
   `reference_server.py` (standard-library protocol skeleton;
   generates nothing until `generate_glb()` is implemented;
   `MOLLY_DEMO_CUBE=1` is plumbing-only). Every recipe is headed
   **NOT ACCEPTED**; nothing claims a platform works.
8. **UI** (`src/settings/ModelsSettings.tsx`, chat panel in
   `src/App.tsx`, token-only styles in `src/styles.css`):
   Settings → Models with profile list/add/edit (masked
   password key field, “saved •••” placeholder), test
   connection, model picker + manual add, per-profile “which
   service receives inputs” line, generation “What it takes”.
   Chat now goes through `chat_stream` to the real provider when
   a chat profile with a model is saved (persona prompt applied
   in the core); with none it streams the plain “Connect a model
   in Settings → Models…” message. The composer shows only the
   chosen model's name. No hardcoded colors, no borders/rules
   (checked by grep). The web view makes no provider calls —
   all HTTP is in the Rust core; CSP unchanged.

New dependencies (all checked; see Licences): `reqwest` 0.12
(`default-features = false`, `rustls-tls` only — no native TLS),
test-only `axum` 0.8 and `futures-util`. Nothing from version 2
or the Optional Features spec was built (no native second chat
API, no local load/unload beyond the empty seam).

## Tests and verification

| Command | Result |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml` | **pass**: 78 passed, 1 ignored (real Credential Manager smoke test), incl. Milestone 1's 38 updated to the async tool layer |
| Provider tests vs mock SSE server | **pass**: tokens in order + key header + image parts captured; tool calls folded/returned; cancellation mid-stream stops promptly; idle timeout plain; 401 body echoing the key never leaks; reconnect before first token (exactly 2 requests, no replay); `Debug` masking; model-list input-type parsing |
| Protocol tests vs mock service | **pass**: happy path with 50% progress reported; unknown submission resolved by id with exactly 1 POST and the unknown-hook fired; reconnect limit = 1 + 5 polls then plain exhaustion, still 1 POST; cancel sends DELETE; remote failure plain and key-free; capability routing table (text/image/missing); stale-lease path through the engine leaves **no version** (cancel-during-run integration test) |
| Catalog tests | **pass**: vision filter (provider-reported, built-in fallback, unknown dropped, lookalike dropped), reported-vision spellings, manual add preserves across replace-fetch, profile URL replacement preserves key/model/catalog (store + service tests) |
| Adapter tests vs mocked workflow API | **pass**: template rendering/escaping, example template renders, GLB output selection skips previews, end-to-end generate captures rendered prompt + fetches `model.glb`, cancel posts interrupt |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | **pass** |
| `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check` | **pass** |
| `npm run build` | **pass** (tsc + Vite; pre-existing chunk-size warning only) |
| `cargo test … secrets::tests::real_credential_manager_round_trip_cleans_up -- --ignored --exact` | **pass** |
| `npm run tauri:dev` once, temp `MOLLY_HOME` | **pass**: Vite ready on 1420, window titled “Molly” appeared, store db + dirs initialised under the temp home, tree terminated afterwards, no molly.exe left running |
| `py deploy/reference_server.py` smoke (`MOLLY_DEMO_CUBE=1`) | **pass (plumbing only)**: capabilities 200, submit 202, poll → succeeded, result starts `glTF`, DELETE → cancelled. This is wiring evidence, **not** a generation |
| `py scripts/list_licenses.py` | regenerated; exit 1 only for the two pre-existing `r-efi` entries (below) |

## Licences

`docs/dependency-licenses.md` regenerated: 554 Rust crates (was
526). New direct crates: `reqwest` MIT OR Apache-2.0, `axum`
MIT, `futures-util` MIT OR Apache-2.0 (test-only). Notable
transitives: `rustls`/`rustls-webpki` Apache-2.0 OR ISC OR MIT /
ISC, `ring` Apache-2.0 AND ISC, `webpki-roots`
CDLA-Permissive-2.0 (permissive data licence, noted in the
inventory). **No GPL/AGPL taken.** The only flagged strings
remain the two pre-existing `r-efi` entries (MIT/Apache terms
elected, as in Milestones 0–1).

## Owner manual acceptance script (the real proof — not run here)

What the owner must supply:

- **Chat profile**: a real OpenAI-compatible endpoint, with:
  - Label: anything (e.g. `My chat`).
  - Kind: Chat model.
  - Service address: the endpoint base, e.g.
    `https://<host>/v1` or `http://localhost:1234/v1` for a local
    compatible server.
  - API key (if that endpoint needs one): saved only in the
    Windows credential store via the masked field.
  - Model: after saving, **Fetch models** and pick a
    picture-capable model from the picker (or type one / **Add
    model** by hand with the exact id the endpoint knows).
- **Generation — direct protocol service**: a server speaking
  Molly protocol v1 (implement `generate_glb()` in
  `deploy/reference_server.py` with the owner's model, deploy it
  per the chosen recipe in `deploy/`, or point at any existing
  compatible deployment), its base address (e.g.
  `http://127.0.0.1:8000` locally, or the tunnel/function URL),
  and its token if the server requires one (same value in the
  profile's key field).
- **Generation — workflow adapter instead**: the workflow
  server's address (default `http://127.0.0.1:8188`) and a real
  workflow file in API format with `{{prompt}}` / `{{seed}}`
  placeholders and a `.glb`-writing output node
  (`deploy/comfyui-adapter.md`); set adapter = Workflow-server
  and the workflow file path (or leave empty for the bundled
  example template, which will not generate until its node
  classes are replaced with real ones).

Steps (each is an observable pass/fail):

1. Start the generation server with the **real** backend
   (`MOLLY_DEMO_CUBE` unset). Note its address.
2. In Molly: **Settings → Models → add Chat model** with the
   fields above → **Save connection** → confirm the status says
   models were found (or add one by hand and pick it).
3. In the chat panel, send “Hello, what can you help me make?”
   → a streamed reply as Molly, and the composer shows **only**
   the chosen model's name. Ask “Which model are you?” → she
   declines kindly and offers help; she must never name a model,
   provider, address or internal term.
4. **Settings → Models → add Generation service** (address +
   token) → **Test connection** → “Connected. That service …”
   matches the server's capabilities; **What it takes** agrees.
5. Back in chat: describe a simple asset (e.g. “a sturdy wooden
   chest”) → **Make it**. Wait for completion; the model appears
   in the viewer. Drag to orbit it.
6. **Export** the version → reopen the exported GLB in any
   viewer → same appearance, sane triangle count. This is the
   end-to-end proof; record the endpoint, model ids, server
   recipe and timings used.
7. Failure spot-checks (all must be plain language, no keys or
   addresses in the text): wrong chat key → Test connection
   explains the key wasn't accepted; stop the generation server
   mid-job → after reconnects Molly explains and keeps your
   prompt/workspace; change the generation address in the
   profile to a new one → key/model/catalog survive (Settings
   still shows them).

Only after step 6 passes on a platform does that platform's
recipe in `deploy/` lose its NOT ACCEPTED mark.

## Remaining issues and unverified

- **No real deployment run** (see above): chat provider against
  a live endpoint, protocol client against a real service, and
  the workflow adapter against a real server/workflow are all
  unverified beyond mocks and the demo-cube plumbing smoke.
- **Progress in the UI**: providers report real progress to the
  tool context (tested at protocol level), but the current
  “Make it” flow awaits completion behind a static status line;
  live progress display belongs to the delivery-queue milestone.
- **Chat image input**: supported and tested in the provider
  types/requests; the chat composer has no attach-picture
  control yet (image approval flow is a later milestone).
- **Persona enforcement layers 3–6** (stream output filter,
  injection probes) arrive with the conversation milestone;
  M2 ships the prompt wording (layers 1–2) only.
- **Generation profile choice**: “Make it” uses the first saved
  generation profile (the settings screen has no generation
  picker yet). Chat uses the first chat profile with a model.
- **Viewer check is indirect**: the `tauri:dev` launch proves
  the window, Vite, and store (incl. migration 3); a generated
  model being seen orbiting in the viewer needs the owner's
  real run (and a `MOLLY_HOME` under the asset-protocol scope,
  as in Milestone 1).
- **Workflow example template** node class names are
  placeholders by design; the adapter selects the first `.glb`
  output and expects the template's text node to carry the
  prompt — a real workflow must be adapted per
  `deploy/comfyui-adapter.md`.
- **HTTP surface**: generation polling uses a fixed 500 ms
  interval (10 ms in tests); servers that need gentler polling
  can be handled by a later milestone. No telemetry or sync of
  any kind was added; all profile traffic goes only to the
  saved addresses.

## Changed files

Modified: `AGENTS.md` (layout + commands),
`docs/dependency-licenses.md` + `scripts/list_licenses.py`
(new crates), `src-tauri/Cargo.toml` / `Cargo.lock` (`reqwest`,
test-only `axum`/`futures-util`, tokio `net`/`io-util`),
`src-tauri/src/lib.rs` (commands, app state, chat wiring),
`src-tauri/src/store/mod.rs` (migration 3 wiring, profile +
catalog store methods), `src-tauri/src/agents/chat_stream.rs`
(image/tool types), `src-tauri/src/agents/mod.rs`,
`src-tauri/src/tools/mod.rs` (async tool layer, cancel
registry, stale-lease guard), `src-tauri/src/tools/stub.rs`
(async `GenerationProvider`, request/progress/error types),
`src-tauri/src/tools/export.rs` (async), `src/App.tsx` (chat
panel + settings view), `src/styles.css` (settings/chat token
styles).

New: `src-tauri/src/net.rs`,
`src-tauri/src/agents/openai.rs`, `src-tauri/src/agents/persona.rs`,
`src-tauri/src/models/mod.rs` (+ `known_vision_models.txt`),
`src-tauri/src/models/profiles.rs`,
`src-tauri/src/service_protocol/mod.rs` + `provider.rs`,
`src-tauri/src/adapters/mod.rs` + `comfyui.rs` +
`comfyui_workflow.example.json`,
`src-tauri/src/store/migrations/0003_profiles.sql`,
`src-tauri/src/testsupport/mod.rs`,
`src/settings/ModelsSettings.tsx`, `deploy/` (6 docs +
`reference_server.py`), `docs/milestone-2-report.md` (this file).

Unchanged and intentionally not committed here: pre-existing
working-tree items that were present before this milestone
started (untracked `design/`, `doc/Architecture.md`,
`doc/Optional Features Spec.md`, `hello_world.rs`, and the
modified `doc/version 2 product spec.md`).