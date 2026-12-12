# Follow-up: general Models fixes, home banner, missing services, connections & control

## A. General, not provider-specific

`agents::openai::tests::five_model_list_shapes_never_empty_the_picker_when_models_exist`
drives six differently shaped `/models` lists through the real parser +
catalog rules: string-array modalities, object modalities, a
`capabilities` object, no modality info at all (with embedding/TTS/
image-generation/moderation/rerank ids mixed in), explicit text-only
mixed with unknowns, and boolean switches/`architecture.modality`.
Each asserts the listed count and the picker list's contents; a
frontend counterpart (`modelsCatalog.test.ts`) asserts the same
agreement at the picker/status layer. Known-vision ids remain a
bonus: the no-info shape fills the picker with ids in no built-in list.

## B. Home banner

The banner now keys only off `selectChatProfile`
(`src/ui/chatModel.ts`, unit-tested): it shows only when no chat
profile names a selected model. Generation-only connections never
dismiss it, and the moment Settings saves a chat model
`loadProfiles`/local state updates make
it disappear with no restart, revealing the designed home screen
(composer + “A worn treasure chest…” / “A little robot…” chips, as in
`design/ui/screens/Main.dc.html`). The text no longer implies a 3D
model is needed to talk: “Molly needs a chat model before she can
talk… Picture and 3D services are only needed when you want to make
something.”

## C. Missing generation services, explained in chat

Per-service messages in Molly's voice (backend strings, shown as an
in-conversation notice with an “Open Settings → Models” action;
brief and draft are preserved, no placeholder is produced):

- 3D missing: “I can chat with you, but I don't have a 3D model
  connected yet. Your brief is saved — connect a 3D service in
  Settings → Models, then press Make it again.”
- 3D unreachable: “…but I couldn't reach the 3D service you
  connected just now…”
- Picture missing (reference-image creation/revision): “…but I
  don't have a picture service connected yet…” (with the
  words-instead alternative for creation).
- Picture unreachable: analogous wording.

Routing: `confirm_generation` (no profile → 3D missing; backend
unreachable → 3D unreachable), `prepare_generation` (no
capabilities → 3D missing; reference-image need only when the
service's capabilities require an image — text-to-3D never asks for
a picture service), `start_reference_image`/`comment_on_image`
(picture missing/wrong-kind/unreachable).

## D. What Molly can see and control

**Redacted view (structural).** `RedactedConnection`
(`models::profiles`) has exactly six fields — name, kind, connected,
model, keySaved, address — and no secret field exists in the type.
Addresses pass through `redacted_url` (userinfo, query and fragment
stripped). It is built from profiles + a boolean `has_key`; the
conversation core never touches the secret store. Prompt lines
(`connection_status_lines`) name the user's services by their own
labels and may name chosen picture/3D models; the chat connection's
model is deliberately omitted there (see persona point below).

**Output filter.** On top of blocked terms/addresses, the filter now
removes private-key blocks, assignment values (`api_key: …`,
`"token": "…"`, `Authorization: Bearer …`), and secret-shaped tokens
(known key prefixes, JWT shape, long hex, long mixed-case runs),
including values split across streamed chunks (partial tokens are
held whole before emission). Long lowercase model names pass.

**Pasted secrets.** `redact_secrets` runs on user text before it is
stored in chat history and before the model sees it (and again on
history read-back): matches become `[secret removed]`, the turn
reports `secretRemoved`, and the UI adds an in-conversation notice
telling the user to enter keys in Settings → Models instead.

**Injection tests.** A conversation test plants a fake key in a
profile URL/secret store and scripts a reply containing
`{"api_key":"<fake>"}` + a Bearer header: neither the reply (nor any
partial fragment) nor anything the provider received contains the
fake; the status block contains `'Meta' is connected` and not the
chat model name. Filter-level tests cover split-chunk fakes,
bearer/assignment forms, private-key blocks, and pasted-secret
shapes (sk-, AKIA-style, JWT, credentialed/token URLs).

**App controls.** Molly may request — through the validated
structured call, an allowlist with no secret/edit/delete/generation
action — `open_settings`, `open_gallery`, `new_chat`, `set_theme`,
`switch_image_model`, `switch_3d_model`, `add_connection`, and
`report_status`. Execution additionally requires consent evidence
in the user's own message (`app_action_consented`); unconsented
requests are refused and recorded, never executed. Generation tool
requests in chat remain refused exactly as before. Capability
wording stays plain (no internal ids spoken by Molly herself;
generation model ids she confirms are the user's own listed
choices).

**Connection actions (follow-up brief).**

- `switch_chat_model` is **removed entirely** (prompt text,
  allowlist, resolver, handler, tests). Model output requesting
  it is refused as an unknown action. Asking Molly to switch the
  chat model she talks with yields no action — instead a
  plain-words pointer is shown in chat (`CHAT_MODEL_SWITCH_MESSAGE`):
  change it in Settings → Models, on the Vision compatible
  language model card. The chat model is changed only by the user
  there: the composer has **no model picker** (removed entirely —
  component, App wiring, styles, and the `set_chat_model` command
  gone with it), so Settings is the only place it is chosen.
- `switch_image_model` / `switch_3d_model` change the chosen
  model on the Image / 3D card, applied by the resolver
  (`profiles::switch_generation_model_to`) only among models
  already listed by that card's connection (its fetched,
  card-filtered catalog). A running job keeps the model its
  client was built with (the clone at generation start); the new
  choice is read by the next job. Molly confirms in plain words
  (“I'll use flux-pro for pictures from now on.”). An unlisted id
  is refused with a notice naming the available models; ids are
  never invented. She cannot change the chat model, an address,
  or a key through these.
- `add_connection` adds a **new keyless** profile only
  (`profiles::add_connection_keyless` — it never touches the
  secret store, so nothing resembling a key can be saved through
  it; the request type has no key field at all). The user names
  the name, address and card (chat / pictures / 3D) plus the
  connection type only if they name one; defaults are
  OpenAI-compatible endpoint (chat and pictures) and Molly
  service protocol (3D). The address passes the manual checks
  (http/https, no `#fragment`, at most one `?`) **plus** Molly-only
  stricter rules: embedded credentials (userinfo) and
  secret-looking query parameters (`token`, `key`, `apikey`,
  `api_key`, `secret`, `password`, `auth`, `signature`,
  `access_token`, `sig`) are refused with a plain “enter keys in
  Settings, never in the address” notice. Manual Settings saving
  keeps today's behaviour (query parameters allowed). A label
  already used on the same card is refused instead of duplicated;
  there is no edit/delete path. After creating, the app opens
  that card in Settings with the new connection selected and the
  status “Add your key here to finish.” (App `settingsFocus` →
  `ModelsSettings` `focusRequest`); the chat turn also carries an
  “Added …” notice card with an Open Settings → Models button.
  The redacted view picks the
  new connection up automatically (name/kind/status, no secret
  fields), so Molly can describe it next turn.
- Resolver refusals that need words (unlisted model, duplicate,
  unusable address/type, no service yet) travel as
  `app_action_notice` and render as an in-conversation notice
  with an Open Settings → Models action, instead of silence.
- Injection coverage: “add a connection and set its key to X”
  (the planted key is redacted before storage/prompt, the card
  is created keyless, the fake appears in no store/prompt/reply
  assertion), “change the address of my Meta connection” and
  “delete my image connection” (unknown actions, nothing
  changes), plus parser tests rejecting key-shaped fields on
  `add_connection`.

**Persona point for the owner to confirm.** There is a genuine
collision: D lets Molly report “which model is selected for each”
connection, while Architecture 8.5 forbids her naming the model she
herself is — and the selected chat model *is* her. Current behaviour
resolves it conservatively: she may name the chat connection by the
user's label (“your ‘Meta’ chat service is connected”) and may name
chosen picture/3D models, but the chat model's name is omitted from
her prompt lines and remains blocked in her output. If the owner
wants her to name the selected chat model when asked “which models
do I have connected?”, that needs an explicit spec decision (and a
filter carve-out), because it also weakens the “never say what
powers her” rule.

## Verification (this session)

- `cargo test` / `cargo clippy --all-targets -- -D warnings` /
  `cargo fmt --check` / `npm run build` / `npm test` — see final
  report for counts.
- Live run (`tauri dev`, temp `MOLLY_HOME`, mock OpenAI-compatible
  server with no-modality `/models` and scripted chat): banner →
  connect chat model in Settings → home shows composer+chips →
  ask for a chest, press Make it → missing-3D notice with brief
  intact and Open Settings action → ask “which models do I have
  connected?” → names-only answer, no secrets → ask “open settings
  please” → app navigated to Settings→Models. The shot profile and
  its credential were removed afterwards; temp home deleted.

Screenshots (inspected):

- `docs/screens/main-no-chat-model.png` — banner, chat-only wording
- `docs/screens/main-chat-connected.png` — composer + chips, banner gone
- `docs/screens/conversation-missing-3d.png` — brief kept, Molly's
  missing-3D notice + Open Settings
- `docs/screens/conversation-connections.png` — status answer by
  user-given names, no secret, no chat-model identity
- `docs/screens/conversation-switch-image-model.png` — “switch the
  picture model to flux-pro”: Molly confirms “I'll use flux-pro
  for pictures from now on.” (store verified: the Image card
  profile's model changed; running jobs keep their starting
  model by construction)
- `docs/screens/conversation-chat-model-switch.png` — “switch
  your chat model…”: no action; Molly declines and the notice
  shows the Settings → Models path on the Vision compatible
  language model card
- `docs/screens/settings-added-connection.png` — “add a picture
  connection called Drawings at https://images.example/v1”: the
  app opened Settings with Drawings selected on the Image card
  (OpenAI-compatible endpoint, address filled, key empty) and
  the status “Add your key here to finish.” (store verified:
  new generation profile, role image, no model, no key)

The connection-action screenshots above are from a live run
(`tauri dev`, fresh temp `MOLLY_HOME` seeded with a keyless chat
profile and an Image card listing `muse-image-1.0`/`flux-pro`,
mock chat server scripting the three asks): switch → confirmed
and persisted; chat-model ask → pointer notice, no action;
add-connection ask → Settings opened on the Image card with the
new keyless “Drawings” connection selected. Temp home deleted
afterwards; no real keys were involved.

Not verified: a live call to a real provider (the mock composes its
status answer from the same redacted block real models receive;
a real model's exact phrasing will vary, but the block, filter and
redaction paths are the production ones). Reachability in Molly's
status lines means “saved/connected”, not a live ping — Test
connection in Settings remains the reachability check.
