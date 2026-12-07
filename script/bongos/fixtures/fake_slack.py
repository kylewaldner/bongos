#!/usr/bin/env python3
"""Fake Slack Web API for smoke runs (standard library only).

Usage: fake_slack.py <port file> <log file>. The server listens on 127.0.0.1 on a free port and
writes the port to <port file> once it is listening; the app is pointed at
http://127.0.0.1:<port>/api/ through BONGOS_SLACK_API_URL. The one token it accepts is read from
the environment variable FAKE_SLACK_TOKEN; any other bearer token is answered `invalid_auth`.

It holds one workspace (Fake Team, user kyle), the channels #general (60 messages, one of them
with a thread of two replies), #team and #release, and answers the methods the bongos client
sends: auth.test, conversations.list, conversations.history, conversations.replies, users.info,
users.list and chat.postMessage (whose posts are kept, so a read shows them). Every request is
logged as `<method> <details> auth=<present|absent>`, one line; the details never hold a header
value, and a refused token logs `refused`.

POST /control changes the state from the scenario (not logged):
- {"op": "ratelimit", "retry_after": S}: the next request, and every request for S seconds after
  it (the window starts at that first limited request), is answered 429 with Retry-After (the
  seconds left of the window, at least 1). The log line reads `<method> ratelimited auth=...`.
- {"op": "revoke"}: from now on every request is answered `token_revoked`.
- {"op": "restore"}: undoes a revoke; the token is accepted again.
"""
import json
import math
import os
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs

PORT_FILE = sys.argv[1]
LOG_FILE = sys.argv[2]
GOOD_TOKEN = os.environ.get("FAKE_SLACK_TOKEN", "")
LIFETIME_SECONDS = 2400

SCOPES = (
    "channels:history,groups:history,im:history,mpim:history,channels:read,groups:read,"
    "im:read,mpim:read,users:read,chat:write"
)
TEAM = {"team": "Fake Team", "team_id": "T0FAKE", "url": "https://fake-team.slack.com/"}
USERS = {
    "U0KYLE": {"id": "U0KYLE", "name": "kyle", "real_name": "Kyle", "profile": {"display_name": "kyle"}},
    "U0ANA": {"id": "U0ANA", "name": "ana", "real_name": "Ana", "profile": {"display_name": "ana"}},
}
CHANNELS = [
    {"id": "C0GENERAL", "name": "general", "is_channel": True},
    {"id": "C0TEAM", "name": "team", "is_channel": True},
    {"id": "C0RELEASE", "name": "release", "is_channel": True},
]
BASE_TS = 1730000000
THREAD_PARENT = 55

LOCK = threading.Lock()
MESSAGES = {channel["id"]: [] for channel in CHANNELS}
REPLIES = {}
NEXT_TS = [BASE_TS + 1000]
STATE = {"revoked": False, "limit_seconds": 0, "limit_until": None}


def ts_of(seconds):
    return "%d.000100" % seconds


for number in range(1, 61):
    message = {
        "type": "message",
        "ts": ts_of(BASE_TS + number),
        "user": "U0ANA" if number % 2 else "U0KYLE",
        "text": "general message %d" % number,
    }
    if number == THREAD_PARENT:
        message["thread_ts"] = message["ts"]
        message["reply_count"] = 2
        REPLIES[message["ts"]] = [
            {"type": "message", "ts": ts_of(BASE_TS + 100 + i), "user": "U0KYLE",
             "text": "thread reply %d" % i, "thread_ts": message["ts"]}
            for i in (1, 2)
        ]
    MESSAGES["C0GENERAL"].append(message)
MESSAGES["C0TEAM"].append({"type": "message", "ts": ts_of(BASE_TS + 70), "user": "U0ANA", "text": "team hello"})
MESSAGES["C0RELEASE"].append({"type": "message", "ts": ts_of(BASE_TS + 80), "user": "U0ANA", "text": "release hello"})


def log(method, details, auth):
    line = "%s%s auth=%s\n" % (method, (" " + details) if details else "", auth)
    with open(LOG_FILE, "a") as handle:
        handle.write(line)


def one_line(text):
    return text.replace("\\", "\\\\").replace("\n", "\\n")


def answer_history(params):
    channel = params.get("channel", "")
    if channel not in MESSAGES:
        return {"ok": False, "error": "channel_not_found"}, "%s" % channel
    latest = params.get("latest")
    limit = int(params.get("limit", "100"))
    newest_first = sorted(MESSAGES[channel], key=lambda m: float(m["ts"]), reverse=True)
    if latest:
        newest_first = [m for m in newest_first if float(m["ts"]) < float(latest)]
    page = newest_first[:limit]
    more = len(newest_first) > limit
    body = {"ok": True, "messages": page, "has_more": more}
    body["response_metadata"] = {"next_cursor": "older" if more else ""}
    return body, "%s latest=%s count=%d" % (channel, latest or "none", len(page))


def answer_replies(params):
    channel = params.get("channel", "")
    thread = params.get("ts", "")
    parent = next((m for m in MESSAGES.get(channel, []) if m["ts"] == thread), None)
    if parent is None:
        return {"ok": False, "error": "thread_not_found"}, "%s %s" % (channel, thread)
    messages = [parent] + REPLIES.get(thread, [])
    return (
        {"ok": True, "messages": messages, "has_more": False, "response_metadata": {"next_cursor": ""}},
        "%s %s count=%d" % (channel, thread, len(messages)),
    )


def answer_post(params):
    channel = params.get("channel", "")
    if channel not in MESSAGES:
        return {"ok": False, "error": "channel_not_found"}, "%s" % channel
    text = params.get("text", "")
    thread = params.get("thread_ts")
    NEXT_TS[0] += 1
    ts = ts_of(NEXT_TS[0])
    message = {"type": "message", "ts": ts, "user": "U0KYLE", "text": text}
    if thread:
        message["thread_ts"] = thread
        REPLIES.setdefault(thread, []).append(message)
        parent = next((m for m in MESSAGES[channel] if m["ts"] == thread), None)
        if parent is not None:
            parent["thread_ts"] = thread
            parent["reply_count"] = parent.get("reply_count", 0) + 1
    else:
        MESSAGES[channel].append(message)
    details = "%s thread=%s text=%s" % (channel, thread or "none", one_line(text))
    return {"ok": True, "channel": channel, "ts": ts, "message": message}, details


def answer(method, params):
    """The body, the extra headers and the log details of a call with the good token."""
    if method == "auth.test":
        body = dict(TEAM, ok=True, user="kyle", user_id="U0KYLE")
        return body, {"x-oauth-scopes": SCOPES}, ""
    if method == "conversations.list":
        channels = [dict(c, is_private=False, is_im=False, is_mpim=False) for c in CHANNELS]
        body = {"ok": True, "channels": channels, "response_metadata": {"next_cursor": ""}}
        return body, {}, "count=%d" % len(channels)
    if method == "conversations.history":
        body, details = answer_history(params)
        return body, {}, details
    if method == "conversations.replies":
        body, details = answer_replies(params)
        return body, {}, details
    if method == "users.info":
        user = USERS.get(params.get("user", ""))
        if user is None:
            return {"ok": False, "error": "user_not_found"}, {}, params.get("user", "")
        return {"ok": True, "user": user}, {}, user["id"]
    if method == "users.list":
        body = {"ok": True, "members": list(USERS.values()), "response_metadata": {"next_cursor": ""}}
        return body, {}, ""
    if method == "chat.postMessage":
        body, details = answer_post(params)
        return body, {}, details
    return {"ok": False, "error": "unknown_method"}, {}, ""


def limited_now():
    """Seconds left of the rate-limit window, opening it on the first limited request; 0 when none."""
    now = time.monotonic()
    if STATE["limit_until"] is None and STATE["limit_seconds"]:
        STATE["limit_until"] = now + STATE["limit_seconds"]
        STATE["limit_seconds"] = 0
    if STATE["limit_until"] is None:
        return 0
    left = STATE["limit_until"] - now
    if left <= 0:
        STATE["limit_until"] = None
        return 0
    return max(1, math.ceil(left))


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, status, payload, headers=None):
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def params(self, raw):
        content_type = self.headers.get("Content-Type", "")
        if content_type.startswith("application/json"):
            try:
                value = json.loads(raw or b"{}")
            except ValueError:
                return {}
            return {k: v for k, v in value.items() if isinstance(v, str)}
        return {k: v[0] for k, v in parse_qs(raw.decode("utf-8", "replace")).items()}

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length)
        if self.path == "/control":
            try:
                body = json.loads(raw or b"{}")
            except ValueError:
                self.reply(400, {"ok": False})
                return
            with LOCK:
                if body.get("op") == "ratelimit":
                    STATE["limit_seconds"] = int(body.get("retry_after", 5))
                    STATE["limit_until"] = None
                elif body.get("op") == "revoke":
                    STATE["revoked"] = True
                elif body.get("op") == "restore":
                    STATE["revoked"] = False
                else:
                    self.reply(400, {"ok": False})
                    return
            self.reply(200, {"ok": True})
            return
        method = self.path.rsplit("/", 1)[-1]
        authorization = self.headers.get("Authorization")
        auth = "present" if authorization else "absent"
        if not authorization:
            log(method, "", auth)
            self.reply(200, {"ok": False, "error": "not_authed"})
            return
        with LOCK:
            if not GOOD_TOKEN or authorization != "Bearer " + GOOD_TOKEN:
                log(method, "refused", auth)
                self.reply(200, {"ok": False, "error": "invalid_auth"})
                return
            if STATE["revoked"]:
                log(method, "revoked", auth)
                self.reply(200, {"ok": False, "error": "token_revoked"})
                return
            left = limited_now()
            if left:
                log(method, "ratelimited", auth)
                self.reply(429, {"ok": False, "error": "ratelimited"}, {"Retry-After": str(left)})
                return
            body, headers, details = answer(method, self.params(raw))
            log(method, details, auth)
        self.reply(200, body, headers)


def watchdog():
    time.sleep(LIFETIME_SECONDS)
    # A scenario that dies without stopping the fake must not leave it behind.
    os._exit(0)


open(LOG_FILE, "a").close()
server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
threading.Thread(target=watchdog, daemon=True).start()
with open(PORT_FILE + ".tmp", "w") as handle:
    handle.write(str(server.server_address[1]))
os.replace(PORT_FILE + ".tmp", PORT_FILE)
server.serve_forever()
