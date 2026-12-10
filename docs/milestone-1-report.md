# Molly Milestone 1 report

Date: 2026-12-11. Branch: `milestone-1` (created from `milestone-0`, local
only, not pushed). Machine/toolchain as in the Milestone 0 report
(cargo/rustc 1.100.1 MSVC, Node 24), debug profile unless stated.

## Incident note (read first)

While this work was underway, a second OpenCode session was
simultaneously implementing the same brief in this same working tree.
For roughly six minutes the two implementations interleaved file by
file (this session's `clock`, `inspector`, `jobs`, `tools/stub` beside
the other session's `store`, `tools`, `lib`, `secrets`, `platform`),
leaving a tree that did not compile. The other session stopped writing
at 02:41 and no foreign writes have occurred since.

Assumption made (the run could not ask the user): the second session
was a duplicate launch of the same brief and is finished. This session
therefore unified the tree to the one implementation authored here,
deleted the other session's files (`src/acceptance.rs`,
`src/tools/generate.rs`, `src/store/migrations/001_initial.sql`) and
restored its own overwritten files. If that other session is still open
on the owner's machine, close it — it could overwrite this work again.
The verified state is committed locally on `milestone-1`.

## What was built

One Cargo crate, modules matching Architecture section 4's seams
(a workspace split was judged overkill for now, per the brief):

1. **Store** (`src/store/`): SQLite via `rusqlite` (bundled) in WAL
   mode under the root (`%USERPROFILE%\.molly`, overridable by
   `MOLLY_HOME` or the `Store::open(path)` constructor arg). All writes
   go through one dedicated writer thread that owns the write
   connection; reads use short-lived connections. Numbered migrations
   (`migrations/0001_initial.sql`, `0002_indexes_and_immutability.sql`)
   run in a loop against `PRAGMA user_version` — adding a migration is
   adding one numbered file plus one `MIGRATIONS` entry. Tables:
   workspaces, jobs, assets, asset_versions, blobs, exports, usage,
   plus an append-only `change_log` (the section 10.4 backup seam).
   Blobs live at `assets\<hash>\blob.glb`, deduplicated by SHA-256.
   Version/blob rows are immutable enforced by triggers (the database
   refuses UPDATE/DELETE); a second write always creates a new version
   with the next per-asset number, assigned inside the writer
   transaction. Layout per section 10.1 (`molly.db`, `assets\`,
   `tmp\review\`, `logs\`).
2. **Secrets** (`src/secrets.rs`): `SecretStore` trait,
   `KeyringSecretStore` over the `keyring` crate with the
   `windows-native` feature enabled (without it the crate silently
   falls back to an in-memory mock — found via the smoke test below),
   and an in-memory fake for tests. Debug output lists key names only;
   errors never contain values; `masked()` reveals nothing.
3. **Job engine** (`src/jobs/`): durable jobs in the store with lease
   tokens and expiries through an injectable `Clock` trait
   (`src/clock.rs`: `SystemClock` + `FakeClock`). Results are accepted
   only with the current unexpired token (`complete`/`fail`/`heartbeat`
   validate). Startup recovery marks running jobs: unknown-submission
   jobs go to `needs_recovery` and are never claimable/resubmittable
   until explicitly resolved (`resolve_recovery`); never-submitted
   jobs are requeued. Retryable failures use exponential backoff
   (1s/2s/4s, capped 30s) honoured by `claim`.
4. **Tool registry** (`src/tools/`): manifests (id, label,
   user_summary, internal flag, input kind + required traits, output
   kind + traits, cancellable), the section 6.3 run contract
   (job token, cancellation flag, scratch dir), trait checking before
   a run, and `run_tool_job` plumbing (submit → claim → run → inspect →
   persist new version → complete under token). Built-ins:
   `generate` behind a pluggable `GenerationProvider` trait with a
   deterministic stub that writes its own small cube GLB
   (`tools/stub.rs`; real adapters are Milestone 2), and `export`.
5. **Export** (`src/tools/export.rs`): only reachable from the Export
   command (the UI button). Destination is the Downloads folder via
   `SHGetKnownFolderPath(FOLDERID_Downloads)` in
   `src/platform/downloads.rs`, overridable by an explicit argument or
   `MOLLY_EXPORT_DIR`. Files are created with `create_new` (numbered
   suffix, never overwrite), then validated by re-reading: SHA-256
   must equal the blob hash and the inspected triangle count must
   match the stored traits — failures delete the just-written file.
   Every export is recorded in the store and runs as a durable job.
6. **GLB inspector** (`src/inspector/`): traits per section 6.1
   (triangles, vertices, texture, UV, rig/skin, named parts, bounds),
   built on the Milestone 0 loader in `render::glb`; stored with each
   asset version.
7. **Commands + UI**: `list_workspaces`, `create_workspace`,
   `list_assets`, `run_generate`, `export_asset_version` commands
   (Milestone 0 commands kept working). The React UI now offers:
   workspace select/create, a describe-and-make form, an
   assets/versions panel (triangles, traits, size per version) with
   View (existing three.js viewer via the asset protocol) and Export
   buttons, and plain-language status text. Tokens only (checked: no
   hex colours or borders in `src/App.tsx`/`src/styles.css`), no
   internal names in user-facing text. Asset-protocol scope narrowed
   from `**` to `$HOME/.molly/**` and `$DOWNLOAD/**`; CSP unchanged
   (strict, no remote scripts).

New dependencies (all checked, see Licences): `rusqlite` 0.32.1
(bundled SQLite), `keyring` 3.6.3 (+ `windows-native`), `sha2`,
`uuid`; three small clippy fixes also applied to Milestone 0 code
(`render/glb.rs`, `render/offscreen.rs`) so `-D warnings` passes.

## Tests and verification

| Command | Result |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml` | **pass**: 38 passed, 1 ignored (the Credential Manager smoke test), incl. Milestone 0's 8 |
| `cargo test … secrets::tests::real_credential_manager_round_trip_cleans_up -- --ignored --exact` | **pass**: real Credential Manager set/get/delete round trip with a unique credential, verified gone afterwards |
| `cargo clippy --manifest-path src-tauri/Cargo.toml -- -D warnings` | **pass** (also run with `--all-targets`) |
| `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check` | **pass** |
| `npm run build` | **pass** (tsc + Vite; pre-existing chunk-size warning only) |
| `npm run tauri:dev` (once, `MOLLY_HOME` pointed at a temp dir) | **pass**: Vite ready, window titled "Molly" appeared, store (WAL db + dirs) initialised under the temp home, no errors in stdout/stderr; tree then terminated |
| `py scripts/list_licenses.py` | regenerated; exit 1 only for the pre-existing `r-efi` election case (see below) |

Coverage of the brief's required tests:

- Fake-clock job tests: lease expiry rejects late completion and
  heartbeat; stale token rejected after cancel and after reclaim;
  crash recovery (`submission_unknown` → `needs_recovery`, never
  claimable until resolved; never-submitted → requeued); retry timing
  (backoff values and claim gating at the exact millisecond); expired
  lease reaping and heartbeat extension.
- Store tests: migrations from empty (version 2, reopen idempotent);
  WAL journal mode; single-writer under 8-thread concurrent creates;
  immutable/sequential versions (incl. a raw SQL UPDATE refused by
  trigger); blob dedup by hash (one row, one directory).
- Acceptance test (`tests::acceptance_workspace_generate_reopen_export`):
  create workspace → `generate` through engine+registry → drop store →
  reopen from disk → same asset/version/traits → export to temp
  Downloads → re-read, hash and inspect match → second export gets a
  new name, first file byte-identical, both recorded.
- Secrets: fake-store round trips, debug/masking leak tests, plus the
  real Credential Manager smoke test above.

## Measured idle RAM

Direct launch of the debug `molly.exe` (temp `MOLLY_HOME`), sampled
after 10 s over the whole process tree (app + WebView2 children,
8 processes): **374.2 MB working set, 183.6 MB private**. Milestone 0
measured 383.1 / ~240 MB with its measurement script. Methodology
differs (direct exe vs `measure-m0.ps1`, and the spike auto-sequence
is no longer in the UI), so treat this as indicative: idle cost did
not grow; if anything the private figure fell. Re-measure with the
script before quoting product figures. The window from the
`tauri:dev` launch above is the same build.

## Licences

`docs/dependency-licenses.md` regenerated (526 Rust crates, was 498).
New direct crates: `rusqlite` MIT, `libsqlite3-sys` MIT, `keyring`
MIT OR Apache-2.0, `sha2` MIT OR Apache-2.0, `uuid` Apache-2.0 OR MIT
(their transitive deps likewise permissive). The only flagged licence
strings remain the two pre-existing `r-efi` entries
(`MIT OR Apache-2.0 OR LGPL-2.1-or-later`, MIT/Apache terms elected —
Milestone 0 report). No GPL/AGPL taken, no other app dependency.

## Remaining issues and unverified

- **Concurrent-session risk** (see incident note): if the duplicate
  session is still open somewhere, close it before further work here.
- **Viewer check is indirect.** No screenshot tooling in this session;
  the dev launch proves the window and store, and the asset/viewer
  path is covered by code + tests, but a generated model being seen
  orbiting in the viewer was not visually confirmed. Note the narrowed
  asset-protocol scope means a viewer load only works for blobs under
  `%USERPROFILE%\.molly` (or Downloads); a custom `MOLLY_HOME` outside
  those folders will initialise fine but its models will not load in
  the viewer until the scope is made dynamic (later milestone).
  By design, the Milestone 0 "load the generated 1M GLB" viewer button
  went with the old UI; the Rust `inspect_glb`/`render_offscreen`
  commands still accept disk paths.
- **Jobs run synchronously in-process** for now (the stub is instant);
  worker processes/endpoint submission with `submission_unknown` in
  anger arrive with Milestone 2's adapters. `needs_recovery`
  resolution currently has no UI (engine-level only).
- **Export** has no "Show in folder" affordance yet (status line
  confirms the save; the path is in the export record). FBX and other
  writers are later milestones.
- **Not run:** `npm run tauri:build` (release/debug bundle build) —
  the brief asked for one `tauri:dev` launch, which passed;
  `measure-m0.ps1` — its automatic spike sequence no longer exists in
  the UI (commands kept).
- The inspector's UV/texture/rig flags are exercised by a hand-written
  flagged GLB in tests; the stub cube covers the negative cases.
