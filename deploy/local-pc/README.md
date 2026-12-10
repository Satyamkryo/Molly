# Local PC — NOT ACCEPTED

> **NOT ACCEPTED.** This recipe has not been verified on a real
> generation. Do not claim it works until Molly generates a real
> asset through a server started this way and the exported GLB
> reopens with the expected appearance.

## What you need

- Python 3 on this PC (the reference server uses only the standard
  library).
- Your own generation code/model, able to turn a text prompt (and
  optional reference images) into GLB bytes. Molly does not ship a
  model; the service is yours to deploy (Product Spec section 3).

## Start the server

1. Implement `generate_glb(prompt, images_b64, params)` in
   [`../reference_server.py`](../reference_server.py) — load your
   model there and return GLB bytes. Keep any error you raise a
   plain sentence; Molly shows it to the user.
2. (Recommended) Set a token so only Molly can submit jobs:
   `MOLLY_SERVICE_TOKEN` in the environment, and save the same
   value as the profile's API key in Molly.
3. Run it:

   ```text
   py deploy/reference_server.py
   ```

   It listens on `http://127.0.0.1:8000` (`MOLLY_SERVICE_PORT` to
   change). For a wiring check only, `MOLLY_DEMO_CUBE=1` makes
   every job return a demo cube — that is plumbing, not generation.

## Connect it in Molly

1. **Settings → Models → add a Generation service**:
   address `http://127.0.0.1:8000`, adapter “Direct service
   (Molly protocol)”, key = your token if you set one.
2. **Test connection** — Molly reads `/molly/v1/capabilities` and
   tells you whether the service takes text, an image, or both.
3. Make a model. Molly submits with a client-chosen job id; if the
   reply is lost, it asks for that id instead of resubmitting, and
   it reconnects to the same job up to five times.

## Acceptance (still to do)

Replace the demo/backend stub with your real model, generate one
asset end to end, export it from Molly, reopen the GLB, and record
the result. Only then does this platform leave NOT ACCEPTED.
