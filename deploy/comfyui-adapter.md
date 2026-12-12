# ComfyUI adapter — NOT ACCEPTED

> **NOT ACCEPTED.** The adapter in `src-tauri/src/adapters/comfyui.rs`
> is implemented and tested against a mocked ComfyUI HTTP API. It
> has **not** been verified against a real ComfyUI server with a
> real workflow, and no real generation through it is claimed.
> Acceptance needs one real asset generated this way, exported
> from Molly, and reopened (Architecture section 7.2).

## How Molly uses your ComfyUI server

With a generation profile whose adapter is “ComfyUI adapter”,
Molly does not speak the Molly protocol to your server. Instead
the adapter translates each generation onto ComfyUI's HTTP API:

1. `POST /prompt` with your workflow and `client_id` = Molly's job
   id. The reply gives a `prompt_id`.
2. Poll `GET /history/{prompt_id}` until an output file ending in
   `.glb` appears (the adapter reports a plain “Creating your
   model…” stage meanwhile; it never invents percentages).
3. Fetch that file with `GET /view?filename=…&subfolder=…&type=…`.
4. On cancel, `POST /queue` with `{"delete": [prompt_id]}` (best
   effort, prompt-targeted only — never a global `/interrupt`)
   and polling stops; the local job's lease is voided, so a late
   file can never become a version.

Settings → Models “Test connection” for this adapter reads
`GET /queue`. “What it takes” reports text-in / GLB-out for the
bundled example workflow shape.

## The workflow file you need

Molly sends a workflow template: API-format JSON (as exported
from ComfyUI's “Save (API Format)” — not the graph/widget format)
with two placeholders:

- `{{prompt}}` inside a JSON string — replaced with the model
  description (JSON-escaped).
- `{{seed}}` unquoted — replaced with a number (from the job, or
  your `seed` parameter if you pass one).

Your workflow needs three parts:

1. **A text-bearing node** holding `{{prompt}}` — any node with a
   plain text/string input that ends up describing the model.
2. **A generator node** that consumes that text (and the seed) and
   produces a 3D model.
3. **An output node that writes a `.glb` file** into ComfyUI's
   outputs (`filename` ending `.glb`). The adapter fetches the
   first `.glb` file in the history outputs; image previews in
   the same output set are ignored.

The bundled template
(`src-tauri/src/adapters/comfyui_workflow.example.json`) names
placeholder node classes (`MollyTextPrompt`, `MollyGenerator`,
`MollySaveGLB`). Replace them with the class names and links from
your own installed workflow — this file is a shape to copy, not a
working workflow.

## Connect it in Molly

1. Run ComfyUI so its HTTP API is reachable from this PC
   (default `http://127.0.0.1:8188`).
2. Prepare your workflow JSON (API format) with the placeholders
   above.
3. **Settings → Models → Generation service**: address = your
   ComfyUI address, adapter “ComfyUI adapter”, workflow file =
   the path to your JSON (leave empty to use the bundled example
   template). Save, then **Test connection**.

Only the address you save receives your prompts. There is no
hosted fallback.

## Acceptance (still to do)

Generate one model end to end: Molly → adapter → your ComfyUI →
GLB fetched → version saved → exported → reopened and checked.
Record the workflow file and node classes used. Until then this
adapter stays NOT ACCEPTED.
