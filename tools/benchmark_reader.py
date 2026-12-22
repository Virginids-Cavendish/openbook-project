#!/usr/bin/env python3
"""OpenBook Rust reader benchmark on Linux; synthetic data and loopback only.

Example:
  cargo build --manifest-path app/Cargo.toml --locked --release --no-default-features
  python3 tools/benchmark_reader.py
Use a release Rust binary. Python 3 is only the benchmark runner, not a server.
The host's filesystem page cache is NOT dropped; startup measures a fresh process,
not a guaranteed cold disk. Requests use loopback persistent HTTP/1.1 connections.
"""
import argparse
import concurrent.futures
import http.client
import json
import os
import platform
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False), encoding="utf-8")


def fixture(root, books, chapters, paragraphs):
    """Deterministic site data; all content generated here."""
    for book_no in range(books):
        key = f"synthetic-{book_no:03}"
        book = root / "books" / key
        toc = []
        for ch in range(chapters):
            cid = f"C{ch + 1:03}"
            title = f"示例章节 {ch + 1}"
            toc.append({"id": cid, "title": title, "order": ch + 1})
            rows = [{"id": f"{cid}-h", "kind": "heading", "level": 1, "text": title}]
            translated = {rows[0]["id"]: title}
            for n in range(paragraphs):
                pid = f"{cid}-p{n + 1:03}"
                rows.append({"id": pid, "kind": "paragraph",
                             "text": f"Example {book_no}/{ch}/{n}. " + "A synthetic sentence for reading performance. " * 3})
                translated[pid] = f"示例段落 {book_no}/{ch}/{n}。" + "这是一段用于阅读性能测试的合成文字。" * 4
            write_json(book / "数据" / "原文" / f"{cid}.json", rows)
            write_json(book / "数据" / "V1" / f"{cid}.json", translated)
        write_json(book / "book.json", {
            "id": key, "title": f"示例书 {book_no + 1}", "author": "Synthetic",
            "edition": "V1", "public": True, "start": "C001", "color": book_no % 4,
            "count": chapters, "toc": toc, "public_tags": ["示例", "性能"],
            "public_source": "Synthetic corpus",
        })


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def read_metrics(pid):
    """Linux /proc data for the actual service PID (no spawned worker processes)."""
    fields = {}
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith(("VmRSS:", "VmHWM:", "Threads:")):
            key, raw = line.split(":", 1)
            fields[key] = int(raw.split()[0])
    # /proc/stat command name can contain spaces; split only after closing paren.
    stat = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    hz = os.sysconf("SC_CLK_TCK")
    return {
        "cpu_s": (int(stat[11]) + int(stat[12])) / hz,
        "rss_kib": fields.get("VmRSS", 0), "peak_rss_kib": fields.get("VmHWM", 0),
        "threads": fields.get("Threads", 0),
    }


def get(conn, path):
    t0 = time.perf_counter()
    try:
        conn.request("GET", path, headers={"Accept": "application/json"})
        res = conn.getresponse()
        raw = res.read()
        if res.status != 200:
            raise RuntimeError(f"{path}: HTTP {res.status}: {raw[:120]!r}")
        return (time.perf_counter() - t0) * 1000, raw
    except (OSError, http.client.HTTPException):
        conn.close()
        raise


def workload(port, books, chapters, concurrency, samples):
    """Every fourth request reads the shelf; others load a deterministic chapter."""
    def run(worker):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
        durations, body_count = [], 0
        try:
            for idx in range(worker, samples, concurrency):
                if idx % 4 == 0:
                    path = "/api/books"
                else:
                    book = (idx * 17 + idx // 3) % books
                    chapter = (idx * 7 + idx // 5) % chapters + 1
                    path = f"/api/book/synthetic-{book:03}/chapter/C{chapter:03}"
                elapsed, raw = get(conn, path)
                # Count bytes without putting per-request JSON parsing on the timing path.
                durations.append(elapsed)
                body_count += len(raw)
        finally:
            conn.close()
        return durations, body_count

    start = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
        chunks = list(pool.map(run, range(concurrency)))
    wall = time.perf_counter() - start
    times = sorted(x for durations, _ in chunks for x in durations)
    p95 = times[max(0, (95 * len(times) + 99) // 100 - 1)]
    return {
        "p50_ms": statistics.median(times), "p95_ms": p95,
        "requests_per_s": len(times) / wall, "wall_s": wall,
        "requests": len(times), "response_bytes": sum(b for _, b in chunks),
    }


def trial(args, src, books, concurrency):
    with tempfile.TemporaryDirectory(prefix="openbook-bench-") as scratch:
        scratch = Path(scratch)
        data = scratch / "site"
        shutil.copytree(src, data)
        port = free_port()
        env = os.environ.copy()
        # Eliminate externally configured books and deployment behavior.
        for key in list(env):
            if key.startswith("OBL_"):
                env.pop(key)
        env["OBL_DATA"] = str(data)
        command = [str(args.rust_bin), "--web-dir", str(args.web_dir), "serve",
                   "--host", "127.0.0.1", "--port", str(port), "--site-only"]
        cwd = args.web_dir.parent
        log_path = scratch / "server.log"
        with log_path.open("wb") as log:
            start = time.perf_counter()
            proc = subprocess.Popen(command, cwd=cwd, env=env, stdout=log, stderr=log)
            try:
                deadline = start + 30
                shelf_ms = None
                while time.perf_counter() < deadline:
                    if proc.poll() is not None:
                        raise RuntimeError(f"Rust exited: {log_path.read_text(errors='replace')[-2000:]}")
                    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=0.5)
                    try:
                        _, raw = get(conn, "/api/books")
                        if len(json.loads(raw)["books"]) != books:
                            raise RuntimeError(f"Rust: expected {books} synthetic books")
                        shelf_ms = (time.perf_counter() - start) * 1000
                        break
                    except (OSError, http.client.HTTPException):
                        time.sleep(0.02)
                    finally:
                        conn.close()
                if shelf_ms is None:
                    raise RuntimeError(f"Rust startup timeout: {log_path.read_text(errors='replace')[-2000:]}")
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                try:
                    _, raw = get(conn, "/api/book/synthetic-000/chapter/C001")
                    first_chapter_ms = (time.perf_counter() - start) * 1000
                    rows = json.loads(raw)
                    assert len(rows) == args.paragraphs + 1 and rows[1]["translated"].startswith("示例段落")
                finally:
                    conn.close()
                # Warm-up is excluded from measured requests.
                workload(port, books, args.chapters, concurrency, max(8, concurrency * 2))
                before = read_metrics(proc.pid)
                result = workload(port, books, args.chapters, concurrency, args.samples)
                after = read_metrics(proc.pid)
                result.update({
                    "books": books, "concurrency": concurrency,
                    "startup_shelf_ms": shelf_ms, "startup_chapter_ms": first_chapter_ms,
                    "cpu_s": max(0, after["cpu_s"] - before["cpu_s"]),
                    "warm_rss_kib": before["rss_kib"], "post_rss_kib": after["rss_kib"],
                    "peak_rss_kib": after["peak_rss_kib"], "threads": after["threads"],
                })
                return result
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()


def grouped_summary(rows):
    results = []
    keys = ["startup_shelf_ms", "startup_chapter_ms", "p50_ms", "p95_ms",
            "requests_per_s", "cpu_s", "warm_rss_kib", "post_rss_kib", "peak_rss_kib", "threads"]
    for books in sorted({r["books"] for r in rows}):
        for concurrency in sorted({r["concurrency"] for r in rows}):
            subset = [r for r in rows if (r["books"], r["concurrency"]) == (books, concurrency)]
            if subset:
                results.append({"books": books, "concurrency": concurrency,
                                "repeat_count": len(subset),
                                **{key: round(statistics.median(r[key] for r in subset), 3) for key in keys}})
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    app_dir = Path(__file__).resolve().parents[1] / "app"
    parser.add_argument("--rust-bin", type=Path, default=app_dir / "target/release/openbook-server",
                        help="compiled release CLI binary")
    parser.add_argument("--web-dir", type=Path, default=app_dir / "web", help="reader asset directory")
    parser.add_argument("--books", nargs="+", type=int, default=[3, 30])
    parser.add_argument("--concurrency", nargs="+", type=int, default=[1, 5])
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--samples", type=int, default=80, help="total measured requests per trial")
    parser.add_argument("--chapters", type=int, default=15)
    parser.add_argument("--paragraphs", type=int, default=30)
    parser.add_argument("--output", type=Path, help="write JSON report; stderr progress and stdout summary")
    args = parser.parse_args()
    args.rust_bin = args.rust_bin.resolve()
    args.web_dir = args.web_dir.resolve()
    if not Path("/proc/self/stat").is_file():
        parser.error("this benchmark requires Linux /proc")
    if not args.rust_bin.is_file() or not os.access(args.rust_bin, os.X_OK) or not args.web_dir.joinpath("index.html").is_file():
        parser.error("build Rust Release first or pass --rust-bin, and supply valid --web-dir")
    if min(args.books + args.concurrency + [args.repeats, args.samples, args.chapters, args.paragraphs]) < 1:
        parser.error("counts must be positive")
    if args.samples < max(args.concurrency):
        parser.error("samples must be >= largest concurrency")
    rows = []
    with tempfile.TemporaryDirectory(prefix="openbook-bench-corpus-") as tmp:
        for books in args.books:
            src = Path(tmp) / str(books)
            fixture(src, books, args.chapters, args.paragraphs)
            for concurrency in args.concurrency:
                for repeat in range(args.repeats):
                    result = trial(args, src, books, concurrency)
                    result["repeat"] = repeat + 1
                    rows.append(result)
                    print(f"{books} books, {concurrency} clients, repeat {repeat + 1}, "
                          f"p95 {result['p95_ms']:.2f} ms, RSS peak {result['peak_rss_kib']/1024:.1f} MiB",
                          file=sys.stderr, flush=True)
    report = {
        "system": {"platform": platform.platform(), "machine": platform.machine(),
                   "cpu_count": os.cpu_count()},
        "fixture": {"books": args.books, "chapters_per_book": args.chapters,
                    "paragraphs_per_chapter": args.paragraphs, "concurrency": args.concurrency,
                    "repeats": args.repeats, "samples": args.samples,
                    "request_mix": "25% shelf, 75% chapter; GET only; site-only"},
        "limitations": ["loopback HTTP, synthetic corpus, Linux /proc only",
                        "fresh process startup; no guaranteed cold filesystem cache",
                        "p50/p95 aggregate mixed requests; CPU/RSS only for service process",
                        "does not establish ARM or real browser/remote-network performance"],
        "summary": grouped_summary(rows), "trials": rows,
    }
    output = json.dumps(report, indent=2, ensure_ascii=False)
    if args.output:
        args.output.write_text(output + "\n", encoding="utf-8")
        print(json.dumps(report["summary"], indent=2, ensure_ascii=False))
    else:
        print(output)


if __name__ == "__main__":
    main()
