"""Browser smoke for stale-book actions during hash navigation."""
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from urllib.request import urlopen

from playwright.sync_api import expect, sync_playwright

APP = Path(__file__).resolve().parents[1]


class ReaderNavigation(unittest.TestCase):
    def test_old_reader_is_inert_until_navigation_settles(self):
        from browser_parity import navigation
        binary = Path(os.environ["OPENBOOK_RUST_BIN"]).resolve(strict=True)
        with tempfile.TemporaryDirectory() as temporary, sync_playwright() as automation:
            navigation(binary, automation, Path(temporary))

    def exercise(self, automation, origin):
        browser = automation.chromium.launch(
            executable_path=os.environ.get("OPENBOOK_CHROMIUM"), args=["--no-sandbox"])
        page = browser.new_page(service_workers="block", viewport={"width":1280,"height":800})
        root = page.locator("#reader")
        pending = []
        page.route("**/api/book/second", lambda request: pending.append(request))
        page.goto(origin + "/?mode=desk#/read/first/C001")
        expect(page).to_have_title("第一本 · OpenBook Project")
        draft = page.locator("#content .blk[contenteditable=true]").first
        draft.fill("第一本未保存")
        page.evaluate("location.hash='#/read/second/C001'")
        expect(root).to_have_attribute("aria-busy","true")
        expect(page).to_have_title("第一本 · OpenBook Project")
        self.assertTrue(root.evaluate("el => el.inert"))
        self.assertFalse(draft.evaluate("el => el === document.activeElement"))
        self.assertEqual(len(pending),1)
        delayed = pending.pop()
        delayed.fulfill(status=503, json={"detail":"慢跳转失败"})
        expect(page.get_by_text("慢跳转失败", exact=True)).to_be_visible()
        expect(root).not_to_have_attribute("aria-busy","true")
        expect(page).to_have_url(origin + "/?mode=desk#/read/first/C001")
        self.assertFalse(root.evaluate("el => el.inert"))
        expect(draft).to_have_text("第一本未保存")

        page.evaluate("location.hash='#/read/second/C001'")
        expect(root).to_have_attribute("aria-busy","true")
        self.assertTrue(root.evaluate("el => el.inert"))
        self.assertEqual(len(pending),1)
        pending.pop().continue_()
        expect(page).to_have_title("第二本 · OpenBook Project")
        expect(root).not_to_have_attribute("aria-busy","true")
        self.assertFalse(root.evaluate("el => el.inert"))
        expect(page.locator("#content")).not_to_contain_text("第一本未保存")
        browser.close()


if __name__ == "__main__":
    unittest.main()
