#!/usr/bin/env python3
"""Fake Notion API server for smoke runs (standard library only).

Usage:
  fake_notion.py --port-file <path> [--log <path>] [--rate-limit-once [<path substring>]]
  fake_notion.py --edit <block id> <text> --port-file <path>

The server listens on 127.0.0.1 on a free port and writes the port to the port file once it is
listening; the app is pointed at http://127.0.0.1:<port> through BONGOS_NOTION_API_URL. Paths are
served with or without a leading /v1. It runs until killed.

Canned state (ids are dashed UUIDs; any dashing or case is accepted in requests):
  Smoke Notes   11111111-1111-1111-1111-111111111111  heading_1, paragraphs, a bulleted_list_item
                with one nested child, and a child_database block titled "Tasks".
  Big Page      22222222-2222-2222-2222-222222222222  250 paragraph blocks (exercises cursors).
  Private Page  33333333-3333-3333-3333-333333333333  not shared: every request touching it or
                its blocks answers 404 object_not_found.

Endpoints: GET users/me, GET pages/{id}, GET blocks/{id}/children, PATCH blocks/{id}/children
(optional "after"), PATCH blocks/{id}, DELETE blocks/{id}, PATCH pages/{id} (properties.title),
POST pages, POST search. Every request is logged as `<METHOD> <path> auth=<present|absent>`, one
line, never the value of the Authorization header. A missing Authorization header is answered
normally.

--rate-limit-once [substring]: the first request whose path contains the substring (default
"/blocks/") answers 429 with Retry-After: 1; later ones succeed.

Teammate simulation: POST /__control/edit {"block": id, "text": text} replaces the block's rich
text with plain text and bumps its last_edited_time. The --edit mode posts it to a running server.
"""
import argparse
import datetime
import json
import os
import sys
import threading
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PAGE_SIZE_MAX = 100
SMOKE_ID = "11111111111111111111111111111111"
BIG_ID = "22222222222222222222222222222222"
PRIVATE_ID = "33333333333333333333333333333333"

LOCK = threading.Lock()
PAGES = {}
BLOCKS = {}
COUNTER = [0]
RATE = {"substring": None, "used": False}
LOG = {"file": None}


class ApiError(Exception):
    def __init__(self, status, code, message, headers=None):
        super().__init__(message)
        self.status = status
        self.code = code
        self.message = message
        self.headers = headers or {}


def norm(value):
    return str(value).replace("-", "").lower()


def dashed(h):
    return "%s-%s-%s-%s-%s" % (h[0:8], h[8:12], h[12:16], h[16:20], h[20:32])


def tick():
    COUNTER[0] += 1
    return COUNTER[0]


def stamp():
    base = datetime.datetime(2026, 1, 1, tzinfo=datetime.timezone.utc)
    moment = base + datetime.timedelta(seconds=tick())
    return moment.strftime("%Y-%m-%dT%H:%M:%S.000Z")


def new_id():
    return "%020x%012x" % (0x40008000, tick())


def rich(text):
    return [{"type": "text", "text": {"content": text, "link": None}, "plain_text": text,
             "annotations": {"bold": False, "italic": False, "strikethrough": False,
                             "underline": False, "code": False, "color": "default"},
             "href": None}]


def add_block(parent, kind, payload, page, block_id=None, after=None):
    bid = block_id or new_id()
    container = PAGES[parent] if parent in PAGES else BLOCKS[parent]
    BLOCKS[bid] = {"id": bid, "type": kind, "payload": payload, "children": [], "archived": False,
                   "edited": stamp(), "page": page, "parent": parent}
    if after is not None and after in container["children"]:
        container["children"].insert(container["children"].index(after) + 1, bid)
    else:
        container["children"].append(bid)
    return bid


def add_new(parent, page, spec, after=None):
    """Create a block from a request body entry, with nested children; returns its id."""
    kind = spec.get("type")
    if not kind:
        raise ApiError(400, "validation_error", "block type is required")
    payload = dict(spec.get(kind) or {})
    nested = payload.pop("children", None) or spec.get("children") or []
    bid = add_block(parent, kind, payload, page, after=after)
    for child in nested:
        add_new(bid, page, child)
    return bid


def paragraph(text):
    return {"rich_text": rich(text)}


def add_page(page_id, title, parent=None, shared=True):
    PAGES[page_id] = {"id": page_id, "title": title, "children": [], "edited": stamp(),
                      "shared": shared, "parent": parent or {"type": "workspace", "workspace": True}}


def seed():
    add_page(SMOKE_ID, "Smoke Notes")
    add_block(SMOKE_ID, "heading_1", paragraph("Smoke heading"), SMOKE_ID)
    add_block(SMOKE_ID, "paragraph", paragraph("First paragraph"), SMOKE_ID)
    add_block(SMOKE_ID, "paragraph", paragraph("Second paragraph"), SMOKE_ID)
    bullet = add_block(SMOKE_ID, "bulleted_list_item", paragraph("A bullet"), SMOKE_ID)
    add_block(bullet, "paragraph", paragraph("Nested child"), SMOKE_ID)
    add_block(SMOKE_ID, "paragraph", paragraph("Last paragraph"), SMOKE_ID)
    add_block(SMOKE_ID, "child_database", {"title": "Tasks"}, SMOKE_ID)
    add_page(BIG_ID, "Big Page")
    for n in range(250):
        add_block(BIG_ID, "paragraph", paragraph("Big paragraph %d" % n), BIG_ID)
    add_page(PRIVATE_ID, "Private Page", shared=False)
    add_block(PRIVATE_ID, "paragraph", paragraph("Secret"), PRIVATE_ID)


def not_found(kind, ident):
    return ApiError(404, "object_not_found",
                    "Could not find %s with ID: %s. Make sure the relevant pages and databases "
                    "are shared with your integration." % (kind, dashed(ident)))


def get_page(ident):
    page = PAGES.get(ident)
    if page is None or not page["shared"]:
        raise not_found("page", ident)
    return page


def get_block(ident):
    block = BLOCKS.get(ident)
    if block is None or not PAGES[block["page"]]["shared"]:
        raise not_found("block", ident)
    return block


def container(ident):
    if ident in PAGES:
        return get_page(ident)
    return get_block(ident)


def block_json(block):
    out = {"object": "block", "id": dashed(block["id"]), "type": block["type"],
           "has_children": any(not BLOCKS[c]["archived"] for c in block["children"]),
           "archived": block["archived"], "last_edited_time": block["edited"]}
    out[block["type"]] = block["payload"]
    return out


def page_json(page):
    return {"object": "page", "id": dashed(page["id"]),
            "url": "https://www.notion.so/" + page["id"], "archived": False,
            "last_edited_time": page["edited"], "parent": page["parent"],
            "properties": {"title": {"id": "title", "type": "title", "title": rich(page["title"])}}}


def title_of(properties):
    parts = ((properties or {}).get("title") or {}).get("title")
    if parts is None:
        raise ApiError(400, "validation_error", "properties.title.title is required")
    return "".join(p.get("plain_text") or (p.get("text") or {}).get("content", "") for p in parts)


def error_json(status, code, message):
    return {"object": "error", "status": status, "code": code, "message": message}


def children_list(ident, query):
    owner = container(ident)
    live = [c for c in owner["children"] if not BLOCKS[c]["archived"]]
    try:
        start = int(query.get("start_cursor", [""])[0] or 0)
        size = int(query.get("page_size", [""])[0] or PAGE_SIZE_MAX)
    except ValueError:
        raise ApiError(400, "validation_error", "bad cursor or page_size")
    size = max(1, min(size, PAGE_SIZE_MAX))
    chunk = live[start:start + size]
    more = start + size < len(live)
    return {"object": "list", "results": [block_json(BLOCKS[c]) for c in chunk],
            "has_more": more, "next_cursor": str(start + size) if more else None}


def route(method, path, query, body):
    parts = [p for p in path.split("/") if p]
    if parts and parts[0] == "v1":
        parts = parts[1:]
    if parts[:2] == ["__control", "edit"] and method == "POST":
        block = get_block(norm(body.get("block", "")))
        block["payload"]["rich_text"] = rich(str(body.get("text", "")))
        block["edited"] = stamp()
        return {"ok": True}
    if parts == ["users", "me"] and method == "GET":
        return {"object": "user", "bot": {"workspace_name": "Fake Workspace"}}
    if len(parts) == 2 and parts[0] == "pages" and method == "GET":
        return page_json(get_page(norm(parts[1])))
    if len(parts) == 2 and parts[0] == "pages" and method == "PATCH":
        page = get_page(norm(parts[1]))
        page["title"] = title_of(body.get("properties"))
        page["edited"] = stamp()
        return page_json(page)
    if parts == ["pages"] and method == "POST":
        parent = body.get("parent") or {}
        pid = norm(parent.get("page_id", ""))
        get_page(pid)
        page_id = new_id()
        add_page(page_id, title_of(body.get("properties")), {"type": "page_id", "page_id": dashed(pid)})
        for child in body.get("children") or []:
            add_new(page_id, page_id, child)
        return page_json(PAGES[page_id])
    if len(parts) == 3 and parts[0] == "blocks" and parts[2] == "children":
        ident = norm(parts[1])
        if method == "GET":
            return children_list(ident, query)
        if method == "PATCH":
            owner = container(ident)
            page = ident if ident in PAGES else owner["page"]
            after = norm(body["after"]) if body.get("after") else None
            if after is not None and after not in owner["children"]:
                raise ApiError(400, "validation_error", "after block is not a child of the parent")
            created = []
            for spec in body.get("children") or []:
                bid = add_new(ident, page, spec, after=after)
                after = bid
                created.append(block_json(BLOCKS[bid]))
            owner["edited"] = stamp()
            return {"object": "list", "results": created, "has_more": False, "next_cursor": None}
    if len(parts) == 2 and parts[0] == "blocks":
        block = get_block(norm(parts[1]))
        if method == "GET":
            return block_json(block)
        if method == "PATCH":
            if block["type"] in body:
                block["payload"].update(body[block["type"]])
            block["edited"] = stamp()
            return block_json(block)
        if method == "DELETE":
            block["archived"] = True
            block["edited"] = stamp()
            return block_json(block)
    if parts == ["search"] and method == "POST":
        needle = str(body.get("query") or "").lower()
        hits = [page_json(p) for p in PAGES.values() if p["shared"] and needle in p["title"].lower()]
        return {"object": "list", "results": hits, "has_more": False, "next_cursor": None}
    raise ApiError(404, "invalid_request_url", "Invalid request URL: %s %s" % (method, path))


def log_line(line):
    if LOG["file"]:
        with open(LOG["file"], "a") as handle:
            handle.write(line + "\n")
            handle.flush()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *args):
        pass

    def reply(self, status, payload, headers=None):
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(data)

    def handle_any(self, method):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        auth = "present" if self.headers.get("Authorization") else "absent"
        split = urllib.parse.urlsplit(self.path)
        try:
            body = json.loads(raw) if raw.strip() else {}
        except ValueError:
            body = None
        with LOCK:
            log_line("%s %s auth=%s" % (method, self.path, auth))
            try:
                if body is None:
                    raise ApiError(400, "invalid_json", "Error parsing JSON body.")
                needle = RATE["substring"]
                if (needle is not None and not RATE["used"] and needle in split.path
                        and not split.path.startswith("/__control")):
                    RATE["used"] = True
                    raise ApiError(429, "rate_limited", "You have been rate limited.",
                                   {"Retry-After": "1"})
                result = route(method, split.path, urllib.parse.parse_qs(split.query), body)
                status, headers = 200, {}
            except ApiError as err:
                result = error_json(err.status, err.code, err.message)
                status, headers = err.status, err.headers
        self.reply(status, result, headers)

    def do_GET(self):
        self.handle_any("GET")

    def do_POST(self):
        self.handle_any("POST")

    def do_PATCH(self):
        self.handle_any("PATCH")

    def do_DELETE(self):
        self.handle_any("DELETE")


def send_edit(port_file, block, text):
    with open(port_file) as handle:
        port = handle.read().strip()
    request = urllib.request.Request(
        "http://127.0.0.1:%s/__control/edit" % port,
        data=json.dumps({"block": block, "text": text}).encode(), method="POST",
        headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=30) as response:
        response.read()
    print("ok")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port-file", required=True)
    parser.add_argument("--log")
    parser.add_argument("--rate-limit-once", nargs="?", const="/blocks/", default=None)
    parser.add_argument("--edit", nargs=2, metavar=("BLOCK", "TEXT"))
    args = parser.parse_args()
    if args.edit:
        send_edit(args.port_file, args.edit[0], args.edit[1])
        return
    LOG["file"] = args.log
    RATE["substring"] = args.rate_limit_once
    seed()
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    tmp = args.port_file + ".tmp"
    with open(tmp, "w") as handle:
        handle.write(str(server.server_address[1]))
    os.replace(tmp, args.port_file)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    sys.exit(main())
