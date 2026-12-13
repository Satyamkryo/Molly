#!/usr/bin/env python3
"""Minimal reference server speaking Molly service protocol v1.

Standard library only. This is a skeleton: it wires the protocol
(capabilities, client-chosen job ids, polling, cancel, result
fetch) but it does NOT generate anything until you implement
``generate_glb`` below with your own model code.

For plumbing checks only, set MOLLY_DEMO_CUBE=1 and the server
returns a small demo cube GLB for every job. That proves the
wiring between Molly and this server - it is not a real
generation and must never be presented as one.

Environment:
  MOLLY_SERVICE_PORT   port to listen on (default 8000)
  MOLLY_SERVICE_TOKEN  if set, requests need "Authorization: Bearer <token>"
  MOLLY_DEMO_CUBE      "1" enables the demo cube backend (plumbing only)

Run:  py deploy/reference_server.py   (or python3 ...)
"""

import base64
import json
import os
import struct
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(os.environ.get("MOLLY_SERVICE_PORT", "8000"))
TOKEN = os.environ.get("MOLLY_SERVICE_TOKEN", "")
DEMO_CUBE = os.environ.get("MOLLY_DEMO_CUBE", "") == "1"


# ---------------------------------------------------------------------------
# TODO(owner): implement your real generation here.
# ---------------------------------------------------------------------------
def generate_glb(prompt, images_b64, params, cancelled=None):
    """Return GLB bytes for one job, or raise with a plain message.

    ``prompt`` is the text description (or None for image jobs),
    ``images_b64`` is a list of base64 reference images, ``params``
    is Molly's extra parameters object, and ``cancelled`` is a
    ``threading.Event`` set when the client cancels this job: poll
    ``cancelled.is_set()`` during long computations and stop early
    (raise, or return — a result computed after cancellation is
    discarded by the server either way). Load your model, run it,
    and return the .glb file bytes. Until this is implemented,
    jobs fail with a clear "backend not configured" error.
    """
    raise RuntimeError(
        "backend not configured: implement generate_glb() in "
        "deploy/reference_server.py with your own model code"
    )


# ---------------------------------------------------------------------------
# Demo cube backend (plumbing checks only, MOLLY_DEMO_CUBE=1)
# ---------------------------------------------------------------------------
def demo_cube_glb():
    faces = [
        ((1, 0, 0), [(1, -1, -1), (1, 1, -1), (1, 1, 1), (1, -1, 1)]),
        ((-1, 0, 0), [(-1, -1, 1), (-1, 1, 1), (-1, 1, -1), (-1, -1, -1)]),
        ((0, 1, 0), [(-1, 1, -1), (-1, 1, 1), (1, 1, 1), (1, 1, -1)]),
        ((0, -1, 0), [(-1, -1, -1), (1, -1, -1), (1, -1, 1), (-1, -1, 1)]),
        ((0, 0, 1), [(-1, -1, 1), (1, -1, 1), (1, 1, 1), (-1, 1, 1)]),
        ((0, 0, -1), [(1, -1, -1), (-1, -1, -1), (-1, 1, -1), (1, 1, -1)]),
    ]
    positions, normals, indices = [], [], []
    for normal, corners in faces:
        base = len(positions)
        for corner in corners:
            positions.append(corner)
            normals.append(normal)
        indices += [base, base + 1, base + 2, base, base + 2, base + 3]
    binary = bytearray()
    for vertex in positions:
        binary += struct.pack("<3f", *vertex)
    for normal in normals:
        binary += struct.pack("<3f", *normal)
    index_offset = len(binary)
    for index in indices:
        binary += struct.pack("<I", index)
    while len(binary) % 4:
        binary += b"\x00"
    pos_len = len(positions) * 12
    norm_len = len(normals) * 12
    idx_len = len(indices) * 4
    doc = {
        "asset": {"version": "2.0", "generator": "molly reference server demo"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "Model"}],
        "meshes": [{"name": "Model", "primitives": [{
            "attributes": {"POSITION": 0, "NORMAL": 1},
            "indices": 2,
            "mode": 4,
        }]}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": len(positions),
             "type": "VEC3", "min": [-1, -1, -1], "max": [1, 1, 1]},
            {"bufferView": 1, "componentType": 5126, "count": len(normals), "type": "VEC3"},
            {"bufferView": 2, "componentType": 5125, "count": len(indices), "type": "SCALAR"},
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": pos_len},
            {"buffer": 0, "byteOffset": pos_len, "byteLength": norm_len},
            {"buffer": 0, "byteOffset": index_offset, "byteLength": idx_len},
        ],
        "buffers": [{"byteLength": len(binary)}],
    }
    js = json.dumps(doc).encode()
    js += b" " * ((4 - len(js) % 4) % 4)
    total = 12 + 8 + len(js) + 8 + len(binary)
    out = bytearray()
    out += b"glTF" + struct.pack("<II", 2, total)
    out += struct.pack("<I", len(js)) + b"JSON" + js
    out += struct.pack("<I", len(binary)) + b"BIN\x00" + binary
    return bytes(out)


# ---------------------------------------------------------------------------
# Protocol wiring (Molly service protocol v1)
# ---------------------------------------------------------------------------
CAPABILITIES = {
    "protocol": "molly/v1",
    "inputs": ["text", "image"],
    "outputs": ["glb"],
    # Optional: model ids this service offers, shown in Molly's
    # model picker. Replace with your real backend's names.
    "models": ["demo-cube"],
    "supportsEdit": False,
    "supportsRegionEdit": False,
    "supportsMultiView": False,
    "supportsTexturing": False,
    "reportsProgress": False,
    "maxImages": 4,
}

jobs = {}
jobs_lock = threading.Lock()


def run_job(job):
    # The cancellation handle is wired to the same flag DELETE sets,
    # so the active computation can stop instead of running to
    # completion pointlessly. (Molly's own lease checks remain the
    # backstop: a result that lands after cancellation/lease loss is
    # rejected on her side and never becomes an asset version.)
    cancelled = job["cancel_event"]
    try:
        if DEMO_CUBE:
            result = demo_cube_glb()
        else:
            # Hand the selected model to the backend inside params
            # (only when Molly sent one) so generate_glb can pick
            # its model without a signature change.
            params = dict(job["params"])
            if job.get("model"):
                params["model"] = job["model"]
            result = generate_glb(
                job["prompt"], job["images"], params, cancelled
            )
        if cancelled.is_set():
            return  # cancelled mid-flight: discard the result
        # A real backend should validate these bytes are a GLB; the
        # demo writer above produces a valid one.
        with jobs_lock:
            if job["cancelled"]:
                return
            job["result"] = base64.b64encode(result).decode()
            job["error"] = None
    except Exception as exc:  # backend failure -> plain job error
        with jobs_lock:
            if not job["cancelled"]:
                job["error"] = str(exc)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):  # keep the console quiet
        pass

    def _authorized(self):
        if not TOKEN:
            return True
        return self.headers.get("Authorization", "") == f"Bearer {TOKEN}"

    def _send_json(self, code, payload):
        body = json.dumps(payload).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _read_json(self):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        return json.loads(raw.decode() or "{}")

    def _job_view(self, job):
        # Poll-driven lifecycle for the skeleton: first poll
        # running, then succeeded/failed once the backend thread
        # has finished. Real backends can report truer stages.
        if job["cancelled"]:
            status = "cancelled"
        elif job["error"] is not None:
            status = "failed"
        elif job["result"] is not None:
            status = "succeeded"
        else:
            status = "running" if job["polls"] >= 1 else "queued"
        view = {
            "id": job["id"],
            "status": status,
            "stage": "Generating" if status == "running" else None,
            # No measured progress in this skeleton: never invent a
            # percentage (the client reports stage names only).
            "progress": None,
            "error": job["error"],
            # Echo the model Molly selected on the profile, when
            # the submission carried one (older clients omit it).
            "model": job.get("model"),
        }
        return view

    def do_GET(self):
        if not self._authorized():
            return self._send_json(401, {"error": "unauthorized"})
        parts = [p for p in self.path.split("/") if p]
        if parts == ["molly", "v1", "capabilities"]:
            return self._send_json(200, CAPABILITIES)
        if len(parts) == 4 and parts[:2] == ["molly", "v1"] and parts[2] == "jobs":
            with jobs_lock:
                job = jobs.get(parts[3])
                if job is None:
                    return self._send_json(404, {"error": "no such job"})
                job["polls"] += 1
                return self._send_json(200, self._job_view(job))
        if len(parts) == 5 and parts[:2] == ["molly", "v1"] and parts[2] == "jobs" and parts[4] == "result":
            with jobs_lock:
                job = jobs.get(parts[3])
                if job is None or job["result"] is None:
                    return self._send_json(404, {"error": "result not ready"})
                data = base64.b64decode(job["result"])
            self.send_response(200)
            self.send_header("Content-Type", "model/gltf-binary")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        return self._send_json(404, {"error": "not found"})

    def do_POST(self):
        if not self._authorized():
            return self._send_json(401, {"error": "unauthorized"})
        parts = [p for p in self.path.split("/") if p]
        if parts == ["molly", "v1", "jobs"]:
            try:
                body = self._read_json()
            except Exception:
                return self._send_json(400, {"error": "invalid job"})
            job_id = str(body.get("id") or "")
            if not job_id:
                return self._send_json(400, {"error": "job id required"})
            with jobs_lock:
                existing = jobs.get(job_id)
                if existing is not None:
                    # Idempotent by client-chosen id: Molly may ask
                    # about this job again; never run it twice.
                    return self._send_json(200, self._job_view(existing))
                job = {
                    "id": job_id,
                    "prompt": body.get("prompt"),
                    "images": body.get("images") or [],
                    "params": body.get("params") or {},
                    # Optional selected model (omitted by older
                    # clients); a real backend picks its model
                    # from this when present.
                    "model": body.get("model"),
                    "polls": 0,
                    "cancelled": False,
                    "cancel_event": threading.Event(),
                    "result": None,
                    "error": None,
                }
                jobs[job_id] = job
            threading.Thread(target=run_job, args=(job,), daemon=True).start()
            return self._send_json(
                202, {"id": job_id, "status": "queued", "model": job["model"]}
            )
        return self._send_json(404, {"error": "not found"})

    def do_DELETE(self):
        if not self._authorized():
            return self._send_json(401, {"error": "unauthorized"})
        parts = [p for p in self.path.split("/") if p]
        if len(parts) == 4 and parts[:2] == ["molly", "v1"] and parts[2] == "jobs":
            with jobs_lock:
                job = jobs.get(parts[3])
                if job is not None:
                    job["cancelled"] = True
                    job["cancel_event"].set()
            return self._send_json(200, {"id": parts[3], "status": "cancelled"})
        return self._send_json(404, {"error": "not found"})


if __name__ == "__main__":
    server = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    print(f"molly reference server on http://127.0.0.1:{PORT} "
          f"(demo cube: {'on' if DEMO_CUBE else 'off'})")
    server.serve_forever()
