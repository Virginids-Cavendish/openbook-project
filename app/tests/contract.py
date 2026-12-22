"""Independent Rust HTTP contract tests using synthetic data only.

Run from the project root:
    python app/tests/contract.py --rust-bin app/target/debug/openbook-server
    python app/tests/contract.py --rust-bin ... --direct
"""
import argparse
import base64
from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[2]
PNG = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aB9kAAAAASUVORK5CYII=")
IMAGE = hashlib.sha256(PNG).hexdigest()[:32] + ".png"
SECRET = "synthetic-private-value"
PASSWORD = "synthetic-admin-pass-1"


def write_json(path, obj):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, ensure_ascii=False), encoding="utf-8")


def site_fixture(root):
    data = root / "site"
    books = data / "books"
    for key, public in (("public-book", True), ("private-book", False)):
        book = books / key
        metadata = {
            "id": key, "title": "中文書📚 / Écriture", "author": "仮名", "edition": "V2",
            "public": public, "start": "C001", "color": 2, "count": 2,
            "toc": [{"id": "C001", "title": "序章", "order": 1},
                    {"id": "第二章", "title": "第二章", "order": 2}],
            "public_tags": [" 哲学 ", "AI", "ai", "  中文  研究 ", False],
            "public_source": " 公共 來源 ", "private_tags": [SECRET], "import_digest": SECRET,
        }
        if not public:
            metadata["title"] = SECRET
        write_json(book / "book.json", metadata)
        write_json(book / "数据/原文/C001.json", [
            {"id": "a", "kind": "heading", "text": "I — début", "level": 1},
            {"id": "b", "kind": "paragraph", "text": "汉字 & emoji 😺 / café [^1]"},
            {"id": "c", "kind": "figure", "text": "", "image": IMAGE},
            {"id": "d", "kind": "gap"},
        ])
        write_json(book / "数据/V2/C001.json", {"a": "第一章", "b": "譯文🐲 [^1]"})
        write_json(book / "数据/原文/第二章.json",
                   [{"id": "e", "kind": "paragraph", "text": "No translation."}])
        resources = book / "数据/资源"
        resources.mkdir(parents=True)
        (resources / "封面.png").write_bytes(PNG)
        (resources / IMAGE).write_bytes(PNG)
    write_json(books / ".hidden/book.json", {"id": ".hidden", "title": SECRET})
    return data


def account_fixture(data):
    salt = bytes(range(16))
    digest = hashlib.scrypt(PASSWORD.encode(), salt=salt, n=2**15, r=8, p=3,
                            maxmem=80*1024*1024).hex()
    write_json(data / "account.json", {"salt": salt.hex(), "hash": digest})


def direct_fixture(root):
    books = root / "direct"
    book = books / "中文書 café"
    base = book / "数据"
    key = "b123456789abc"
    write_json(base / "项目.json", {
        "reader_id": key, "title": "双语书", "author": "作者", "edition": "V2",
        "public_tags": [" 哲学 ", "AI", "ai"], "public_source": " 公共 来源 ",
        "private_tags": [SECRET],
    })
    rows = {"order": 2, "blocks": [
        {"id": "a", "kind": "heading", "text": "I", "level": 1},
        {"id": "b", "kind": "heading", "text": "Part One", "level": 2},
        {"id": "c", "kind": "heading", "text": "1 Chapter", "level": 1},
        {"id": "d", "kind": "paragraph", "text": "original D"},
        {"id": "picture", "kind": "figure", "asset": "数据/资源/direct.png"},
    ]}
    write_json(base / "原文/C002.json", rows)
    write_json(base / "V1/C002.json", {"a": "一", "c": "旧章名", "d": "旧译🌿"})
    write_json(base / "V2/C002.json", {"c": "新章名", "d": ""})
    write_json(base / "原文/C001.json", {"order": 1, "blocks": [
        {"id": "intro", "kind": "paragraph", "text": "Preface"}]})
    write_json(base / "V1/C001.json", {"intro": "前言"})
    write_json(base / "V2/C001.json", {})
    resources = base / "资源"
    resources.mkdir(parents=True)
    (resources / "封面.png").write_bytes(PNG)
    picture = resources / "direct.png"
    picture.write_bytes(PNG)
    image_name = hashlib.sha256(str(picture.resolve()).encode()).hexdigest()[:32] + ".png"
    return books, key, image_name


@dataclass(frozen=True)
class Case:
    name: str
    path: str
    status: int
    mime: str = ""
    check: object = None


def expect_secret_free(value):
    assert SECRET not in repr(value), "private data leaked"


def site_shelf(value):
    expect_secret_free(value)
    assert value["admin"] is False
    assert len(value["books"]) == 1
    book = value["books"][0]
    assert book["id"] == "public-book"
    assert book["public_tags"] == ["哲学", "AI", "中文 研究"]
    assert book["public_source"] == "公共 來源"


def site_detail(value):
    expect_secret_free(value)
    assert value["title"] == "中文書📚 / Écriture"
    assert value["toc"][1]["id"] == "第二章"
    assert value["public_tags"] == ["哲学", "AI", "中文 研究"]


def site_chapter(value):
    assert value[1]["text"] == "汉字 & emoji 😺 / café [^1]"
    assert value[1]["translated"] == "譯文🐲 [^1]"
    assert value[2]["image"] == IMAGE
    assert value[3]["translated"] == ""


def direct_shelf(value):
    expect_secret_free(value)
    assert value["admin"] is False
    assert len(value["books"]) == 1
    book = value["books"][0]
    assert book["edition"] == "V2"
    assert book["editions"] == ["V2", "V1"]
    assert book["public_tags"] == ["哲学", "AI"]


def direct_detail(value):
    expect_secret_free(value)
    assert [x["id"] for x in value["toc"]] == ["C001", "C002"]
    assert value["toc"][1]["title"] == "新章名"


def static_cases():
    return [
        Case("home", "/", 200, "text/html"),
        Case("offline worker", "/offline-worker.js", 200, "text/javascript"),
        Case("app JS", "/web/app.js", 200, "text/javascript"),
        Case("reader JS", "/web/reader.js", 200, "text/javascript"),
        Case("CSS", "/web/style.css", 200, "text/css"),
        Case("icon", "/web/icon.svg", 200, "image/svg+xml"),
        Case("missing static", "/web/missing-resource.js", 404),
        Case("static traversal", "/web/%2e%2e/Cargo.toml", 404),
        Case("encoded static traversal", "/web/%2E%2E%2FCargo.toml", 404),
    ]


def site_cases():
    prefix = "/api/book/public-book"
    private = "/api/book/private-book"
    return static_cases() + [
        Case("shelf", "/api/books", 200, "application/json", site_shelf),
        Case("book", prefix, 200, "application/json", site_detail),
        Case("chapter", prefix + "/chapter/C001", 200, "application/json", site_chapter),
        Case("unicode chapter / missing translation", prefix + "/chapter/" + quote("第二章"),
             200, "application/json", lambda value: value[0]["translated"] == ""),
        Case("cover", prefix + "/cover", 200, "image/png"),
        Case("figure", prefix + "/image/" + IMAGE, 200, "image/png"),
        Case("missing book", "/api/book/missing", 404),
        Case("missing chapter", prefix + "/chapter/missing", 404),
        Case("missing image", prefix + "/image/" + "f"*32 + ".png", 404),
        Case("private book", private, 404),
        Case("private chapter", private + "/chapter/C001", 404),
        Case("private cover", private + "/cover", 404),
        Case("private image", private + "/image/" + IMAGE, 404),
        Case("encoded book traversal", "/api/book/%2E%2E%2Fprivate-book", 404),
        Case("encoded chapter traversal", prefix + "/chapter/%2e%2e%2fbook.json", 404),
        Case("encoded image traversal", prefix + "/image/%2e%2e%2fbook.json", 404),
    ]


def direct_cases(key, image_name):
    prefix = "/api/book/" + key
    return [
        Case("direct shelf", "/api/books", 200, "application/json", direct_shelf),
        Case("direct book", prefix, 200, "application/json", direct_detail),
        Case("direct edition switch", prefix + "?edition=V1", 200, "application/json",
             lambda value: value["edition"] == "V1" and value["toc"][1]["title"] == "旧章名"),
        Case("direct invalid edition", prefix + "?edition=missing", 400),
        Case("direct chapter", prefix + "/chapter/C002", 200, "application/json",
             lambda value: value[2]["translated"] == "新章名" and value[3]["translated"] == "" and value[4]["image"] == image_name),
        Case("direct cover", prefix + "/cover", 200, "image/png"),
        Case("direct figure", prefix + "/image/" + image_name, 200, "image/png"),
        Case("direct missing book", "/api/book/nonexistent", 404),
        Case("direct missing chapter", prefix + "/chapter/missing", 404),
    ]


def request(port, path, method="GET", body=None, headers=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request(method, path, body=body, headers=headers or {})
        response = conn.getresponse()
        return response.status, dict((k.lower(), v) for k,v in response.getheaders()), response.read()
    finally:
        conn.close()


def unused_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextmanager
def server(root, data, binary, direct=None, site_only_flag=True):
    port = unused_port()
    env = {k: v for k,v in os.environ.items() if not k.startswith("OBL_")}
    env["OBL_DATA"] = str(data)
    env["OBL_WEB_DIR"] = str(ROOT / "app/web")
    if direct:
        env["OBL_BOOKS_DIR"] = str(direct)
    command = [str(binary), "serve", "--host", "127.0.0.1", "--port", str(port)]
    if not direct and site_only_flag:
        command += ["--site-only"]
    name = "rust" + ("-direct" if direct else "-site") + ".log"
    with (root / name).open("w+") as log:
        proc = subprocess.Popen(command, cwd=ROOT / "app", env=env,
                                stdout=log, stderr=subprocess.STDOUT)
        try:
            for _ in range(100):
                if proc.poll() is not None:
                    log.seek(0)
                    raise RuntimeError(log.read())
                try:
                    if request(port, "/")[0] == 200:
                        break
                except OSError:
                    pass
                time.sleep(.05)
            else:
                log.seek(0)
                raise RuntimeError("server did not start: " + log.read())
            yield port
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def decode(mime, body):
    return json.loads(body) if mime == "application/json" else body


def mime_type(headers):
    mime = headers.get("content-type", "").split(";")[0].lower()
    return "text/javascript" if mime == "application/javascript" else mime


def execute(port, cases):
    for case in cases:
        status, headers, body = request(port, case.path)
        assert status == case.status, f"{case.name}: expected {case.status}, got {status} {body[:300]}"
        if case.path == "/offline-worker.js":
            assert headers.get("content-type", "").split(";")[0] == "text/javascript", "service worker must preserve exact media type"
        if case.mime:
            assert mime_type(headers) == case.mime, f"{case.name}: bad Content-Type {headers}"
        expect_secret_free(body)
        if status == 200:
            assert headers.get("cache-control") == "no-store", f"{case.name}: cache policy"
            assert headers.get("x-content-type-options") == "nosniff", f"{case.name}: nosniff"
            assert headers.get("referrer-policy") == "no-referrer", f"{case.name}: referrer policy"
            assert headers.get("content-security-policy"), f"{case.name}: missing CSP"
        if status == 200:
            if case.path == "/":
                assert body == (ROOT / "app/web/index.html").read_bytes()
            elif case.path == "/offline-worker.js":
                assert body == (ROOT / "app/web/offline-worker.js").read_bytes()
            elif case.path.startswith("/web/"):
                assert body == (ROOT / "app" / case.path.lstrip("/")).read_bytes()
            elif case.mime == "image/png":
                assert body == PNG
        value = decode(case.mime, body)
        if case.check:
            assert case.check(value) is not False, f"{case.name}: explicit check failed"
        print("  PASS", case.name)


def snapshot(path):
    """Compare all disposable fixture files, including link targets and new files."""
    return {
        obj.relative_to(path).as_posix():
            ("link", os.readlink(obj)) if obj.is_symlink() else
            ("file", hashlib.sha256(obj.read_bytes()).hexdigest()) if obj.is_file() else
            ("dir", "")
        for obj in path.rglob("*")
        if obj.relative_to(path).as_posix() != ".openbook-server.lock"
    }


def rust_security(port, data, direct, read_only):
    """Security invariants for the reader service."""
    root = direct or data
    if not direct:
        outside = data.parent / "outside"
        outside.mkdir(exist_ok=True)
        (outside / "secret.png").write_bytes(SECRET.encode())
        write_json(outside / "book.json", {"id": "linked-book", "title": SECRET, "public": True})
        (data / "books/linked-book").symlink_to(outside, target_is_directory=True)
        resources = data / "books/public-book/数据/资源"
        malicious_image = "f" * 32 + ".png"
        (resources / malicious_image).symlink_to(outside / "secret.png")
        paths = [
            "/api/book/linked-book",
            "/api/book/public-book/image/" + malicious_image,
            "/api/book/public-book/chapter/%00",
            "/api/book/public-book/chapter/%252e%252e%252fbook.json",
            "/web/%252e%252e%252fCargo.toml",
            "/api/offline/book/private-book",
        ]
        for path in paths:
            status, _, body = request(port, path)
            assert status in (400, 403, 404, 405, 501), (path, status)
            expect_secret_free(body)
            print("  PASS Rust-only denial", path)
        _, _, body = request(port, "/api/books")
        assert b"linked-book" not in body
        expect_secret_free(body)
        print("  PASS Rust-only symlink excluded from shelf")
    prefix = "/api/book/" + ("b123456789abc" if direct else "public-book")
    requests = [
        ("POST", "/api/login", {"password": "not-a-real-password"}),
        ("POST", "/api/logout", {}),
        ("PUT", prefix, {"public": False}),
        ("PATCH", prefix + "/chapter/" + ("C002" if direct else "C001"),
         {"id": "a", "previous": "", "text": "UNSUPPORTED-WRITE"}),
        ("PATCH", prefix + "/chapter/C001/contributions",
         {"edition": "V2", "selected": [{"id": "a", "previous": "", "text": "UNSUPPORTED-WRITE"}]}),
        ("PATCH", prefix + "/chapter/C001/contributions/undo",
         {"edition": "V2", "transaction": "1" * 32}),
        ("DELETE", prefix, {}),
    ]
    before = snapshot(data)
    direct_before = snapshot(root) if direct else None
    for method, path, payload in requests:
        status, _, _ = request(port, path, method, json.dumps(payload),
                               {"Content-Type": "application/json", "X-OBL": "1"})
        if path == "/api/logout" and not read_only:
            # Logout is safe and idempotent for an unauthenticated caller.
            allowed = (200, 400, 401, 403, 404, 405, 501)
        else:
            allowed = (400, 401, 403, 404, 405, 501)
        assert status in allowed, (method, path, status)
        print("  PASS Rust-only guest write/no-op", method, path)
    assert snapshot(data) == before, "unsupported write mutated site data"
    if direct:
        assert snapshot(root) == direct_before, "unsupported write mutated direct data"
    print("  PASS Rust-only write immutability")


def check_auth_offline(port):
    """Verify admin authentication and offline manifest contracts."""
    # Old account.json must work; credentials are synthetic and never printed.
    h = {"Content-Type": "application/json", "X-OBL": "1"}
    login = "/api/login"
    body = json.dumps({"password": PASSWORD})
    status, headers, _ = request(port, login, "POST", body, h)
    assert status == 200, "existing account hash must authenticate"
    cookie = headers["set-cookie"]
    assert "httponly" in cookie.lower() and "samesite=strict" in cookie.lower()
    auth = {"Cookie": cookie.split(";", 1)[0]}
    status, _, body = request(port, "/api/books", headers=auth)
    value = json.loads(body)
    assert status == 200 and value["admin"] is True
    assert {x["id"] for x in value["books"]} == {"public-book", "private-book"}
    status, _, _ = request(port, "/api/book/private-book", headers=auth)
    assert status == 200
    # Even administrators cannot turn a private book into a downloadable cache.
    status, _, _ = request(port, "/api/offline/book/private-book", headers=auth)
    assert status == 404
    status, _, _ = request(port, "/api/logout", "POST", "{}", h | auth)
    assert status == 200
    status, _, _ = request(port, "/api/book/private-book", headers=auth)
    assert status == 404, "logout must revoke session"
    status, _, _ = request(port, login, "POST", json.dumps({"password": "wrong"}), h)
    assert status == 401
    status, _, _ = request(port, login, "POST", json.dumps({"password": PASSWORD}), {})
    assert status == 403, "missing X-OBL guard"
    print("  PASS auth compatibility and guest visibility")
    # Independent wire/hash validation: the JS service worker uses raw bytes.
    status, _, body = request(port, "/api/offline/book/public-book")
    assert status == 200
    manifest = json.loads(body)
    assert manifest["book"]["id"] == "public-book" and manifest["book"]["public"] is True
    assert len(manifest["revision"]) == 64
    expect_secret_free(manifest)
    expected_paths = {"/api/book/public-book", "/api/book/public-book/chapter/C001",
                      "/api/book/public-book/chapter/" + quote("第二章"),
                      "/api/book/public-book/cover", "/api/book/public-book/image/" + IMAGE}
    assert set(manifest["files"]) == expected_paths
    for path, info in manifest["files"].items():
        status, _, payload = request(port, path)
        assert status == 200
        assert info["bytes"] == len(payload), f"offline length mismatch: {path}"
        assert info["sha256"] == hashlib.sha256(payload).hexdigest(), f"offline hash mismatch: {path}"
    print("  PASS offline manifest matches response bytes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rust-bin", type=Path, required=True)
    parser.add_argument("--direct", action="store_true")
    parser.add_argument("--without-site-only-flag", action="store_true",
                        help="for servers that infer site mode from OBL_DATA")
    parser.add_argument("--read-only", action="store_true",
                        help="all mutating routes must be unsupported")
    parser.add_argument("--auth-offline", action="store_true",
                        help="opt in to full authentication and public offline manifest tests")
    args = parser.parse_args()
    binary = args.rust_bin.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="openbook-contract-") as tmp:
        root = Path(tmp)
        dataset = site_fixture(root)
        if args.auth_offline:
            account_fixture(dataset)
        configurations = [(dataset, None, site_cases())]
        if args.direct:
            book_root, key, image_name = direct_fixture(root)
            configurations.append((dataset, book_root, direct_cases(key, image_name)))
        for data, direct, cases in configurations:
            print("Rust:", "direct" if direct else "site")
            before = snapshot(data)
            direct_before = snapshot(direct) if direct else None
            with server(root, data, binary, direct, not args.without_site_only_flag) as port:
                execute(port, cases)
                assert snapshot(data) == before, "ordinary read/startup unexpectedly mutated fixture data"
                if direct:
                    assert snapshot(direct) == direct_before, "ordinary read/startup unexpectedly mutated direct data"
                print("  PASS Rust startup/read immutability")
                if args.auth_offline and not direct:
                    check_auth_offline(port)
                rust_security(port, data, direct, args.read_only)
    print("Contract checks completed.")


if __name__ == "__main__":
    main()
