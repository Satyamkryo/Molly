# Molly Milestone 4 report (Review)

Date: 2026-12-11. Branch: `milestone-4` (created from `milestone-3`,
local only, **not pushed**). One OpenCode session only.

## Important finding: the Milestone 0 spike never rasterized

While upgrading the spike renderer we found it had **never drawn
anything**: its `MultisampleState` used `mask: 0`, which silently
discards every fragment on Vulkan/DX12 (GL ignores the mask when
the sample count is 1), and its pixel test passed vacuously — it
counted "bright" pixels above 60, but the dark clear colour
(0.08 linear) converts to ~80/255 in the sRGB attachment, so the
whole background counted as bright. We proved this by fixing the
mask (`0xFFFF_FFFF`) on a copy of the original code (draws
appeared on the discrete NVIDIA Vulkan adapter) and by counting
non-background pixels in the control (0 before, >0 after). The
Milestone 4 renderer fixes the mask (with a comment) and its tests
count non-background pixels against the corner colour. The same
investigation caught two more latent issues, both fixed and
covered by tests: UV/colour attribute offsets were off by one
float in an early draft of the new layout (caught by the
texture/vertex-colour pixel assertions), and the old test's
brightness threshold has been replaced.

## What was built

1. **Offscreen review renderer** (`src-tauri/src/render/offscreen.rs`,
   `src-tauri/src/render/glb.rs`): the tool-facing
   `render_views(version) -> six images` (front, back, left, right,
   top, bottom) at 512 px, in the Rust core with no web-view
   dependency, so it works with the window minimized or closed.
   Lit base-colour shading = material base colour × vertex colour
   × decoded base-colour texture (PNG/JPEG via the `image` crate,
   already transitive through `gltf`; now also a direct
   dependency with png/jpeg features only), one fixed neutral
   light, fixed deterministic cameras fitted to the bounding
   sphere, fixed neutral background. Node world transforms are
   applied; index ranges, non-finite coordinates and oversized
   textures are errors, never panics. One device serves all six
   views and is dropped at the end of the call (bounded memory);
   no adapter returns a plain `RenderError::NoAdapter`. The
   Milestone 0 diagonal single-view command keeps working on the
   same core.
2. **Temporary images** (`agents/review.rs`): written to
   `%USERPROFILE%\.molly\tmp\review\<job>\`, deleted by a Drop
   guard on delivery, cancel and failure, and swept at every app
   start (`sweep_review_temp` in `lib.rs` setup, after job
   recovery). The selected asset's blob lives independently in
   the blob store (sweep test asserts it survives).
3. **Creator review** (`agents/review.rs`): for each valid
   candidate, Creator gets the six views from disk + the frozen
   brief (+ approved reference data URL on the image path). The
   reply must be a checklist with exactly one entry per must-have
   (`met`/`unmet`/`unclear` + short note), a discrepancies list,
   and a 0–100 score; unknown fields, wrong must-have coverage,
   unknown verdicts, out-of-range scores and injected note text
   are rejected. Malformed output gets one repair attempt, then
   the candidate is unreviewable — never a pass. **Exact = every
   must-have met AND no discrepancies; the score alone never
   decides it** (unit-tested, including score 55 exact and score
   99 non-exact). Review calls run through the LLM scheduler at
   Creator priority, with tokens counted per conversation/job.
4. **Attempt policy**: at most three attempts per run including
   the first; exact stops immediately; >90 with a discrepancy =
   close (targeted fix), 80–90 inclusive = good but imperfect
   (tracked differences), <80 = far (reconsidered prompt); band
   boundaries 80 and 90 unit-tested. Edit-capable services get a
   targeted fix with an explicit preserve list
   (`editOfVersionId`, `fix`, `preserve` params); generation-only
   services get a reworded prompt retaining the base prompt,
   style and materials (never three silent art directions).
   Candidates rank by must-haves met, then score, then earliest
   attempt; the closest valid candidate is delivered with plain
   wording about mismatches (poor results are never called a
   success). Candidate validity: GLB magic + inspector load +
   triangles > 0 + vertices > 0 + finite, ordered bounds. Only
   the user starts another run; no valid candidate = an error.
5. **Integration**: the loop runs inside `execute_generation_reviewed`
   as steps of one durable leased job (heartbeat-validated before
   persisting each candidate; attempt 1 keeps the job id as its
   external id for resolve-by-id, retries get their own ids).
   Stage progress reaches the delivery queue as stage names only
   ("Checking the result", "Trying a refinement", "Trying a
   fresh approach") — no invented percentages, no review images
   or prompts in the transcript. Cancel (flag or lease loss)
   discards late results, cleans temp images and delivers an
   error, never a success. The legacy single-attempt
   `execute_generation` remains for the no-chat-model path.
6. **UI**: only the existing job status card updates — stages in
   place, and the final plain matched/mismatched message on the
   card (`Completed.message` in the delivery queue, carried by
   the reducer). Design tokens only; no borders/rules; no
   hardcoded colours (the front-end diff adds no styles at all).

## Tests and verification

All review verification is against **scripted reviewers and test
assets** — no claim is made about any real model or service.

| Command | Result |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml` | **pass**: 134 passed, 1 ignored (real Credential Manager smoke test from M1) |
| Acceptance: three non-exact candidates → only the closest delivered; exact first → no second submission; no review images after delivery, cancel, failure, and crash + startup sweep | **pass** (`agents::conversation` loop tests + `agents::review` temp/sweep tests) |
| Checklist logic (high score + unmet not exact; all met + discrepancy not exact; unclear ≠ met), band boundaries 79/80/90/91, malformed → one repair → unreviewable | **pass** (`agents::review` unit tests incl. scripted-provider repair counting) |
| Renderer: face-coloured box (six distinct views, per-face centre colours, front≠back, top≠bottom), textured quad (red left/blue right from its PNG texture), vertex-coloured box, byte-identical PNGs across two runs, no-adapter error via empty backends | **pass** (`render::offscreen` tests; adapters present on this machine) |
| Memory/timing (single test run): 1,000,000 triangles, six 512 px views | **1216 ms, peak working set 274.2 MB** (process peak; the test asserts < 2048 MB and prints both numbers) |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | **pass** |
| `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check` | **pass** |
| `npm run build` | **pass** (tsc + Vite; pre-existing chunk-size warning only) |
| `npm test` | **pass**: 7 tests (incl. in-place stage updates + final message on the job card, draft survival) |
| `npm run tauri:dev` once, temp `MOLLY_HOME` | **pass**: Vite ready, app window started against the temp store, process tree terminated afterwards, no `molly.exe` left running |

Licence inventory regenerated (`py scripts/list_licenses.py`):
554 Rust crates (unchanged count — `image` 0.25 was already in
the tree via `gltf`, now also direct with png/jpeg features),
169 npm packages; only the two pre-existing `r-efi` flag strings.

## Remaining issues and unverified

- **No real deployment run**: no real chat key, vision model or
  GPU generation service was available in this session. The
  review loop is verified with scripted reviewers/renderers and
  the real wgpu renderer on test assets only; whether a real
  vision model returns parseable checklists (and how often the
  one repair is needed) is unverified. The `deploy/` recipes
  stay NOT ACCEPTED.
- **Crash resume**: a crash mid-run sweeps temp images and the
  job engine's existing recovery marks the job (unknown
  submissions wait in `needs_recovery`, never resubmitted), but
  pending recovered jobs are not auto-executed on startup — the
  pre-existing M1–M3 behaviour. Resuming such a run in-app
  remains future work; the loop itself is lease-guarded so a
  resumed/retried execution cannot duplicate a submission
  (attempt 1 anchors on the job id, retries use their own ids).
- **Renderer failure policy**: if rendering cannot run at all
  (e.g. no GPU adapter), the first valid candidate is delivered
  unchecked with honest wording, rather than failing the run.
  JPEG/PNG textures decode; other image formats in a GLB fall
  back to base colour (the texture simply does not appear).
- **Review token accounting** estimates image tokens (768 per
  image) because providers report no per-image usage here; text
  uses the scheduler's chars/4 estimator, as in Milestone 3.
- Not built (later milestones/specs): podium polish, axis
  gizmo, export-validation extras (M5), anything from the
  version 2 / Optional Features specs.

## Changed files

New: `src-tauri/src/agents/review.rs`, `docs/milestone-4-report.md`.

Modified: `AGENTS.md`, `docs/dependency-licenses.md`,
`scripts/list_licenses.py`, `src-tauri/Cargo.toml` /
`Cargo.lock` (`image`, png/jpeg), `src-tauri/src/lib.rs`
(startup sweep; reviewed execution in `confirm_generation`),
`src-tauri/src/agents/conversation.rs` (review loop in the job
engine, `supports_edit` on the frozen generation, loop tests),
`src-tauri/src/agents/delivery.rs` (`Completed.message`),
`src-tauri/src/agents/mod.rs`, `src-tauri/src/render/glb.rs`
(draws, materials, textures, vertex colours, node transforms),
`src-tauri/src/render/offscreen.rs` (six-view renderer),
`src/App.tsx`, `src/chat/reducer.ts` (+ tests).

Unchanged and intentionally not committed here: pre-existing
working-tree items that were present before this milestone started
(untracked `design/`, `doc/Architecture.md`,
`doc/Optional Features Spec.md`, `hello_world.rs`, and the modified
`doc/version 2 product spec.md`).
