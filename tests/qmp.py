#!/usr/bin/env python3
"""Minimal stdlib-only QEMU Machine Protocol (QMP) client & PPM image verifier."""

import json
import os
import socket
import time


class QmpClient:
    def __init__(self, host="127.0.0.1", port=4445):
        self.host = host
        self.port = port
        self.sock = None

    def connect(self, timeout=15.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                s.settimeout(2.0)
                s.connect((self.host, self.port))
                self.sock = s
                greeting = self._recv_json()
                if greeting and "QMP" in greeting:
                    self.execute("qmp_capabilities")
                    return True
                s.close()
            except OSError:
                time.sleep(0.2)
        return False

    def _recv_json(self):
        buf = b""
        while b"\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                return None
            buf += chunk
        line = buf.split(b"\n", 1)[0]
        return json.loads(line.decode("utf-8", errors="ignore"))

    def execute(self, cmd, arguments=None):
        payload = {"execute": cmd}
        if arguments:
            payload["arguments"] = arguments
        self.sock.sendall((json.dumps(payload) + "\r\n").encode("utf-8"))
        while True:
            resp = self._recv_json()
            if resp is None:
                return None
            if "return" in resp or "error" in resp:
                return resp

    def screendump(self, filepath):
        return self.execute("screendump", {"filename": os.path.abspath(filepath)})

    def send_key(self, key_name):
        return self.execute("send-key", {"keys": [{"type": "qcode", "data": key_name}]})

    def send_key_combo(self, key_names):
        return self.execute(
            "send-key",
            {"keys": [{"type": "qcode", "data": k} for k in key_names]},
        )

    def mouse_move(self, dx, dy):
        return self.execute(
            "input-send-event",
            {
                "events": [
                    {"type": "rel", "data": {"axis": "x", "value": int(dx)}},
                    {"type": "rel", "data": {"axis": "y", "value": int(dy)}},
                ]
            },
        )

    def mouse_click(self, button="left"):
        self.execute("input-send-event", {"events": [{"type": "btn", "data": {"down": True, "button": button}}]})
        time.sleep(0.08)
        self.execute("input-send-event", {"events": [{"type": "btn", "data": {"down": False, "button": button}}]})

    def quit(self):
        if self.sock is None:
            return
        try:
            self.execute("quit")
        except Exception:
            pass
        try:
            self.sock.close()
        except Exception:
            pass
        self.sock = None


def parse_ppm(ppm_path):
    """Parses a raw P6 PPM file and returns `(width, height, rgb_bytes)`."""
    if not os.path.exists(ppm_path):
        return None, None, "screendump file not created"
    with open(ppm_path, "rb") as f:
        data = f.read()
    if not data.startswith(b"P6"):
        return None, None, "invalid PPM magic header"

    lines = []
    idx = 0
    while len(lines) < 3 and idx < len(data):
        nl = data.find(b"\n", idx)
        if nl == -1:
            break
        line = data[idx:nl].strip()
        if not line.startswith(b"#"):
            lines.append(line.decode("ascii", errors="ignore"))
        idx = nl + 1

    if len(lines) < 3:
        return None, None, "incomplete PPM header"

    dims = lines[1].split()
    w, h = int(dims[0]), int(dims[1])
    pixels = data[idx:]
    expected_len = w * h * 3
    if len(pixels) < expected_len:
        return None, None, f"truncated pixel buffer ({len(pixels)} < {expected_len})"
    return w, h, pixels[:expected_len]


def verify_ppm_image(ppm_path):
    """Verifies PPM resolution and non-blank visual entropy."""
    w, h, pixels = parse_ppm(ppm_path)
    if w is None:
        return False, pixels
    expected_len = w * h * 3
    unique_colors = set()
    step = max(3, (expected_len // 2000) * 3)
    for offset in range(0, expected_len - 3, step):
        unique_colors.add((pixels[offset], pixels[offset + 1], pixels[offset + 2]))
    if len(unique_colors) < 5:
        return False, f"screen appears blank/solid ({len(unique_colors)} sampled colors)"
    return True, f"valid {w}x{h} frame ({len(unique_colors)} sampled distinct colors)"


def compare_ppm_diff(before_path, after_path, sample_step=16):
    """Returns `(diff_ratio_pct, detail_msg)` measuring visual pixel changes between two PPM frames."""
    w1, h1, p1 = parse_ppm(before_path)
    if w1 is None:
        return 0.0, f"before invalid: {p1}"
    w2, h2, p2 = parse_ppm(after_path)
    if w2 is None:
        return 0.0, f"after invalid: {p2}"
    if (w1, h1) != (w2, h2):
        return 100.0, f"resolution changed ({w1}x{h1} -> {w2}x{h2})"

    total_pixels = w1 * h1
    stride = max(1, sample_step)
    sampled = 0
    changed = 0
    for px in range(0, total_pixels, stride):
        off = px * 3
        sampled += 1
        if p1[off : off + 3] != p2[off : off + 3]:
            changed += 1
    pct = (changed * 100.0) / max(1, sampled)
    return pct, f"{changed}/{sampled} sampled pixels changed ({pct:.2f}%)"
