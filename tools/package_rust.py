"""Package a built OpenBook Rust reader from tracked public runtime assets only.

Developer/CI tooling (Python stdlib); the published reader does not require Python.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
from urllib.request import urlopen
import zipfile

ROOT = Path(__file__).resolve().parents[1]
ASSETS = (
    "LICENSE",
    "README.md",
    "启动.bat",
    "app/run.cmd",
    "app/导入书籍.bat",
    "app/设置管理员.bat",
    "app/README.md",
    "app/FORMAT.md",
    "app/CONTRIBUTIONS.md",
    "app/RELEASE.md",
    "app/demo",
    "app/web",
)
PLATFORMS = ("windows-x64", "linux-x64", "linux-arm64")


def package_assets(stage: Path) -> None:
    # Read Git's tracked snapshot, never copy user's working directory or app/data.
    archive = subprocess.check_output(
        ["git", "archive", "--format=tar", "HEAD", "--", *ASSETS],
        cwd=ROOT,
    )
    with tarfile.open(fileobj=io.BytesIO(archive)) as public_files:
        for member in public_files:
            path = PurePosixPath(member.name)
            if path.is_absolute() or ".." in path.parts:
                raise ValueError(f"Unsafe archive path: {member.name}")
            if not (member.isfile() or member.isdir()):
                raise ValueError(f"Non-regular package asset: {member.name}")
        public_files.extractall(stage, filter="data")


def assert_version(binary: Path, version: str) -> None:
    output = subprocess.check_output([str(binary), "--version"], text=True)
    if not re.search(r"(?<![\w.-])" + re.escape(version) + r"\s*$", output):
        raise RuntimeError(f"Built binary version does not match Cargo.toml: {output}")


def choose_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def smoke_package(stage: Path, binary: Path) -> None:
    # Test the actual packaged assets and binary outside the source checkout.
    # OBL_DATA is always disposable and all inherited OBL_* variables are removed.
    with tempfile.TemporaryDirectory(prefix="openbook-package-smoke-") as temp:
        data = Path(temp) / "new-data"
        data.mkdir()
        env = {name: val for name, val in os.environ.items() if not name.startswith("OBL_")}
        env["OBL_DATA"] = str(data)
        port = choose_port()
        address = f"http://127.0.0.1:{port}"
        logs = Path(temp) / "smoke.log"
        with logs.open("wb") as output:
            proc = subprocess.Popen(
                [str(binary), "serve", "--site-only", "--host", "127.0.0.1", "--port", str(port)],
                cwd=stage,
                env=env,
                stdout=output,
                stderr=subprocess.STDOUT,
            )
            try:
                deadline = time.monotonic() + 25
                last_error = None
                while time.monotonic() < deadline:
                    if proc.poll() is not None:
                        raise RuntimeError(f"Packaged server exited {proc.returncode}")
                    try:
                        with urlopen(address, timeout=1) as response:
                            if "OpenBook Project" not in response.read().decode("utf-8"):
                                raise RuntimeError("Wrong server/index returned")
                        with urlopen(address + "/api/books", timeout=3) as response:
                            books = json.load(response)
                        if books.get("admin") is not False:
                            raise RuntimeError("Fresh package should open as visitor")
                        if not any(book.get("id") == "sample" or book.get("key") == "sample" for book in books["books"]):
                            raise RuntimeError("Bundled sample missing")
                        with urlopen(address + "/api/book/sample/chapter/C001", timeout=3) as response:
                            chapter = json.load(response)
                            if not isinstance(chapter, list) or not chapter:
                                raise RuntimeError("Sample chapter is empty")
                            if not response.headers.get("x-chapter-revision"):
                                raise RuntimeError("Chapter revision missing")
                        with urlopen(address + "/offline-worker.js", timeout=3) as response:
                            if not response.read():
                                raise RuntimeError("Offline worker is empty")
                        return
                    except (OSError, ValueError, RuntimeError, KeyError) as exc:
                        last_error = exc
                        time.sleep(0.25)
                raise RuntimeError(f"Packaged HTTP smoke test failed: {last_error}")
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
                output.flush()
                print(logs.read_text(encoding="utf-8", errors="replace"))


def package(stage: Path, output: Path, platform: str) -> None:
    if platform == "windows-x64":
        with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED) as archive:
            for path in sorted(stage.rglob("*")):
                if path.is_file():
                    archive.write(path, path.relative_to(stage).as_posix())
    else:
        # A tarball retains executable bits; Actions' plain ZIP artifacts do not.
        with tarfile.open(output, "w:gz") as archive:
            for path in sorted(stage.iterdir()):
                archive.add(path, arcname=path.name)


def main() -> None:
    # The service emits Chinese UTF-8 logs; Windows CI stdout may otherwise be cp1252.
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    if hasattr(sys.stderr, "reconfigure"):
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--platform", choices=PLATFORMS, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    version = tomllib.loads((ROOT / "app/Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    assert_version(binary, version)
    # Release workflow accepts only an explicitly pushed matching version tag.
    ref = os.environ.get("GITHUB_REF", "")
    if ref.startswith("refs/tags/") and ref != f"refs/tags/v{version}":
        raise RuntimeError(f"Version tag {ref} does not match Cargo.toml v{version}")

    args.output_dir.mkdir(parents=True, exist_ok=True)
    suffix = ".zip" if args.platform == "windows-x64" else ".tar.gz"
    output = args.output_dir.resolve() / f"openbook-{version}-{args.platform}{suffix}"
    with tempfile.TemporaryDirectory(prefix="openbook-package-") as temp:
        stage = Path(temp)
        package_assets(stage)
        exe_name = "openbook-server.exe" if args.platform == "windows-x64" else "openbook-server"
        staged_binary = stage / "app" / exe_name
        shutil.copy2(binary, staged_binary)
        if os.name != "nt":
            staged_binary.chmod(0o755)
        smoke_package(stage, staged_binary)
        package(stage, output, args.platform)
    with output.open("rb") as packed:
        digest = hashlib.file_digest(packed, "sha256").hexdigest()
    output.with_name(output.name + ".sha256").write_text(f"{digest}  {output.name}\n", encoding="utf-8")
    print(f"Package: {output.name}; SHA-256: {digest}", flush=True)


if __name__ == "__main__":
    main()
