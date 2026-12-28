#!/usr/bin/env python3
"""Fake Ollama server for smoke runs (standard library only).

Usage: fake_ollama.py <port file> <log file>. Listens on 127.0.0.1 on a free port and writes the port to
<port file> once it is listening. The app is pointed at http://127.0.0.1:<port> through the settings
`language_models.ollama.api_url` and `edit_predictions.ollama.api_url`.

Endpoints the app calls:
  GET  /api/tags      one installed model, `fake-chat`
  POST /api/show      the model's capabilities and context length
  POST /api/chat      a streamed (NDJSON) commit message
  POST /api/generate  an unstreamed edit prediction, the text `println("predicted")`
Every request is logged as one line, `<method> <path> <body>`, the body being the compact JSON the app
sent (empty for a GET).
"""
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT_FILE, LOG_FILE = sys.argv[1], sys.argv[2]
LOCK = threading.Lock()
NOW = "2026-01-01T00:00:00Z"
COMMIT_MESSAGE = "Add a greeting to Main"
PREDICTION = 'println("predicted")'


def log_line(text):
    with LOCK:
        with open(LOG_FILE, "a") as log:
            log.write(text + "\n")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send_body(self, payload, content_type="application/json"):
        data = payload.encode()
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def body(self):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            return json.dumps(json.loads(raw), separators=(",", ":")) if raw else ""
        except ValueError:
            return raw.decode(errors="replace")

    def do_GET(self):
        log_line(f"GET {self.path} ")
        if self.path == "/api/tags":
            model = {
                "name": "fake-chat",
                "modified_at": NOW,
                "size": 1,
                "digest": "0",
                "details": {"format": "gguf", "family": "fake", "parameter_size": "1B", "quantization_level": "Q4"},
            }
            self.send_body(json.dumps({"models": [model]}))
        else:
            self.send_error(404)

    def do_POST(self):
        body = self.body()
        log_line(f"POST {self.path} {body}")
        if self.path == "/api/show":
            self.send_body(json.dumps({"capabilities": [], "model_info": {"general.architecture": "fake", "fake.context_length": 8192}}))
        elif self.path == "/api/chat":
            lines = [
                {"model": "fake-chat", "created_at": NOW, "message": {"role": "assistant", "content": COMMIT_MESSAGE}, "done": False},
                {"model": "fake-chat", "created_at": NOW, "message": {"role": "assistant", "content": ""}, "done": True, "done_reason": "stop"},
            ]
            self.send_body("".join(json.dumps(line) + "\n" for line in lines), "application/x-ndjson")
        elif self.path == "/api/generate":
            self.send_body(json.dumps({"created_at": NOW, "response": PREDICTION, "done": True}))
        else:
            self.send_error(404)


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with open(PORT_FILE, "w") as port_file:
    port_file.write(str(server.server_address[1]))
server.serve_forever()
