"""Dev-only OpenAI-compatible mock for end-to-end checks (NOT a real model).

Serves the three endpoints Molly's chat and picture connections use,
with deterministic replies shaped exactly like the Rust test mock
(`src-tauri/src/testsupport`):

  GET  /v1/models                model list (vision-capable chat model)
  POST /v1/chat/completions      SSE stream; structured role calls get
                                 valid JSON for the role that asked
  POST /v1/images/generations    a 1x1 PNG as b64_json

Delays can be set through the environment so the timing of the app's
workflows can be observed (and asserted by scripts/e2e-mock.mjs):

  MOLLY_MOCK_PORT                  port to listen on (default 18080)
  MOLLY_MOCK_TOKEN_DELAY_MS        pause between streamed reply tokens (20)
  MOLLY_MOCK_REPLY_DELAY_MS        pause before the first reply token (300)
  MOLLY_MOCK_EXTRACTION_DELAY_MS   pause before a structured role answer (1200)
  MOLLY_MOCK_IMAGE_DELAY_MS        pause before the picture answer (600)

Standard library only. This is plumbing for tests, not a product
component; nothing here ships with the app.
"""

import base64
import json
import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(os.environ.get("MOLLY_MOCK_PORT", "18080"))
TOKEN_DELAY_MS = int(os.environ.get("MOLLY_MOCK_TOKEN_DELAY_MS", "20"))
REPLY_DELAY_MS = int(os.environ.get("MOLLY_MOCK_REPLY_DELAY_MS", "300"))
EXTRACTION_DELAY_MS = int(os.environ.get("MOLLY_MOCK_EXTRACTION_DELAY_MS", "1200"))
IMAGE_DELAY_MS = int(os.environ.get("MOLLY_MOCK_IMAGE_DELAY_MS", "600"))

# 1x1 PNG (valid signature + IHDR/IDAT/IEND).
PNG_1X1_B64 = (
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
)
# The fixture above must decode to real PNG bytes; a known-good 1x1
# transparent PNG is used instead if the short one is ever rejected.
PNG_1X1_KNOWN = (
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="
)

REPLY_TEXT = (
    "Lovely idea — I can picture that worn treasure chest already. "
    "Tell me if the lid should open, and I will keep the brief ready for you."
)

REPLY_QUESTION = "Sure — a couple of quick questions first."
REPLY_MAKING = "Making it now — a cute cartoon cat sitting down."

CAT_BRIEF = {
    "title": "Cute orange cat",
    "intendedUse": "mobile game",
    "mustHaves": ["sitting down", "big eyes"],
    "preferences": ["orange tabby"],
    "style": "cute cartoon",
    "materials": [],
    "polygonTarget": 5000,
}

BRIEF_JSON = json.dumps(
    {
        "brief": {
            "title": "Worn treasure chest",
            "intendedUse": "mobile game",
            "mustHaves": ["curved lid", "iron bands"],
            "preferences": [],
            "style": "stylised",
            "materials": ["wood", "iron"],
            "polygonTarget": 5000,
        },
        "requestedTool": None,
        "appAction": None,
        "choices": None,
    }
)

CHOICES_JSON = json.dumps(
    {
        "brief": None,
        "requestedTool": None,
        "appAction": None,
        "choices": {
            "questions": [
                {
                    "question": "What are you picturing?",
                    "options": ["A character", "An object"],
                    "recommended": 0,
                },
                {
                    "question": "What style are you picturing?",
                    "options": ["Cute cartoon", "Realistic"],
                    "recommended": 0,
                },
            ]
        },
    }
)

PICTURE_START_JSON = json.dumps(
    {
        "brief": CAT_BRIEF,
        "requestedTool": None,
        "appAction": {"action": "create_reference_image", "value": None},
        "choices": None,
    }
)

ARTIST_JSON = json.dumps(
    {
        "imagePrompt": "a reference picture of a worn treasure chest, three-quarter view",
        "localizedEdit": False,
    }
)

CREATOR_JSON = json.dumps(
    {
        "prompt": "a worn treasure chest with a curved lid and iron bands, stylised",
        "route": "text",
    }
)

CHAT_TITLE = "Worn Treasure Chest"


def last_user_text(body):
    """The latest user message's text from a chat request body."""
    for message in reversed(body.get("messages") or []):
        if message.get("role") != "user":
            continue
        content = message.get("content")
        if isinstance(content, str):
            return content
        if isinstance(content, list):
            return " ".join(
                part.get("text", "")
                for part in content
                if isinstance(part, dict) and isinstance(part.get("text"), str)
            )
    return ""


def structured_role_reply(body):
    """Answers a structured role call by the shape it asked for."""
    body_text = json.dumps(body)
    if "Return only a JSON object" not in body_text:
        return None
    if "imagePrompt" in body_text:
        return ARTIST_JSON
    if "requestedTool" in body_text:
        # Main Chat's proposal call. The conversation so far rides in
        # the user message: a vague request gets choice chips; the
        # answer to the question then starts the picture itself.
        if "Cute cartoon" in body_text:
            return PICTURE_START_JSON
        if "lets create an image" in body_text.lower():
            return CHOICES_JSON
        return BRIEF_JSON
    if '"route"' in body_text:
        return CREATOR_JSON
    return None


def log(message):
    sys.stderr.write(f"[mock-openai] {message}\n")
    sys.stderr.flush()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # keep the console quiet
        pass

    def _read_json(self):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length > 0 else b"{}"
        try:
            return json.loads(raw.decode("utf-8", errors="replace"))
        except Exception:
            return {}

    def _send_json(self, status, payload):
        data = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _sse_headers(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True

    def _sse_token(self, token):
        payload = json.dumps({"choices": [{"delta": {"content": token}}]})
        self.wfile.write(f"data: {payload}\n\n".encode("utf-8"))
        self.wfile.flush()

    def _sse_done(self):
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()

    def _stream_text(self, text, first_delay_ms, token_delay_ms):
        self._sse_headers()
        if first_delay_ms > 0:
            time.sleep(first_delay_ms / 1000.0)
        # Split into word-sized chunks, like a streaming model.
        words = text.split(" ")
        for index, word in enumerate(words):
            chunk = word if index == len(words) - 1 else word + " "
            try:
                self._sse_token(chunk)
            except (BrokenPipeError, ConnectionResetError):
                return
            if token_delay_ms > 0 and index < len(words) - 1:
                time.sleep(token_delay_ms / 1000.0)
        try:
            self._sse_done()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/v1/models":
            return self._send_json(
                200,
                {
                    "object": "list",
                    "data": [
                        {"id": "vision-a", "input_modalities": ["text", "image"]},
                        {"id": "muse-image-1.0"},
                        {"id": "text-only-b", "input_modalities": ["text"]},
                    ],
                },
            )
        if path == "/health":
            return self._send_json(200, {"ok": True})
        return self._send_json(404, {"error": "not found"})

    def do_POST(self):
        path = self.path.split("?")[0]
        if path == "/v1/chat/completions":
            body = self._read_json()
            body_text = json.dumps(body)
            structured = structured_role_reply(body)
            if structured is not None:
                log("structured role call -> JSON answer")
                return self._stream_text(structured, EXTRACTION_DELAY_MS, 0)
            if "You name chats in a 3D asset app" in body_text:
                log("chat title call")
                return self._stream_text(CHAT_TITLE, 50, 0)
            last = last_user_text(body).lower()
            if "cute cartoon" in last or "create an image of" in last:
                log("chat reply stream (starts the picture)")
                return self._stream_text(REPLY_MAKING, REPLY_DELAY_MS, TOKEN_DELAY_MS)
            if "create an image" in last:
                log("chat reply stream (asks a question)")
                return self._stream_text(REPLY_QUESTION, REPLY_DELAY_MS, TOKEN_DELAY_MS)
            log("chat reply stream")
            return self._stream_text(REPLY_TEXT, REPLY_DELAY_MS, TOKEN_DELAY_MS)
        if path == "/v1/images/generations":
            self._read_json()
            log("image generation")
            time.sleep(IMAGE_DELAY_MS / 1000.0)
            return self._send_json(200, {"data": [{"b64_json": PNG_1X1_KNOWN}]})
        return self._send_json(404, {"error": "not found"})


def main():
    port = PORT
    args = sys.argv[1:]
    if "--port" in args:
        port = int(args[args.index("--port") + 1])
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    log(
        f"listening on http://127.0.0.1:{port}/v1 "
        f"(reply {REPLY_DELAY_MS}ms + {TOKEN_DELAY_MS}ms/token, "
        f"extraction {EXTRACTION_DELAY_MS}ms, image {IMAGE_DELAY_MS}ms)"
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
