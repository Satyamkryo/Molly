# Milestone 5 report — Podium and export

Branch `milestone-5` (from `milestone-4`), committed locally, not pushed.
All verification used mock services and test assets. **No real-model
results are claimed.**

## Delivered

1. **Podium** (`src/podium/Podium.tsx`, state in `src/podium/state.ts`):
   right panel that opens automatically at delivery with the delivered
   version selected, opens when a workspace with assets is loaded (so a
   reopened workspace shows its selected asset), and never reopens on
   ordinary progress events once collapsed. Collapse unmounts the
   viewer, so it draws nothing; reopen via the rail button. The viewer
   (`src/viewer/Viewer.tsx`) is now render-on-demand
   (`frameloop="demand"`, no auto-rotate): frames only on change
   (orbit/zoom damping, model load, camera snaps, animation). Click-and-
   hold orbits 360°, scroll zooms, preset views (Iso/Front/Right/Top),
   and Fit-to-model are provided. While a generation job runs the
   podium state reports a 30 fps cap, applied to animation-driven
   redraws via a ticker (drag frames are user-driven demand frames).
   Skinned-animation preview is wired through drei's `useAnimations`
   mixer and plays the first clip only when the asset carries clips;
   no rigging features were built.

2. **Axis gizmo**: drei `GizmoHelper`/`GizmoViewport` in the
   bottom-right corner; clicking an axis/letter snaps the camera to
   that axis view (library behaviour), with axis colours read from
   design tokens (`--danger`/`--success`/`--running`) at runtime. The
   matching snap math is ours and unit-tested (`src/podium/camera.ts`:
   X→right/+X, Y→top/+Y, Z→front/+Z, plus negative ends).
   **Owner-confirmation note:** the gizmo details follow the owner's
   description of the recorded example (Architecture §5 says the
   description could not be checked against the recording) and need
   owner confirmation.

3. **Versions in the UI**: the podium header has a version selector
   (matching the reference's pill + dropdown) listing the asset's
   versions with the selected one marked; the workspace asset list
   also marks the podium-selected version. Selecting a version updates
   the podium. Versions are immutable store rows; edits/regenerations
   append versions and never overwrite (covered by the chest scenario
   test's revision step).

4. **Export with validation** (Architecture §10.3): Export exports the
   selected version only on click, static GLB first, and never starts
   cleanup. The core copies the blob with `create_new` (numbered name
   on collision), re-reads the written file, and validates it:
   byte length, content hash vs the source blob, GLB parse, and
   inspector-trait equality (triangle/vertex counts, texture/UV/rig/
   named-part presence) — failures delete the file and error in plain
   words. Downloads comes from the known-folder API, with an in-app
   export-folder setting (`export_dir` store setting, footer of the
   podium; explicit arg > setting > `MOLLY_EXPORT_DIR` > Downloads).
   After export the podium shows a confirmation with **Show in
   folder** (`explorer.exe /select,<path>`, arg-building unit-tested,
   path validated in the core). "Download the exact original" exports
   the asset's first version (untouched generator file) and is
   disabled while already viewing it.

5. **Chest scenario** (`chest_scenario_end_to_end_with_mock_services`
   in `src-tauri/src/agents/conversation.rs`): scripted beginner chat →
   brief saved and confirmed via `prepare_generation` → mock
   generation service returning a material-carrying chest GLB → scripted
   Creator review (exact match, one attempt) → exactly one `Completed`
   delivery with `opens_podium=true` → export into the changed
   export-folder setting → exported file re-read through the inspector
   (traits match) and rendered with the real offscreen renderer:
   foreground mean colours of source vs export agree per channel and
   read as warm wood. A second reviewed revision then proves the
   accepted version's bytes and the exported file are untouched. The
   store is then dropped and reopened ("restart"): the prior asset and
   delivered version are listed, readable, and re-exportable (numbered,
   setting persisted). The existing-workspace acceptance row is covered
   by this plus the Milestone 1 acceptance test.

6. **Design**: tokens only in new CSS/TS (no hardcoded colours — gizmo
   axis colours and the stage background are read from token variables
   at runtime); no borders/rules added; the existing sidebar fade is
   untouched. Layout follows `design/ui`'s podium screen: asset name
   top-left, version pill top-right, collapse beside it, Export GLB
   centred at the bottom. Deviations, all deliberate:
   - The reference's rig/cleanup buttons are **not** built (later
     specs; the brief forbids them here, as with wireframe/stats/
     screenshot buttons from the optional spec).
   - The reference's expand/full-view icon is not built; collapse and
     reopen are.
   - A preset-view row sits above the export row (the reference has
     no view controls; the brief requires preset views).
   - The export-folder setting is a compact footer row in the podium
     rather than a Settings screen field.

## Tests

| Command | Result |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml` | 144 passed, 2 ignored (credential-manager smoke, screenshot seed) |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | clean |
| `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check` | clean |
| `npm run build` | pass (pre-existing chunk-size warning only) |
| `npm test` | 35 passed (chat reducer 7, podium state 13, podium camera 15) |
| `npm run tauri:dev` with temp `MOLLY_HOME` | launched; window/title verified; seeded with the 1M-triangle fixture via the ignored `seed_large_model_workspace` test |

New Rust tests: export validation catches truncated and corrupted
copies and trait mismatches; export-dir precedence and the changed
`export_dir` setting redirecting a real export; exact-original
resolution and hash equality with the untouched v1 bytes;
show-in-folder argument building (spaces, relative/missing rejection);
the chest scenario above. New frontend tests: podium auto-open at
delivery, no reopen on progress, collapse stops rendering (state
level), 30 fps cap flag only while a job runs, version selection and
workspace-load fallback; gizmo axis-click → expected camera direction
math for all axes/ends, preset-view geometry, fit distance.

`docs/dependency-licenses.md` regenerated with
`py scripts/list_licenses.py`; no new dependencies were added (the two
flagged crates are pre-existing inventory entries).

## Performance (1M-triangle fixture, 1,048,576 triangles)

- Idle CPU with the podium **open** on the 1M model, process tree over
  10 s: **0.16% of one core** (demand rendering draws no idle frames).
  Collapsed measurements in the same session were 0.16–0.31%.
- Interactive FPS: **not measured live this run** — during capture
  attempts a fullscreen window owned the screen, so automated orbit
  drags could not reach the canvas (details below). For reference, the
  Milestone 0 measurement of this same fixture while orbiting
  (continuous rendering) read 180 fps at the vsync cap on this machine
  (`docs/milestone-0-report.md`); demand mode only removes idle
  frames, it does not change per-frame cost.
- Screenshot: `docs/screens/milestone-5-podium-1m.png` is a real
  capture of the running app (PrintWindow) against the seeded temp
  workspace, showing Version 2 (1,048,576 triangles) selected in the
  podium rail. An open-podium capture showing the 3D canvas was
  blocked by the occluding fullscreen window (screen captures kept
  showing that window; PrintWindow returned black for the
  freshly-launched window), so the shipped image shows the collapsed
  rail state. The canvas itself was verified indirectly: the app
  loaded the fixture (triangle count in the UI), idled at near-zero
  CPU with the podium open, and the same GLB renders correctly through
  the offscreen renderer in tests.

## Remaining issues / unverified

- Open-podium screenshot and live interactive FPS (see above) —
  worth a manual look by the owner, together with the gizmo details
  flagged for confirmation.
- Skinned-animation preview is wired but was not exercised live: no
  skinned/clip-carrying fixture is run through the UI in tests. The
  mixer plays the first clip when present; behaviour with real clips
  is unverified.
- The 30 fps cap throttles animation-ticker redraws; user drag frames
  in demand mode are not hard-capped (they only occur while dragging).
- Export validation is byte/trait based; it does not render the
  exported file (the chest test does that separately, as a test).
- Nothing here evidences any real generation service; all backends in
  tests are mocks/stubs.
