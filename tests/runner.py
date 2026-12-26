#!/usr/bin/env python3
"""Master CLI entrypoint for the EOS Automated Headless Test System."""

import argparse
import json
import os
import subprocess
import sys
import time

TESTS_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(TESTS_DIR)
SUITES_DIR = os.path.join(TESTS_DIR, "suites")
ARTIFACTS_DIR = os.path.join(TESTS_DIR, "artifacts")

if TESTS_DIR not in sys.path:
    sys.path.insert(0, TESTS_DIR)
if SUITES_DIR not in sys.path:
    sys.path.insert(0, SUITES_DIR)

from host_unit import run_host_suite
from qemu_runner import run_qemu_suites

ALL_SUITES = ["host", "core", "media", "python", "gui"]
SUITE_CATALOG = {
    "host": [
        "host_fixtures_integrity",
        "host_stream_server_range206",
        "host_net_share_server_contract",
        "host_repo_hygiene",
    ],
    "core": [
        "vfs_test_subject_scan",
        "vfs_fat32_crud_roundtrip",
        "vfs_tmp_ramfs_roundtrip",
        "ipc_clipboard_utf8_arabic",
        "ipc_spawn_argv_stdout",
        "proc_telemetry_list",
    ],
    "media": [
        "png_golden_matrix",
        "font_metrics_and_arabic_rtl",
        "audio_device_pcm_write",
        "ffmpeg_decode_media",
        "net_share_live_fetch",
        "net_stream_range_206",
    ],
    "python": [
        "cpython_runtime_init",
        "cpython_stdlib_exec",
        "cpython_eos_module_ipc",
        "cpython_golden_script",
        "cpython_error_isolation",
    ],
    "gui": [
        "gui_first_frame_valid",
        "gui_input_visual_response",
    ],
}


def run_cargo_check():
    """Fast compile verification for both kernel and userspace crates."""
    t0 = time.monotonic()
    for name, cwd, cmd in [
        ("userspace", os.path.join(REPO_ROOT, "userspace"), ["cargo", "check", "--release", "--target", "x86_64-unknown-linux-musl"]),
        ("kernel", os.path.join(REPO_ROOT, "kernel"), ["cargo", "check", "--release", "-Z", "build-std=core,alloc"]),
    ]:
        res = subprocess.run(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if res.returncode != 0:
            tail = "\n".join((res.stderr or res.stdout).splitlines()[-20:])
            return {
                "suite": "build",
                "case": f"cargo_check_{name}",
                "status": "FAIL",
                "duration_us": int((time.monotonic() - t0) * 1_000_000),
                "detail": "",
                "error": tail,
            }
    return {
        "suite": "build",
        "case": "cargo_check_all",
        "status": "PASS",
        "duration_us": int((time.monotonic() - t0) * 1_000_000),
        "detail": "kernel + userspace type-check OK",
        "error": "",
    }


def print_table(results):
    print("\n" + "=" * 86)
    print(f"{'STATUS':<8} {'SUITE':<10} {'CASE':<34} {'TIME':>9}  DETAIL / ERROR")
    print("-" * 86)
    for r in results:
        st = r.get("status", "FAIL")
        ms = r.get("duration_us", 0) / 1000.0
        msg = r.get("detail") if st == "PASS" else r.get("error")
        msg_short = str(msg or "").replace("\n", " ")
        if len(msg_short) > 60:
            msg_short = msg_short[:57] + "..."
        print(f"[{st:<4}]   {r.get('suite','?'):<10} {r.get('case','?'):<34} {ms:>7.1f}ms  {msg_short}")
    print("=" * 86)


def main(argv=None):
    parser = argparse.ArgumentParser(description="EOS Automated Headless Test Runner")
    parser.add_argument("--fast", action="store_true", help="Run fast build-check + host unit tests only (no QEMU)")
    parser.add_argument("--suite", default="all", help="Comma-separated suites: all,host,core,media,python,gui")
    parser.add_argument("--case", default=None, help="Filter reported/required test cases by substring")
    parser.add_argument("--skip-build", action="store_true", help="Skip rebuilding kernel/userspace before QEMU suites")
    parser.add_argument("--timeout", type=int, default=45, help="Per-QEMU-run timeout in seconds (default: 45)")
    parser.add_argument("--json", action="store_true", help="Emit JSON summary to stdout")
    parser.add_argument("--verbose", action="store_true", help="Stream live [EOS_AUDIT]/[EOS_TEST] lines")
    parser.add_argument("--list", action="store_true", help="List all suites and test cases")
    args = parser.parse_args(argv)

    if args.list:
        for suite, cases in SUITE_CATALOG.items():
            print(f"{suite}:")
            for c in cases:
                print(f"  - {c}")
        return 0

    if args.fast:
        selected = ["host"]
    elif args.suite.strip().lower() == "all":
        selected = list(ALL_SUITES)
    else:
        selected = [s.strip().lower() for s in args.suite.split(",") if s.strip()]
        invalid = [s for s in selected if s not in ALL_SUITES]
        if invalid:
            print(f"[!] Unknown suite(s): {invalid}. Valid: {ALL_SUITES}", file=sys.stderr)
            return 2

    os.makedirs(ARTIFACTS_DIR, exist_ok=True)
    all_results = []
    meta = {"audit_events": [], "stress": None, "panicked": False}

    if args.fast:
        all_results.append(run_cargo_check())

    if "host" in selected:
        all_results.extend(run_host_suite())

    qemu_suites = [s for s in selected if s in ("core", "media", "python", "gui")]
    if qemu_suites:
        if not args.skip_build:
            res = subprocess.run([sys.executable, os.path.join(REPO_ROOT, "tools", "run_qemu.py"), "--build-only"], cwd=REPO_ROOT)
            if res.returncode != 0:
                all_results.append({
                    "suite": "build",
                    "case": "full_build",
                    "status": "FAIL",
                    "duration_us": 0,
                    "detail": "",
                    "error": "build failed before launching QEMU",
                })
                qemu_suites = []
        if qemu_suites:
            q_results, meta = run_qemu_suites(qemu_suites, timeout_sec=args.timeout, verbose=args.verbose)
            all_results.extend(q_results)

    if args.case:
        needle = args.case.lower()
        filtered = [r for r in all_results if needle in r.get("case", "").lower()]
        if not filtered:
            filtered.append({
                "suite": "filter",
                "case": args.case,
                "status": "FAIL",
                "duration_us": 0,
                "detail": "",
                "error": f"no test case matched '{args.case}'",
            })
        all_results = filtered

    passed = sum(1 for r in all_results if r.get("status") == "PASS")
    failed = sum(1 for r in all_results if r.get("status") != "PASS")
    overall = "PASS" if failed == 0 and not meta.get("panicked") else "FAIL"

    report = {
        "status": overall,
        "selected_suites": selected,
        "passed": passed,
        "failed": failed,
        "panicked": meta.get("panicked", False),
        "cases": all_results,
        "kernel_stress": meta.get("stress"),
        "audit_event_count": len(meta.get("audit_events", [])),
    }
    report_path = os.path.join(ARTIFACTS_DIR, "report.json")
    with open(report_path, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2)

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print_table(all_results)
        print(f"RESULT: {overall}  ({passed} passed, {failed} failed)  |  Report: {report_path}")

    return 0 if overall == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
