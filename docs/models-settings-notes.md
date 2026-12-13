# Settings → Models fixes (Meta API key session)

## Bug 1 — provider name lost, apparent duplicate

Root cause (frontend timing, not the backend): saving bumped the
card-remount nonce *before* `load()` refreshed the profile list,
so the card remounted against the old list (profile not found)
and its one-time `useState` initialisers captured blank fields.
The saved profile was fine — the Connection dropdown showed it
while the Provider field stayed empty, and a re-save from that
blank form looked like a second profile.

Fixes:

- `save()` merges the returned profile in immediately
  (`upsertProfile`, replace-by-id in `src/settings/modelsCatalog.ts`)
  and bumps the remount nonce only *after* `load()` completes.
- `SlotCard` now hydrates from the profile whenever the profile
  identity changes (`hydrateCardState`): a card that mounted
  blank against a not-yet-loaded list fills in from the saved
  profile; typing for the same profile is never clobbered.
- Nothing the user created is deleted; saving an existing
  profile still updates that same row (backend behaviour was
  already correct and is covered by profiles tests).

Verified live (screenshot below): typed `Meta`, saved, and the
Provider field still shows `Meta` with exactly one `Meta` entry
in the Connection dropdown.

## Bug 2 — provider lists models but reports no image support → zero shown

- `reported_vision` now also recognises modality arrays of
  objects (`{"type": "image"}` etc.), boolean switches
  (`supports_vision`, `image_input`, … at top level or inside
  `capabilities`), capability/input maps, and single-string
  modalities (`"text+image"`, `architecture.modality`, …).
  Output-only mentions never count as image input.
- New debug helper: with `MOLLY_DEBUG_MODEL_SHAPES=1`, each
  `/models` fetch prints one line per model with its id, sorted
  keys, and whitelisted modality/capability values only — no
  key, no headers (`models::model_list_shape_summary`, unit
  tested to not record unrelated values). To diagnose the live
  endpoint, run the app with that env var set and click Test
  connection; the log lines show the real spellings.
- All-unknown fallback (`models::catalog_from_raw`): when the
  provider reports no usable input info for *any* model, the
  picker shows every chat-like model (ids clearly embeddings,
  moderation, TTS/transcription, image/video generation, or
  rerank are excluded) flagged `source: "unreported"` and
  `visionCapable: false`, under the note “This service doesn't
  say which models can see pictures. Pick one you know can.”
  Nothing is auto-selected. If any model does report
  modalities, the previous filtered rule applies unchanged.
- `known_vision_models.txt` gained the confirmed Muse ids:
  `muse-ember-1.1`, `muse-ember-1.0`, `muse-spark-1.3`,
  `muse-spark-1.2`, `muse-spark-1.1`, `muse-spark-1.3-contributor`,
  `muse-spark-1.2-contributor` (full-id match rule unchanged).
  `muse-wonder-1.0` was deliberately **not** added: its live
  response was not available to confirm it accepts image input
  and generates text, so it stays pickable only via the
  unfiltered fallback or by hand.
- One source of truth for counts: `ConnectionTestResult` now
  carries `models`, `listedCount`, and `unfiltered`; the status
  sentences (Rust and TypeScript) are built from those fields,
  so “listed 11” can no longer appear beside an empty picker.

## Bug 3 — Test connection also loads the models, unsaved key included

- `test_profile` accepts the form as typed (`profileId` may be
  null for a never-saved form, plus `apiKey`, `baseUrl`, `kind`,
  `adapter`). A typed key is used in memory for the test *and*
  the model fetch in the same step; it is never written to the
  credential store by a test (covered by a Rust test asserting
  the saved key stays absent while the mock service received
  the typed key). Only Save persists a key.
- Chat: the returned catalog (filtered or unfiltered fallback)
  fills the picker immediately, including for unsaved forms
  (transient per-slot catalog). Generation cards fetch through
  the same mechanism as Fetch (protocol capabilities, then
  `/models` fallback). Fetch/Add-by-hand remain as retry tools;
  Save still auto-fetches when a key is set, as before.
- A previously chosen model stays selected after a refetch when
  it is still listed (`resolvePickerValue`/`buildModelOptions`);
  a refetch never auto-selects a different model.
- When the profile already exists, a successful test stores the
  fetched catalog for it (never the typed key).

## Verification

Commands (all passing):

- `cargo test --manifest-path src-tauri/Cargo.toml` — 213 passed, 3 ignored
- `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` — clean
- `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check` — clean
- `npm run build` — passes (pre-existing chunk-size warning only)
- `npm test` — 72 passed (11 files, incl. new
  `src/settings/modelsCatalog.test.ts`)

New Rust tests: every recognised modality shape; all-unknown →
unfiltered chat-like list with embeddings/TTS/etc. excluded;
some-explicit-text-only → filtered; known-list matches for the
Muse ids (and full-id rule); shape-summary redaction;
test-with-unsaved-key returns models without persisting the key
(chat and generation); filtered counts match the picker list.

Live run: `tauri dev` (temp `MOLLY_HOME`, `MOLLY_DEBUG_MODEL_SHAPES=1`)
against a local mock OpenAI-compatible server whose `/models`
returns ids only. Typing provider/URL/key and clicking Test
connection (before any Save) filled the picker with the four
chat-like models, showed the unfiltered note, and reported
“listed 5 model(s), 4 of them look like chat models” — counts
agreeing with the picker. After Save, the Provider field still
showed `Meta` (Bug 1), and the shape log printed keys only.

Screenshot: `docs/screens/models-settings-unfiltered.png`
(after Save: Provider `Meta`, one `Meta` connection, model
`muse-ember-1.1` chosen, unfiltered note under the picker).

Not verified: a live call to the real service with the owner's
key (no key was read or used in this session; the shape-debug
flag above is the way to capture its exact `/models` spelling).
If that spelling is one the parser still misses, the fallback
picker still offers every chat-like model for manual choice.

---

## Follow-up: Image and 3D cards (per-card profiles, filtered pickers, OpenAI images)

Root causes from the owner's Meta screenshots: generation cards
shared profiles through a `role: both` idea (hence the
“same connection also makes 3D models” bar), the Image card listed
the service's whole model list unfiltered, its only connection type
was the Molly protocol (wrong for an OpenAI-compatible endpoint),
and card copy restated the obvious.

What changed:

- **Per-card profiles.** The shared-connection bar and the
  `both` role are gone from the UI. Each card lists only its own
  profiles (chat kind; generation by saved card role), and saving
  always writes that card's role. Backend resolution mirrors this:
  a picture-only profile is never used for 3D and vice versa.
  Legacy handling (simplest safe approach): at startup,
  `split_shared_generation_profiles` splits any saved `role:
  "both"` profile into two independent profiles — the original
  becomes the picture profile, a copy becomes the 3D profile with
  the same label/address/model/catalog and the key copied through
  the credential store (never printed). Legacy profiles with no
  role keep working for both flows in the backend but are shown
  only on the picture card (the first card they fit).
- **Filtered pickers per card.** `catalog_from_raw_kind` applies,
  in order: provider-reported outputs (image output / 3D-GLB
  output parsed from `/models` entries), then id type words
  (image/diffusion/flux/sdxl for pictures; 3d/mesh/glb/trellis/
  shape for 3D; chat-like minus those words for chat), then the
  full list flagged unreported with a per-card plain note.
  A “Show all models” toggle appears when the service listed more
  than the picker shows. Tests cover five shapes per generation
  kind plus the Meta-like mixed list (`muse-image-1.0` now appears
  only on the Image card, chat models only on Chat).
- **Short copy.** Status lines are one short sentence built from
  the same counts as the picker (“Connected. Listed 5; 1 image
  models.” / “Listed 5; 2 look like chat models.”); the
  “Fetched from your service…” hint, “pick one above, then Save”
  and redundant “Saved.” sentences are gone. Badges and real
  errors remain.
- **OpenAI-compatible images adapter** (`adapters/openai_images.rs`):
  the Image card offers “OpenAI-compatible endpoint” (the default
  for new picture connections) alongside “Molly service protocol”.
  It POSTs `{base}/images/generations` with model/prompt/`n=1`/
  `size`/`response_format: b64_json`, decodes `b64_json`, or
  downloads a returned `url` only from the same host (redirects
  never followed); auth uses the stored key with net.rs timeouts,
  plain status errors and no body echo; cancellation is honoured.
  It implements the new `ImageService` seam beside the protocol
  client, so the Artist reference-picture flow (including
  revisions, as whole-picture regeneration) is unchanged. Test
  connection for this type is the `/models` list. Mock tests:
  b64 success (asserting the submitted model/body), same-host URL,
  other-host refusal, 401/429/500 mapping without key echo,
  pre-cancelled sends nothing, model field omitted when unset.
- **Chosen model actually sent.** OpenAI images: the `model`
  field above. Molly protocol: the optional top-level `model`
  submission field (request wins, then the client's configured
  model, omitted when unset — existing client tests cover carry
  and omission, and `deploy/reference_server.py` was verified to
  echo it: submits/polls show the chosen model, `null` when
  omitted). A core test proves a reference picture through the
  OpenAI adapter stores an image version with the chosen model
  in the submitted body.

Live verification (temp `MOLLY_HOME`, mock OpenAI-compatible
server with chat models + `muse-image-1.0` + `trellis-3d`):
each card's Test connection filled only its own kind — Chat:
`muse-ember-1.1`, `muse-spark-1.3`; Image: `muse-image-1.0`
only, “Listed 5; 1 image models.”, Show-all toggle present, no
shared-connection bar; 3D: `trellis-3d`, `mesh-gen-2`,
“Listed 4; 2 3D models.” Screenshots:
`docs/screens/models-cards-chat.png`,
`docs/screens/models-cards-image.png`,
`docs/screens/models-cards-3d.png` (inspected). The three shot
profiles were removed afterwards (credentials deleted with them).

Not verified: a live Meta image call with the owner's key. With
type “OpenAI-compatible endpoint”, the typed base URL
(`https://api.meta.ai/v1`) and `muse-image-1.0` selected, the
adapter sends exactly the documented generations request; any
service-side rejection surfaces as the plain status sentences
above (401 key, 429 slow-down, 5xx trouble) with the key never
echoed.

---

## Polish follow-up (owner screenshots)

- Composer: the textarea's own `:focus-visible` outline (the
  rectangle seen while typing) is removed; the composer card's
  focus ring remains the focus indicator.
- Professional modality wording in Settings: “support image
  input” / “image input modality” / “image output modality” /
  “3D output modality” replace “can see pictures” phrasing in
  status lines, picker suffixes and unfiltered notes; the chat
  card intro now reads “which must support image input”. The
  settings intro paragraph (“Molly sends inputs only…”) is
  deleted.
- API key placeholder is just “Key saved •••”. Typing in the key
  field without saving never affects the saved key — nothing is
  written until Save is pressed with a non-empty field (Test
  connection uses a typed key in memory only).
- Settings bottom spacing: extra margin below the last card so
  the fully-scrolled view does not end flush.
- Chat titles now come from the user's first message
  (`chatTitleFromUserText`, whitespace collapsed, 60 chars);
  brief-title and LLM title-suggestion renaming were removed
  from the frontend naming path.
