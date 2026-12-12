# Kaggle — NOT ACCEPTED

> **NOT ACCEPTED.** This recipe has not been verified on a real
> generation. Starting a server in a Kaggle notebook is not
> evidence of generation; acceptance needs one real asset made
> through Molly against the Kaggle-hosted service, exported and
> reopened (Product Spec section 9).

## The shape of it

As with Colab, a notebook page is not an endpoint. You need a
process speaking Molly service protocol v1 plus a public HTTPS
address that reaches it, saved in Molly.

1. In a notebook with a GPU accelerator enabled, set
   `MOLLY_SERVICE_TOKEN` in the session **before** launching the
   server, and save the same value as the profile API key in Molly.
   The token is read at startup: if you started the server first,
   restart it with the token configured before opening the tunnel.
2. Put your model code and the protocol routes (see
   [`../README.md`](../README.md)). The standard-library skeleton
   in [`../reference_server.py`](../reference_server.py) can run
   once you implement `generate_glb()`; start it in the background
   from a cell (with `MOLLY_SERVICE_TOKEN` already set).
3. Expose the port through a tunnel you control (for example a
   cloudflared tunnel or an equivalent). Only the tunnel HTTPS
   URL works as the Molly service address.
4. Sessions and tunnels expire. When the address changes, open
   the profile in **Settings → Models**, replace only the
   address, and save — key, model choice and catalog survive.
5. Jobs live in the server's memory; a dead session means Molly
   reconnects up to five times and then explains plainly.

## Connect it in Molly

**Settings → Models → Generation service**: address = tunnel URL,
adapter “Direct service (Molly protocol)”, key = your token.
**Test connection**, then generate while the session runs.

## Acceptance (still to do)

One real generation through Molly against the running Kaggle
service, exported and reopened, with the exact steps that worked
recorded here. Until then: NOT ACCEPTED.
