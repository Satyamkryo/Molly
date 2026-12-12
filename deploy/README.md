# Deployment recipes — all NOT ACCEPTED

> **Status: NOT ACCEPTED for every platform below.** None of these
> recipes has been verified on a real generation. A launcher, a
> listening port, or a mock/demo response is not evidence that a
> platform works. Each platform is accepted separately, only after
> one real asset is generated end to end through Molly on it and
> the exported GLB is reopened and checked (Product Spec section 9).

| Recipe | Status |
|---|---|
| [Local PC](local-pc/README.md) | NOT ACCEPTED |
| [Modal](modal/README.md) | NOT ACCEPTED |
| [Colab](colab/README.md) | NOT ACCEPTED |
| [Kaggle](kaggle/README.md) | NOT ACCEPTED |
| [ComfyUI adapter](comfyui-adapter.md) | NOT ACCEPTED |

## The protocol every recipe speaks

Molly service protocol v1 (Architecture section 7.2). Molly is the
client; your server is the service. The user deploys the service
and saves its address in **Settings → Models**; Molly sends inputs
only to that address (no hosted fallback).

| Call | Purpose |
|---|---|
| `GET /molly/v1/capabilities` | Which inputs it takes (`text`, `image`), outputs (`glb`, …), edit/multi-view/texturing support, whether it reports real progress |
| `POST /molly/v1/jobs` | Submit with a **client-chosen `id`**. Molly resolves an unknown submission outcome by asking for that id — it never resubmits |
| `GET /molly/v1/jobs/{id}` | `status` (`queued`/`running`/`succeeded`/`failed`/`cancelled`), `stage`, `progress` (only if real), `error` (plain sentence) |
| `DELETE /molly/v1/jobs/{id}` | Cancel |
| `GET /molly/v1/jobs/{id}/result` | The finished GLB bytes |

Submission body: `{"id": "...", "prompt": "..." | null,
"images": ["<base64>", ...], "params": {...}}`, plus an optional
top-level `"model": "..."` when the user picked a model on the
connection profile in Settings → Models — sent only when a model
is selected, omitted otherwise so older services keep working.
Use it to select which of your models handles the job, and echo
it back as `"model"` in the job status replies. Submissions are
idempotent by `id`: if the same id arrives again, return the
existing job instead of running twice.

## Reference server

[`reference_server.py`](reference_server.py) wires the protocol
with the Python standard library only. It generates nothing until
you implement `generate_glb()` with your own model code. With
`MOLLY_DEMO_CUBE=1` it returns a demo cube so you can check the
wiring — plumbing only, never a generation result.

Minimal check (capabilities only, no generation claimed):

```text
py deploy/reference_server.py
curl http://127.0.0.1:8000/molly/v1/capabilities
```

Then in Molly: **Settings → Models → add a Generation service**
with address `http://127.0.0.1:8000`, then **Test connection**.
