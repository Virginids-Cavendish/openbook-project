"""Rust HTTP transaction and restart tests with synthetic data only.

Run from anywhere: python app/tests/transaction_parity.py --rust-bin /path/to/openbook-server
Only one Rust server runs at a time against the temporary fixture.
"""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
WEB = ROOT / "app/web"
PASSWORD = "fictional-密码-fixture"
KEY = "cross-runtime"
FIRST = "C001-P001"
SECOND = "C001-P002"
EMPTY = "C002-P001"
BEFORE = {FIRST: "旧译😀\x7f", SECOND: "旧注码[^A]"}


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False), encoding="utf-8")


def fixture(data):
    folder = data / "books" / KEY
    write_json(folder / "book.json", {
        "id": KEY, "title": "跨运行时合入", "author": "虚构作者", "edition": "V1",
        "public": True, "start": "C001", "color": 1, "count": 2,
        "toc": [{"id": "C001", "title": "第一章", "order": 1},
                {"id": "C002", "title": "第二章", "order": 2}],
    })
    write_json(folder / "数据/原文/C001.json", [
        {"id": FIRST, "kind": "paragraph", "text": "Original one"},
        {"id": SECOND, "kind": "paragraph", "text": "Original note[^A]"},
    ])
    write_json(folder / "数据/原文/C002.json", [
        {"id": EMPTY, "kind": "paragraph", "text": "Original missing translation"},
    ])
    write_json(folder / "数据/V1/C001.json", BEFORE)
    salt = bytes.fromhex("0102030405060708090a0b0c0d0e0f10")
    password_hash = hashlib.scrypt(PASSWORD.encode(), salt=salt, n=32768, r=8, p=3, maxmem=80*1024*1024)
    write_json(data / "account.json", {"salt": salt.hex(), "hash": password_hash.hex()})
    return folder


def request(port, path, method="GET", body=None, cookie=None, timeout=10):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    headers = {"X-OBL": "1", "Content-Type": "application/json"}
    if cookie:
        headers["Cookie"] = cookie
    try:
        conn.request(method, path, json.dumps(body, ensure_ascii=False).encode() if body is not None else None, headers)
        response = conn.getresponse()
        payload = response.read()
        try:
            value = json.loads(payload)
        except (ValueError, UnicodeDecodeError):
            value = payload
        return response.status, value, response.getheader("Set-Cookie")
    finally:
        conn.close()


@contextmanager
def server(data, binary):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {key: val for key, val in os.environ.items() if not key.startswith("OBL_")}
    env.update(OBL_DATA=str(data), OBL_WEB_DIR=str(WEB))
    args = [str(binary), "serve", "--site-only", "--host", "127.0.0.1", "--port", str(port)]
    with tempfile.TemporaryFile(mode="w+") as log:
        proc = subprocess.Popen(args, cwd=ROOT / "app", env=env, stdout=log, stderr=subprocess.STDOUT)
        try:
            for _ in range(200):
                if proc.poll() is not None:
                    log.seek(0)
                    raise RuntimeError(log.read())
                try:
                    if request(port, "/api/books", timeout=1)[0] == 200:
                        break
                except OSError:
                    pass
                time.sleep(.05)
            else:
                log.seek(0)
                raise RuntimeError("server start timed out: " + log.read())
            yield port
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def login(port):
    status, result, cookie = request(port, "/api/login", "POST", {"password": PASSWORD})
    assert status == 200 and result["ok"] and cookie, (status, result)
    assert "HttpOnly" in cookie and "SameSite=strict" in cookie.lower().replace("samesite", "SameSite"), cookie
    return cookie.split(";", 1)[0]


def edit(sid, previous, text):
    return {"id": sid, "previous": previous, "text": text}


def apply(port, cookie, chapter, *selected):
    return request(port, f"/api/book/{KEY}/chapter/{chapter}/contributions",
                   "PATCH", {"edition": "V1", "selected": list(selected)}, cookie)


def undo(port, cookie, chapter, transaction):
    return request(port, f"/api/book/{KEY}/chapter/{chapter}/contributions/undo",
                   "PATCH", {"edition": "V1", "transaction": transaction}, cookie)


def read(path):
    return json.loads(path.read_bytes())


def revision(translated):
    return hashlib.sha256(json.dumps(translated, ensure_ascii=True, separators=(",",":"), sort_keys=True).encode("ascii")).hexdigest()


def checked_apply(port, cookie, chapter, target, data, *selected):
    before = read(target) if target.exists() else {}
    had_file = target.is_file()
    status, result, _ = apply(port, cookie, chapter, *selected)
    assert status == 200, (status, result)
    txn = result["transaction"]
    actual = read(target)
    journal = read(data / "contribution-undo" / (txn + ".json"))
    assert journal == {"book": KEY, "chapter": chapter, "edition": "V1",
                       "after": revision(actual), "previous": before, "hadFile": had_file}, journal
    return txn


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--rust-bin", required=True, type=Path)
    binary = parser.parse_args().rust_bin.resolve(strict=True)
    assert (WEB / "index.html").is_file(), "Cannot locate shared frontend."
    with tempfile.TemporaryDirectory(prefix="openbook-cross-txn-") as tmp:
        data = Path(tmp)
        folder = fixture(data)
        first = folder / "数据/V1/C001.json"
        missing = folder / "数据/V1/C002.json"
        original = folder / "数据/原文/C001.json"
        original_bytes = original.read_bytes()

        # Apply, restart and undo, including an existing Unicode/DEL checksum
        # and a previously absent translated chapter.
        with server(data, binary) as port:
            cookie = login(port)
            t1 = checked_apply(port, cookie, "C001", first, data, edit(FIRST, BEFORE[FIRST], "首轮改稿\x7f☃"))
            t2 = checked_apply(port, cookie, "C002", missing, data, edit(EMPTY, "", "新增😀"))
        with server(data, binary) as port:
            cookie = login(port)
            assert undo(port, cookie, "C001", t1)[0] == 200
            assert read(first) == BEFORE
            assert undo(port, cookie, "C001", t1)[0] == 404
            assert undo(port, cookie, "C002", t2)[0] == 200
            assert not missing.exists()
            assert apply(port, None, "C001", edit(FIRST, BEFORE[FIRST], "guest"))[0] == 403
            assert apply(port, cookie, "C001", edit(FIRST, BEFORE[FIRST], "new"), edit(SECOND, "stale", "新[^A]"))[0] == 409
            assert read(first) == BEFORE
            assert not list((data / "contribution-undo").glob("*.json"))
            print("PASS journal undo across restart, absent file restore, denied guest, stale batch")

            # Apply again then undo after another restart.
            t3 = checked_apply(port, cookie, "C001", first, data, edit(FIRST, BEFORE[FIRST], "再次改稿\x7f😀"))
            t4 = checked_apply(port, cookie, "C002", missing, data, edit(EMPTY, "", "再次新增"))
        with server(data, binary) as port:
            cookie = login(port)
            assert undo(port, cookie, "C001", t3)[0] == 200
            assert undo(port, cookie, "C002", t4)[0] == 200
            assert read(first) == BEFORE and not missing.exists()
            print("PASS reverse journal undo across restart, absent file restore")

        with server(data, binary) as port:
            cookie = login(port)
            txn = checked_apply(port, cookie, "C001", first, data, edit(FIRST, BEFORE[FIRST], "合入"))
            patch_url = f"/api/book/{KEY}/chapter/C001"
            with ThreadPoolExecutor(max_workers=2) as pool:
                futures = [pool.submit(request, port, patch_url, "PATCH", edit(SECOND, BEFORE[SECOND], f"并发{i}[^A]"), cookie) for i in range(2)]
                assert sorted(f.result()[0] for f in futures) == [200, 409]
            assert undo(port, cookie, "C001", txn)[0] == 409
            assert read(first)[SECOND] in {"并发0[^A]", "并发1[^A]"}
            assert original.read_bytes() == original_bytes
            print("PASS concurrent edit, subsequent edit blocks undo, original untouched")


if __name__ == "__main__":
    main()
