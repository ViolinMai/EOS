#!/usr/bin/env python3
"""Tier 2/3 headless QEMU runner for EOS in-guest & GUI verification suites."""

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time

from fixtures import generate_fixtures
from qmp import QmpClient, compare_ppm_diff, verify_ppm_image

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
TOOLS_DIR = os.path.join(REPO_ROOT, "tools")
HOST_DIR = os.path.join(REPO_ROOT, "host")
TARGET_DIR = os.path.join(REPO_ROOT, "target")
ARTIFACTS_DIR = os.path.join(REPO_ROOT, "tests", "artifacts")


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


def build_test_share_image(share_dir, share_img_path):
    """Creates a compact 256MB FAT32 image with fonts, fixtures, stdlib, and test_plan.ini."""
    assert shutil.which("mkfs.vfat") and shutil.which("mcopy"), "mkfs.vfat and mcopy are required"
    if os.path.exists(share_img_path):
        os.remove(share_img_path)
    subprocess.run(["truncate", "-s", "256M", share_img_path], check=True)
    subprocess.run(["mkfs.vfat", "-F", "32", "-n", "EOSSHARE", share_img_path], stdout=subprocess.DEVNULL, check=True)
    for item in os.listdir(share_dir):
        src_item = os.path.join(share_dir, item)
        subprocess.run(["mcopy", "-s", "-o", "-i", share_img_path, src_item, "::"], check=False)


def seed_font_and_python(share_dir):
    fonts_dst = os.path.join(share_dir, "fonts")
    os.makedirs(fonts_dst, exist_ok=True)
    src_font_candidates = [
        os.path.join(TARGET_DIR, "EOS_SHARE", "fonts", "segoeui.ttf"),
        "/mnt/storage/delete/EOS_SHARE/fonts/segoeui.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    ]
    for fc in src_font_candidates:
        if os.path.isfile(fc):
            shutil.copyfile(fc, os.path.join(fonts_dst, "segoeui.ttf"))
            break

    # Populate python_stdlib directory expected by userspace/src/ffi_python.c
    py_zip_candidates = [
        os.path.join(REPO_ROOT, "userspace", "vendor", "python", "python312.zip"),
        os.path.join(TARGET_DIR, "EOS_SHARE", "python312.zip"),
        "/mnt/storage/delete/EOS_SHARE/python312.zip",
    ]
    for pz in py_zip_candidates:
        if os.path.isfile(pz):
            import zipfile
            stdlib_dst = os.path.join(share_dir, "python_stdlib")
            os.makedirs(stdlib_dst, exist_ok=True)
            with zipfile.ZipFile(pz, "r") as zf:
                zf.extractall(stdlib_dst)
            break


def run_qemu_suites(suites, timeout_sec=45, verbose=False):
    """Runs requested guest suites (`core`, `media`, `python`, `gui`) inside headless QEMU."""
    os.makedirs(ARTIFACTS_DIR, exist_ok=True)
    serial_log = os.path.join(ARTIFACTS_DIR, "serial.log")
    if os.path.exists(serial_log):
        os.remove(serial_log)

    qmp_port = find_free_port()
    share_port = find_free_port()
    stream_port = find_free_port()
    want_media = "media" in suites
    want_gui = "gui" in suites

    results = []
    audit_events = []
    stress_json = None
    panicked = False
    summary_seen = False
    desktop_ready = False
    gui_checked = False
    companion_procs = []

    with tempfile.TemporaryDirectory(prefix="eos_qemu_test_") as tmp:
        share_dir = os.path.join(tmp, "EOS_SHARE")
        ts_dir = os.path.join(share_dir, "TEST_SUBJECT")
        share_img = os.path.join(tmp, "eos_share_test.img")

        seed_font_and_python(share_dir)
        generate_fixtures(ts_dir)

        plan_lines = [
            "mode=headless_suite",
            f"suites={','.join(suites)}",
            f"share_port={share_port}",
            f"stream_port={stream_port}",
        ]
        with open(os.path.join(ts_dir, "test_plan.ini"), "w", encoding="utf-8") as f:
            f.write("\n".join(plan_lines) + "\n")

        build_test_share_image(share_dir, share_img)

        if want_media:
            share_proc = subprocess.Popen(
                [sys.executable, os.path.join(HOST_DIR, "net_share_server.py"), "--bind", "127.0.0.1", "--port", str(share_port), "--dir", share_dir],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            companion_procs.append(share_proc)

            stream_file = os.path.join(ts_dir, "stream_sample.bin")
            stream_proc = subprocess.Popen(
                [sys.executable, os.path.join(HOST_DIR, "eos_stream_server.py"), "--headless", "--quiet", "--bind", "0.0.0.0", "--port", str(stream_port), "--add", stream_file],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            companion_procs.append(stream_proc)
            wait_port("127.0.0.1", share_port, timeout=3.0)
            wait_port("127.0.0.1", stream_port, timeout=3.0)

        qemu_cmd = [
            sys.executable, os.path.join(TOOLS_DIR, "run_qemu.py"),
            "--skip-build",
            "--headless",
            "--no-services",
            "--qmp", f"tcp:127.0.0.1:{qmp_port},server,nowait",
            "--serial-file", serial_log,
            "--share-dir", share_dir,
            "--share-img", share_img,
        ]
        qemu_proc = subprocess.Popen(qemu_cmd, cwd=REPO_ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        qmp = QmpClient("127.0.0.1", qmp_port)

        try:
            if not qmp.connect(timeout=15.0):
                results.append({
                    "suite": "qemu",
                    "case": "qemu_qmp_connect",
                    "status": "FAIL",
                    "duration_us": 0,
                    "detail": "",
                    "error": f"could not connect to QMP on 127.0.0.1:{qmp_port}",
                })
                return results, {"audit_events": audit_events, "stress": stress_json, "panicked": panicked}

            start = time.time()
            seen_lines = 0
            guest_suites_requested = any(s in suites for s in ("core", "media", "python"))

            while time.time() - start < timeout_sec:
                if os.path.exists(serial_log):
                    with open(serial_log, "r", encoding="utf-8", errors="ignore") as f:
                        lines = f.readlines()
                    for line in lines[seen_lines:]:
                        clean = line.strip()
                        if "[KERNEL PANIC]" in clean or "\"event\":\"PANIC\"" in clean:
                            panicked = True
                            if verbose:
                                print(f"    [!] {clean}")
                        if "[EOS_STRESS_JSON]" in clean:
                            part = clean.split("[EOS_STRESS_JSON]", 1)[1].strip()
                            try:
                                stress_json = json.loads(part)
                            except json.JSONDecodeError:
                                pass
                        if "[EOS_AUDIT]" in clean:
                            part = clean.split("[EOS_AUDIT]", 1)[1].strip()
                            try:
                                ev = json.loads(part)
                                audit_events.append(ev)
                                if verbose:
                                    print(f"    [AUDIT] {ev.get('status')} {ev.get('subsys')}:{ev.get('event')} - {ev.get('details')}")
                                if "FIRST_FRAME:PASS" in str(ev.get("details", "")):
                                    desktop_ready = True
                            except json.JSONDecodeError:
                                pass
                        if "[EOS_TEST]" in clean:
                            part = clean.split("[EOS_TEST]", 1)[1].strip()
                            try:
                                rec = json.loads(part)
                                if rec.get("case") == "__SUMMARY__":
                                    summary_seen = True
                                else:
                                    results.append(rec)
                                    if verbose:
                                        print(f"    [TEST] {rec.get('status')} {rec.get('suite')}:{rec.get('case')} {rec.get('detail') or rec.get('error')}")
                            except json.JSONDecodeError:
                                pass
                    seen_lines = len(lines)

                if panicked:
                    break

                if want_gui and desktop_ready and not gui_checked:
                    gui_checked = True
                    before_ppm = os.path.join(ARTIFACTS_DIR, "gui_before.ppm")
                    after_ppm = os.path.join(ARTIFACTS_DIR, "gui_after.ppm")
                    time.sleep(0.6)
                    qmp.screendump(before_ppm)
                    time.sleep(0.3)
                    ok, msg = verify_ppm_image(before_ppm)
                    results.append({
                        "suite": "gui",
                        "case": "gui_first_frame_valid",
                        "status": "PASS" if ok else "FAIL",
                        "duration_us": 0,
                        "detail": msg if ok else "",
                        "error": "" if ok else msg,
                    })
                    # Trigger interactive input: move cursor + open Alt+Space command palette
                    qmp.mouse_move(120, 80)
                    time.sleep(0.15)
                    qmp.send_key_combo(["alt", "spc"])
                    time.sleep(0.6)
                    qmp.screendump(after_ppm)
                    time.sleep(0.2)
                    diff_pct, diff_msg = compare_ppm_diff(before_ppm, after_ppm)
                    results.append({
                        "suite": "gui",
                        "case": "gui_input_visual_response",
                        "status": "PASS" if diff_pct > 0.05 else "FAIL",
                        "duration_us": 0,
                        "detail": diff_msg if diff_pct > 0.05 else "",
                        "error": "" if diff_pct > 0.05 else f"no visible UI change after input: {diff_msg}",
                    })

                done_guest = (not guest_suites_requested) or summary_seen
                done_gui = (not want_gui) or gui_checked
                if done_guest and done_gui:
                    break

                if qemu_proc.poll() is not None and seen_lines > 0:
                    break
                time.sleep(0.25)

            if panicked:
                results.append({
                    "suite": "kernel",
                    "case": "zero_kernel_panics",
                    "status": "FAIL",
                    "duration_us": 0,
                    "detail": "",
                    "error": "kernel panic detected in COM1 serial log",
                })
            else:
                # Verify core kernel boot subsystems actually passed
                passed_subsys = {ev.get("subsys") for ev in audit_events if ev.get("status") == "PASS"}
                req = {"MM_PMM", "MM_HEAP", "SMP", "VFS_TAR", "VFS_EXT2"}
                missing = sorted(req - passed_subsys)
                results.insert(0, {
                    "suite": "kernel",
                    "case": "kernel_boot_self_audit",
                    "status": "PASS" if not missing else "FAIL",
                    "duration_us": 0,
                    "detail": f"core subsystems OK: {sorted(req)}" if not missing else "",
                    "error": f"missing kernel PASS events: {missing}" if missing else "",
                })

            if guest_suites_requested and not summary_seen and not panicked:
                results.append({
                    "suite": "qemu",
                    "case": "guest_suite_completion",
                    "status": "FAIL",
                    "duration_us": 0,
                    "detail": "",
                    "error": f"timed out after {timeout_sec}s waiting for [EOS_TEST] __SUMMARY__",
                })

            if want_gui and not gui_checked and not panicked:
                results.append({
                    "suite": "gui",
                    "case": "gui_first_frame_valid",
                    "status": "FAIL",
                    "duration_us": 0,
                    "detail": "",
                    "error": f"timed out after {timeout_sec}s waiting for FIRST_FRAME:PASS",
                })

        finally:
            qmp.quit()
            qemu_proc.terminate()
            try:
                qemu_proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                qemu_proc.kill()
            for p in companion_procs:
                p.terminate()
                try:
                    p.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    p.kill()

    return results, {"audit_events": audit_events, "stress": stress_json, "panicked": panicked}
