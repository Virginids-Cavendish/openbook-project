"""Run using python -m pip install playwright; playwright install chromium.
Set OPENBOOK_CHROMIUM to an existing Chromium executable when needed.
"""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from urllib.request import urlopen

from playwright.sync_api import sync_playwright

APP = Path(__file__).resolve().parents[1]
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from http.client import HTTPConnection
from threading import Thread
from contextlib import contextmanager


@contextmanager
def fault_proxy(port, data):
    """Forward real Rust HTTP; selectively fail one chapter to test cache atomicity."""
    class Proxy(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass
        def forward(self):
            if self.path.startswith("/api/book/test/chapter/"):
                with (data/"requests.txt").open("a") as out:
                    out.write(self.path.rsplit("/",1)[-1]+"\n")
                if self.path.endswith("/C002") and (data/"interrupt").exists():
                    self.send_response(503); self.send_header("Content-Length","0"); self.end_headers()
                    return
            conn=HTTPConnection("127.0.0.1",port,timeout=10)
            try:
                length=int(self.headers.get("Content-Length",0))
                body=self.rfile.read(length) if length else None
                headers={k:v for k,v in self.headers.items() if k.lower() not in ("host","connection")}
                conn.request(self.command,self.path,body=body,headers=headers)
                response=conn.getresponse(); payload=response.read()
                self.send_response(response.status)
                for k,v in response.getheaders():
                    if k.lower() not in ("content-length","transfer-encoding","connection"):
                        self.send_header(k,v)
                self.send_header("Content-Length",str(len(payload)));self.end_headers()
                self.wfile.write(payload)
            finally:
                conn.close()
        do_GET=do_POST=do_PATCH=do_PUT=do_DELETE=forward
    server=ThreadingHTTPServer(("127.0.0.1",0),Proxy)
    worker=Thread(target=server.serve_forever,daemon=True);worker.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown();server.server_close();worker.join()


class OfflineBrowser(unittest.TestCase):
    def test_offline_reader_and_atomic_refresh(self):
        from browser_parity import create_offline_fixture
        from contract import server
        binary=Path(os.environ["OPENBOOK_RUST_BIN"]).resolve(strict=True)
        with tempfile.TemporaryDirectory() as tmp, sync_playwright() as automation:
            data=Path(tmp);create_offline_fixture(data)
            with server(data,data,binary) as port, fault_proxy(port,data) as origin:
                self.exercise(automation,origin,data)

    def exercise(self, automation, origin, data):
        browser = automation.chromium.launch(
            executable_path=os.getenv("OPENBOOK_CHROMIUM"),
            args=["--no-sandbox"])
        context = browser.new_context(viewport={"width": 420, "height": 780})
        page = context.new_page()
        page.on("pageerror", lambda e: print("page error:", e))
        page.goto(origin)
        page.get_by_role("button", name="离线测试书 · 保存离线").click()
        page.get_by_text("已离线保存", exact=True).wait_for()
        result = page.request.get(origin + "/api/offline/book/test")
        self.assertEqual(result.status, 200)
        first = result.json()
        self.assertEqual(len(first["files"]), 6)
        asset = next(path for path in first["files"] if "/image/" in path)
        self.assertEqual(page.request.get(origin + asset).status, 200)
        self.assertEqual(page.request.get(origin + "/api/offline/book/private").status, 404)
        admin = context.request.post(origin + "/api/login", headers={"X-OBL": "1"},
                                     data={"password": "offline-regression-fixture"})
        self.assertEqual(admin.status, 200)
        self.assertEqual(page.request.get(origin + "/api/offline/book/private").status, 404)
        # The browser reads on its normal entry point, not via an internal cache shim.
        page.goto(origin + "/#/read/test/C001")
        page.locator("#content p").first.wait_for()
        wrap = page.locator("#reader-wrap")
        wrap.evaluate("(element) => element.scrollTop = 1400")
        chapter_key = 'reader.position.["test","V1","C001"]'
        page.wait_for_function("key => JSON.parse(localStorage.getItem(key))?.y >= 1000", arg=chapter_key)
        context.set_offline(True)
        page.reload(wait_until="domcontentloaded")
        page.locator("#content p").first.wait_for()
        page.wait_for_function("() => document.querySelector('#reader-wrap').scrollTop >= 1000")
        self.assertEqual(page.evaluate("(async()=>await (await fetch('/api/books')).json())()")["admin"], False)
        self.assertEqual([item["id"] for item in page.evaluate("(async()=>await (await fetch('/api/books')).json())()")["books"]], ["test"])
        self.assertEqual(page.evaluate("(async(path) => (await fetch(path)).status)", asset), 200)
        self.assertEqual(page.evaluate("(async() => (await fetch('/api/book/test/cover')).status)"), 200)
        self.assertIn("原始译文", page.locator("#content").inner_text())
        context.set_offline(False)

        for chapter in ("C001", "C002"):
            file = data / "books/test/数据/V1" / (chapter + ".json")
            values = json.loads(file.read_text())
            values[chapter + "-P001"] = "更新版本"
            file.write_text(json.dumps(values, ensure_ascii=False))
        interrupted = data / "interrupt"
        interrupted.touch()
        checks = data / "requests.txt"
        checks.write_text("")
        update = page.evaluate("""async () => {
            try { return await OpenBookOffline.send('refresh',{id:'test'}); }
            catch(error) { return error.message }
        }""")
        self.assertIn("保留", update)
        self.assertIn("C001", checks.read_text())
        self.assertIn("C002", checks.read_text())
        self.assertNotIn("C003", checks.read_text())
        context.set_offline(True)
        page.reload(wait_until="domcontentloaded")
        page.locator("#content p").first.wait_for()
        self.assertNotIn("更新版本", page.locator("#content").inner_text())
        context.set_offline(False)
        interrupted.unlink()
        checks.write_text("")
        update = page.evaluate("() => OpenBookOffline.send('refresh',{id:'test'})")
        self.assertTrue(update["saved"])
        self.assertNotIn("C003", checks.read_text())
        context.set_offline(True)
        page.reload(wait_until="domcontentloaded")
        page.locator("#content p").first.wait_for()
        self.assertIn("更新版本", page.locator("#content").inner_text())
        context.set_offline(False)
        removed = page.evaluate("() => OpenBookOffline.send('remove',{id:'test'})")
        self.assertFalse(removed["saved"])
        self.assertEqual(page.evaluate("() => OpenBookOffline.send('list')"), [])
        self.assertTrue(page.evaluate("() => OpenBookOffline.send('save',{id:'test'})")["saved"])
        unpublished = page.request.put(origin + "/api/book/test", headers={"X-OBL": "1"}, data={"public": False})
        self.assertEqual(unpublished.status, 200)
        self.assertFalse(page.evaluate("() => OpenBookOffline.send('refresh',{id:'test'})")["saved"])
        self.assertEqual(page.evaluate("() => OpenBookOffline.send('list')"), [])
        browser.close()


if __name__ == "__main__":
    unittest.main()
