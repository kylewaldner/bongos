#!/usr/bin/env python3
"""Self-test of fake_notion.py (standard library only)."""
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
SERVER = os.path.join(HERE, "fake_notion.py")
TOKEN = "secret_distinctive_fake_token_8f3a"
SMOKE = "11111111-1111-1111-1111-111111111111"
BIG = "22222222-2222-2222-2222-222222222222"
PRIVATE = "33333333-3333-3333-3333-333333333333"


class Base(unittest.TestCase):
    extra_args = []

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="step16-fake-notion-")
        self.addCleanup(tmp.cleanup)
        self.port_file = os.path.join(tmp.name, "port")
        self.log_file = os.path.join(tmp.name, "log")
        proc = subprocess.Popen([sys.executable, SERVER, "--port-file", self.port_file,
                                 "--log", self.log_file] + self.extra_args)
        self.addCleanup(self.stop, proc)
        deadline = time.monotonic() + 30
        while not os.path.exists(self.port_file):
            self.assertLess(time.monotonic(), deadline, "server did not start")
            self.assertIsNone(proc.poll(), "server exited")
            time.sleep(0.02)
        with open(self.port_file) as handle:
            self.base = "http://127.0.0.1:%s" % handle.read().strip()

    @staticmethod
    def stop(proc):
        proc.terminate()
        proc.wait(timeout=30)

    def call(self, method, path, body=None, auth=True):
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(self.base + path, data=data, method=method)
        request.add_header("Content-Type", "application/json")
        if auth:
            request.add_header("Authorization", "Bearer " + TOKEN)
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return response.status, json.loads(response.read()), response.headers
        except urllib.error.HTTPError as err:
            return err.code, json.loads(err.read()), err.headers

    def children(self, ident, query=""):
        status, body, _ = self.call("GET", "/v1/blocks/%s/children%s" % (ident, query))
        self.assertEqual(status, 200)
        return body

    def texts(self, ident):
        return [b[b["type"]].get("rich_text", [{}])[0].get("plain_text") for b in
                self.children(ident)["results"]]


class FakeNotionTest(Base):
    def test_users_me_without_v1_prefix(self):
        status, body, _ = self.call("GET", "/users/me")
        self.assertEqual(status, 200)
        self.assertEqual(body["bot"]["workspace_name"], "Fake Workspace")

    def test_paging(self):
        first = self.children(BIG)
        self.assertEqual(len(first["results"]), 100)
        self.assertTrue(first["has_more"])
        second = self.children(BIG, "?start_cursor=" + first["next_cursor"])
        self.assertEqual(len(second["results"]), 100)
        third = self.children(BIG, "?start_cursor=" + second["next_cursor"] + "&page_size=100")
        self.assertEqual(len(third["results"]), 50)
        self.assertFalse(third["has_more"])
        self.assertIsNone(third["next_cursor"])
        self.assertEqual(third["results"][-1]["paragraph"]["rich_text"][0]["plain_text"],
                         "Big paragraph 249")

    def test_smoke_page_shape(self):
        kinds = [b["type"] for b in self.children(SMOKE)["results"]]
        self.assertEqual(kinds[0], "heading_1")
        self.assertIn("child_database", kinds)
        bullet = [b for b in self.children(SMOKE)["results"] if b["type"] == "bulleted_list_item"][0]
        self.assertTrue(bullet["has_children"])
        self.assertEqual(len(self.children(bullet["id"])["results"]), 1)
        status, page, _ = self.call("GET", "/v1/pages/" + SMOKE.replace("-", "").upper())
        self.assertEqual(status, 200)
        self.assertEqual(page["id"], SMOKE)
        self.assertEqual(page["properties"]["title"]["title"][0]["plain_text"], "Smoke Notes")

    def test_append_after_update_delete(self):
        first = self.children(SMOKE)["results"][0]
        spec = {"type": "paragraph", "paragraph": {"rich_text": [
            {"type": "text", "text": {"content": "Inserted"}}]}}
        status, body, _ = self.call("PATCH", "/v1/blocks/%s/children" % SMOKE,
                                    {"children": [spec], "after": first["id"]})
        self.assertEqual(status, 200)
        new = body["results"][0]
        self.assertNotEqual(new["id"], first["id"])
        ids = [b["id"] for b in self.children(SMOKE)["results"]]
        self.assertEqual(ids[1], new["id"])
        status, body, _ = self.call("PATCH", "/v1/blocks/%s/children" % SMOKE,
                                    {"children": [spec]})
        self.assertEqual([b["id"] for b in self.children(SMOKE)["results"]][-1],
                         body["results"][0]["id"])
        before = new["last_edited_time"]
        status, body, _ = self.call("PATCH", "/v1/blocks/" + new["id"], {"paragraph": {"rich_text": [
            {"type": "text", "text": {"content": "Changed"}, "plain_text": "Changed"}]}})
        self.assertEqual(status, 200)
        self.assertEqual(body["paragraph"]["rich_text"][0]["plain_text"], "Changed")
        self.assertGreater(body["last_edited_time"], before)
        status, body, _ = self.call("DELETE", "/v1/blocks/" + new["id"])
        self.assertTrue(body["archived"])
        self.assertNotIn(new["id"], [b["id"] for b in self.children(SMOKE)["results"]])

    def test_nested_children_on_append(self):
        spec = {"type": "bulleted_list_item", "bulleted_list_item": {"rich_text": []},
                "children": [{"type": "paragraph", "paragraph": {"rich_text": []}}]}
        _, body, _ = self.call("PATCH", "/v1/blocks/%s/children" % SMOKE, {"children": [spec]})
        new = body["results"][0]
        self.assertTrue(new["has_children"])
        self.assertEqual(len(self.children(new["id"])["results"]), 1)

    def test_title_create_search(self):
        title = {"title": {"title": [{"type": "text", "text": {"content": "Renamed"}}]}}
        status, page, _ = self.call("PATCH", "/v1/pages/" + SMOKE, {"properties": title})
        self.assertEqual(page["properties"]["title"]["title"][0]["plain_text"], "Renamed")
        status, created, _ = self.call("POST", "/v1/pages", {
            "parent": {"page_id": SMOKE},
            "properties": {"title": {"title": [{"type": "text", "text": {"content": "Fresh Doc"}}]}},
            "children": [{"type": "paragraph", "paragraph": {"rich_text": []}}]})
        self.assertEqual(status, 200)
        self.assertEqual(len(self.children(created["id"])["results"]), 1)
        _, found, _ = self.call("POST", "/v1/search", {"query": "fresh"})
        self.assertEqual([r["id"] for r in found["results"]], [created["id"]])
        _, found, _ = self.call("POST", "/v1/search", {"query": "page"})
        self.assertEqual([r["properties"]["title"]["title"][0]["plain_text"]
                          for r in found["results"]], ["Big Page"])

    def test_private_page_is_404(self):
        for method, path in (("GET", "/v1/pages/" + PRIVATE),
                             ("GET", "/v1/blocks/%s/children" % PRIVATE),
                             ("PATCH", "/v1/pages/" + PRIVATE)):
            status, body, _ = self.call(method, path, {} if method == "PATCH" else None)
            self.assertEqual(status, 404)
            self.assertEqual(body["code"], "object_not_found")
            self.assertEqual(body["object"], "error")
        status, body, _ = self.call("GET", "/v1/blocks/%s/children" % BIG)
        self.assertEqual(status, 200)

    def test_edit_cli(self):
        block = self.children(SMOKE)["results"][1]["id"]
        done = subprocess.run([sys.executable, SERVER, "--edit", block, "Teammate text",
                               "--port-file", self.port_file], capture_output=True, text=True,
                              timeout=60)
        self.assertEqual(done.stdout.strip(), "ok")
        self.assertEqual(self.texts(SMOKE)[1], "Teammate text")

    def test_log_lines(self):
        self.call("GET", "/v1/users/me")
        self.call("GET", "/v1/users/me", auth=False)
        with open(self.log_file) as handle:
            text = handle.read()
        self.assertEqual(text.splitlines(), ["GET /v1/users/me auth=present",
                                             "GET /v1/users/me auth=absent"])
        self.assertNotIn(TOKEN, text)


class RateLimitTest(Base):
    extra_args = ["--rate-limit-once", "/pages/"]

    def test_429_once(self):
        status, body, headers = self.call("GET", "/v1/pages/" + SMOKE)
        self.assertEqual(status, 429)
        self.assertEqual(headers["Retry-After"], "1")
        self.assertEqual(body["code"], "rate_limited")
        status, _, _ = self.call("GET", "/v1/pages/" + SMOKE)
        self.assertEqual(status, 200)
        status, _, _ = self.call("GET", "/v1/pages/" + SMOKE)
        self.assertEqual(status, 200)
        with open(self.log_file) as handle:
            self.assertEqual(len(handle.read().splitlines()), 3)


if __name__ == "__main__":
    unittest.main()
