#!/usr/bin/env python3
"""EOS Unified Developer & Agent CLI."""

import os
import shutil
import subprocess
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOLS_DIR = os.path.join(REPO_ROOT, "tools")
HOST_DIR = os.path.join(REPO_ROOT, "host")
TESTS_DIR = os.path.join(REPO_ROOT, "tests")

USAGE = """Usage: python3 tools/eos.py <command> [args...]

Commands:
  build [--baremetal]      Build userspace + kernel + QEMU disk images
  run [args...]            Build & launch EOS in QEMU (forwards args to run_qemu.py)
  test [args...]           Run automated headless test suites (forwards args to tests/runner.py)
  iso                      Build Hybrid BIOS+UEFI ISO (target/EOS_Hybrid.iso)
  laptop                   Build bare-metal laptop ISO (target/EOS_Laptop.iso)
  serve-stream [args...]   Launch host media HTTP Range stream server
  serve-share [args...]    Launch host HTTP directory share server
  clean                    Remove temporary test artifacts and logs (preserves vendor & BOOTX64)
"""


def run_py(script_path, extra_args):
    cmd = [sys.executable, script_path] + extra_args
    return subprocess.call(cmd, cwd=REPO_ROOT)


def cmd_clean():
    removed = []
    artifacts_dir = os.path.join(TESTS_DIR, "artifacts")
    if os.path.exists(artifacts_dir):
        shutil.rmtree(artifacts_dir)
        removed.append("tests/artifacts/")
    for name in ("vars.fd",):
        p = os.path.join(REPO_ROOT, "target", name)
        if os.path.exists(p):
            os.remove(p)
            removed.append(f"target/{name}")
    print("[+] Cleaned:", ", ".join(removed) if removed else "(nothing to clean)")
    return 0


def main(argv=None):
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args[0] in ("-h", "--help", "help"):
        print(USAGE)
        return 0

    cmd, rest = args[0], args[1:]
    if cmd == "build":
        return run_py(os.path.join(TOOLS_DIR, "run_qemu.py"), ["--build-only"] + rest)
    if cmd == "run":
        return run_py(os.path.join(TOOLS_DIR, "run_qemu.py"), rest)
    if cmd == "test":
        return run_py(os.path.join(TESTS_DIR, "runner.py"), rest)
    if cmd == "iso":
        return run_py(os.path.join(TOOLS_DIR, "build_iso.py"), rest)
    if cmd == "laptop":
        return run_py(os.path.join(TOOLS_DIR, "build_laptop.py"), rest)
    if cmd == "serve-stream":
        return run_py(os.path.join(HOST_DIR, "eos_stream_server.py"), rest)
    if cmd == "serve-share":
        return run_py(os.path.join(HOST_DIR, "net_share_server.py"), rest)
    if cmd == "clean":
        return cmd_clean()

    print(f"[!] Unknown command: {cmd}\n{USAGE}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
