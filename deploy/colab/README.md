# Colab — NOT ACCEPTED

> **NOT ACCEPTED.** This recipe has not been verified on a real
> generation. A notebook that starts a server proves nothing about
> generation; acceptance needs one real asset made through Molly
> against the Colab-hosted service, exported and reopened
> (Product Spec section 9).

## The shape of it

The notebook page itself is **not** a model endpoint (Product
Spec section 3). You need: (1) a process in the notebook speaking
Molly service protocol v1, and (2) a public HTTPS address that
reaches it (a tunnel you control), saved in Molly.

1. In a notebook cell, set `MOLLY_SERVICE_TOKEN` to a secret token
   in the session **before** launching the server, and save the same
   value as the profile API key in Molly. The token is read at
   startup: if you started the server first, restart it with the
   token configured (stop the background process, set the variable,
   relaunch) before opening the tunnel — a tokenless server would
   accept anyone who finds the URL.
2. In a notebook cell, put your model code and the protocol
   routes (see [`../README.md`](../README.md)). The standard-
   library skeleton in [`../reference_server.py`](../reference_server.py)
   can run as-is once you implement `generate_glb()`; run it in a
   background cell (for example `!MOLLY_SERVICE_TOKEN=… python deploy/reference_server.py &`
   after fetching your copy of the file into the session).
3. Expose the port with a tunnel you trust (for example a
   cloudflared quick/ named tunnel or an equivalent you control).
   The tunnel's HTTPS URL is your service address. Notebook page
   URLs never work as endpoints.
4. Expect the address to **expire** when the session ends or the
   tunnel restarts. That is handled on the Molly side: open the
   profile in **Settings → Models**, replace only the address,
   and save — its key, model choice and catalog are preserved.
5. Keep the notebook session alive while generating; a stopped
   runtime loses the server (jobs are in memory), and Molly will
   say plainly that it could not reconnect after five attempts.

## Connect it in Molly

**Settings → Models → Generation service**: address = tunnel URL,
adapter “Direct service (Molly protocol)”, key = your token.
**Test connection** reads capabilities. Make a model only while
the notebook runtime is running.

## Acceptance (still to do)

One real generation through Molly against the running Colab
service, exported and reopened, with the session/tunnel steps you
actually used recorded here. Until then: NOT ACCEPTED.
