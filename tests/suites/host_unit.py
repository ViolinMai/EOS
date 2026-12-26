#!/usr/bin/env python3
"""Tier 1 fast host unit & contract tests (no QEMU required)."""

import http.client
import json
import os
import socket
import subprocess
import sys
import tempfile
import time

from fixtures import crc32_hex, generate_fixtures

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
HOST_DIR = os.path.join(REPO_ROOT, "host")


def find_free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_port(host, port, timeout=5.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with socket.create_connection((host, port), timeout=0.3):
                return True
        except OSError:
            time.sleep(0.05)
    return False


def http_get(port, path, headers=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request("GET", path, headers=headers or {})
        resp = conn.getresponse()
        body = resp.read()
        return resp.status, dict(resp.getheaders()), body
    finally:
        conn.close()


def run_case(case_name, fn):
    t0 = time.monotonic()
    try:
        detail = fn()
        return {
            "suite": "host",
            "case": case_name,
            "status": "PASS",
            "duration_us": int((time.monotonic() - t0) * 1_000_000),
            "detail": detail,
            "error": "",
        }
    except Exception as exc:
        return {
            "suite": "host",
            "case": case_name,
            "status": "FAIL",
            "duration_us": int((time.monotonic() - t0) * 1_000_000),
            "detail": "",
            "error": str(exc),
        }


def run_host_suite():
    results = []
    with tempfile.TemporaryDirectory(prefix="eos_host_test_") as tmp:
        share_dir = os.path.join(tmp, "share")
        ts_dir = os.path.join(share_dir, "TEST_SUBJECT")
        manifest = {}

        def test_fixtures():
            nonlocal manifest
            manifest = generate_fixtures(ts_dir)
            for req in ("color_bars_16x16.png", "test_pangram.txt", "01_math_matrix.py", "stream_sample.bin", "expected_manifest.json"):
                p = os.path.join(ts_dir, req)
                assert os.path.isfile(p) and os.path.getsize(p) > 0, f"missing/empty {req}"
            return f"{len(manifest['files'])} fixtures generated (mp4={manifest['has_test_clip_mp4']})"

        results.append(run_case("host_fixtures_integrity", test_fixtures))

        def test_stream_server():
            port = find_free_port()
            stream_file = os.path.join(ts_dir, "stream_sample.bin")
            proc = subprocess.Popen(
                [sys.executable, os.path.join(HOST_DIR, "eos_stream_server.py"), "--headless", "--quiet", "--bind", "127.0.0.1", "--port", str(port), "--add", stream_file],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            try:
                assert wait_port("127.0.0.1", port), f"stream server failed to listen on {port}"
                st, _, body = http_get(port, "/api/info")
                assert st == 200, f"/api/info status {st}"
                info = json.loads(body.decode("utf-8"))
                assert info.get("server") == "EOS-Stream/1.0", f"bad server id: {info}"
                assert info.get("file_count") == 1, f"expected 1 file: {info}"

                st, _, body = http_get(port, "/api/catalog")
                assert st == 200 and b"stream_sample.bin" in body, f"bad catalog: {body!r}"

                st, _, full_body = http_get(port, "/stream/1")
                assert st == 200 and len(full_body) == 4096, f"full stream len={len(full_body)} st={st}"

                st, hdrs, rng_body = http_get(port, "/stream/1", headers={"Range": "bytes=64-191"})
                assert st == 206, f"expected 206, got {st}"
                assert len(rng_body) == 128, f"expected 128 bytes, got {len(rng_body)}"
                assert crc32_hex(rng_body) == manifest["stream_sample_range_64_191_crc32"], "range CRC32 mismatch"
                assert rng_body == full_body[64:192], "range slice mismatch"
                cr = hdrs.get("Content-Range") or hdrs.get("content-range")
                assert cr == "bytes 64-191/4096", f"bad Content-Range: {cr}"

                st, _, _ = http_get(port, "/stream/999")
                assert st == 404, f"expected 404 for unknown id, got {st}"
                return f"info/catalog/full/range-206/404 verified on port {port}"
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()

        results.append(run_case("host_stream_server_range206", test_stream_server))

        def test_net_share_server():
            port = find_free_port()
            proc = subprocess.Popen(
                [sys.executable, os.path.join(HOST_DIR, "net_share_server.py"), "--bind", "127.0.0.1", "--port", str(port), "--dir", share_dir],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            try:
                assert wait_port("127.0.0.1", port), f"net_share_server failed to listen on {port}"
                st, _, body = http_get(port, "/TEST_SUBJECT?eos_list=1")
                assert st == 200 and b"F|" in body and b"test_pangram.txt" in body, f"bad dir listing: {body!r}"

                st, _, body = http_get(port, "/TEST_SUBJECT/test_pangram.txt")
                assert st == 200, f"fetch status {st}"
                got_crc = crc32_hex(body)
                exp_crc = manifest["files"]["test_pangram.txt"]["crc32"]
                assert got_crc == exp_crc, f"CRC mismatch: {got_crc} != {exp_crc}"

                # Traversal protection checks
                for bad in ("/../../etc/passwd", "/%2e%2e/%2e%2e/etc/passwd"):
                    st, _, _ = http_get(port, bad)
                    assert st in (403, 404), f"traversal {bad} returned {st}"
                return f"listing/fetch-crc/traversal-guard verified on port {port}"
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()

        results.append(run_case("host_net_share_server_contract", test_net_share_server))

        def test_repo_hygiene():
            for doc in ("AGENTS.md", "MILESTONES.md"):
                assert os.path.isfile(os.path.join(REPO_ROOT, doc)), f"missing {doc}"
            bak_hits = []
            for base in ("kernel", "userspace/src", "host", "tools", "tests"):
                abs_base = os.path.join(REPO_ROOT, base)
                if not os.path.isdir(abs_base):
                    continue
                for dp, _, fns in os.walk(abs_base):
                    if "/target" in dp or "/vendor" in dp:
                        continue
                    for fn in fns:
                        if fn.endswith(".bak") or fn.endswith(".rs.bk"):
                            bak_hits.append(os.path.join(dp, fn))
            assert not bak_hits, f"leftover backup files: {bak_hits[:5]}"
            return "required docs present and zero .bak files in source trees"

        results.append(run_case("host_repo_hygiene", test_repo_hygiene))

    return results
