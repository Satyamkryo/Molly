# Modal — NOT ACCEPTED

> **NOT ACCEPTED.** This recipe has not been verified on a real
> generation. A deployed Modal app that answers a request is not
> evidence a model was generated. Acceptance needs one real asset
> generated through Molly against a Modal deployment, exported,
> and reopened (Product Spec section 9).

## Shape of the deployment

Wrap the protocol routes (see [`../README.md`](../README.md)) in a
small web app and serve it from a Modal function with the GPU
class your model needs:

1. Put your model code and weights in the Modal image
   (`modal.Image` with your dependencies installed). Keep the
   server dependency-light: the reference server in
   [`../reference_server.py`](../reference_server.py) is standard
   library only, so you can either run its handler inside the
   function or re-express the same five routes in your framework
   of choice. The wire contract is what matters, not the code:
   - `GET /molly/v1/capabilities`
   - `POST /molly/v1/jobs` — idempotent by the client-chosen `id`;
     if the id already exists, return the existing job
   - `GET /molly/v1/jobs/{id}` — status/stage/progress/error
   - `DELETE /molly/v1/jobs/{id}` — cancel
   - `GET /molly/v1/jobs/{id}/result` — GLB bytes
2. Store jobs and results in a store every container can reach —
   a shared database (or equivalent shared storage), not
   process-local memory. Modal may route follow-up requests
   (polls, result fetches, reconnects by job id) to a different
   container than the one that accepted the job; an in-memory
   store is valid only when the function is pinned to a single
   container for the job's whole life, which you must guarantee
   explicitly if you rely on it. Keep `generate` returning real
   GLB bytes, with errors as plain sentences.
3. Put a token in a Modal secret (`MOLLY_SERVICE_TOKEN`) and
   require `Authorization: Bearer <token>`; save the same value
   as the profile API key in Molly. Without a token anyone who
   finds the URL can spend your GPU time.
4. Deploy and note the function URL. That URL — not a dashboard
   or notebook link — is the service address.

## Connect it in Molly

**Settings → Models → Generation service**: address = your Modal
function URL, adapter “Direct service (Molly protocol)”, key =
your token. **Test connection** reads capabilities. Then make a
model; Molly reconnects to the same job by id up to five times if
the connection drops, and never resubmits an unknown submission.

## Acceptance (still to do)

Run one real prompt through your Modal deployment via Molly,
export the GLB, reopen it, and record timings/cost. Until then
this recipe stays NOT ACCEPTED.
