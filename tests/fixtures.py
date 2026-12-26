#!/usr/bin/env python3
"""Deterministic golden fixture generator for EOS headless test suites."""

import io
import json
import math
import os
import shutil
import struct
import subprocess
import wave
import zlib


def crc32_hex(data: bytes) -> str:
    return f"{zlib.crc32(data) & 0xFFFFFFFF:08x}"


def make_png_rgba(width: int, height: int, pixels_argb: list[int]) -> bytes:
    """Generates a valid RGBA PNG file from an ARGB8888 pixel list."""
    raw_rows = bytearray()
    for y in range(height):
        raw_rows.append(0)
        for x in range(width):
            argb = pixels_argb[y * width + x]
            a = (argb >> 24) & 0xFF
            r = (argb >> 16) & 0xFF
            g = (argb >> 8) & 0xFF
            b = argb & 0xFF
            raw_rows.extend((r, g, b, a))

    def png_chunk(chunk_type: bytes, data: bytes) -> bytes:
        c = chunk_type + data
        return struct.pack(">I", len(data)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw_rows), 9)
    return (
        b"\x89PNG\r\n\x1a\n"
        + png_chunk(b"IHDR", ihdr)
        + png_chunk(b"IDAT", idat)
        + png_chunk(b"IEND", b"")
    )


def make_wav_sine(freq_hz=440.0, duration_sec=0.25, sample_rate=22050) -> bytes:
    """Generates a mono 16-bit PCM WAV file."""
    num_samples = int(duration_sec * sample_rate)
    samples = [
        int(16000.0 * math.sin(2.0 * math.pi * freq_hz * (i / sample_rate)))
        for i in range(num_samples)
    ]
    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sample_rate)
        wf.writeframes(struct.pack(f"<{len(samples)}h", *samples))
    return buf.getvalue()


def make_stream_sample_bin(size: int = 4096) -> bytes:
    """Generates a deterministic binary blob for exact HTTP Range verification."""
    return bytes(((i * 73 + 29) ^ (i >> 3)) & 0xFF for i in range(size))


def maybe_generate_test_mp4(dst_path: str) -> bool:
    """Generates a tiny deterministic 1s 64x64 MP4 clip if ffmpeg is installed."""
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        return False
    for vcodec in ("libx264", "mpeg4"):
        cmd = [
            ffmpeg, "-y", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc=duration=1:size=64x64:rate=10",
            "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
            "-c:v", vcodec, "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-shortest",
            "-movflags", "+faststart",
            dst_path,
        ]
        res = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if res.returncode == 0 and os.path.exists(dst_path) and os.path.getsize(dst_path) > 0:
            return True
    if os.path.exists(dst_path):
        os.remove(dst_path)
    return False


def generate_fixtures(test_subject_dir: str) -> dict:
    """Creates all golden fixtures inside `test_subject_dir` and returns the manifest."""
    os.makedirs(test_subject_dir, exist_ok=True)
    files_meta = {}

    def write_fixture(name: str, data: bytes):
        path = os.path.join(test_subject_dir, name)
        with open(path, "wb") as f:
            f.write(data)
        files_meta[name] = {"size": len(data), "crc32": crc32_hex(data)}

    # 1. 16x16 Golden Color Bars PNG
    w, h = 16, 16
    bars = [
        0xFFFF0000, 0xFF00FF00, 0xFF0000FF, 0xFFFFFF00,
        0xFF00FFFF, 0xFFFF00FF, 0xFFFFFFFF, 0xFF1E293B,
    ]
    pixels = [bars[(x * len(bars)) // w] for _y in range(h) for x in range(w)]
    write_fixture("color_bars_16x16.png", make_png_rgba(w, h, pixels))

    # 2. Bilingual Pangram
    pangram = (
        "The quick brown fox jumps over the lazy dog. 0123456789\n"
        "نظام إي أو إس للميديا والبث والتخزين المؤقت\n"
    ).encode("utf-8")
    write_fixture("test_pangram.txt", pangram)

    # 3. Sample CSV
    csv_data = b"id,name,bitrate_kbps,codec\n1,demo_clip,2500,h264\n2,tone_440,352,pcm\n"
    write_fixture("sample_table.csv", csv_data)

    # 4. Audio Sine WAV
    write_fixture("tone_440hz.wav", make_wav_sine())

    # 5. Python Golden Script
    py_script = (
        "def compute_matrix_trace(n):\n"
        "    return sum(i * i for i in range(n))\n"
        "print(f'TRACE_10={compute_matrix_trace(10)}')\n"
    ).encode("utf-8")
    write_fixture("01_math_matrix.py", py_script)

    # 6. Deterministic Binary Blob for HTTP Range 206 Verification
    stream_blob = make_stream_sample_bin(4096)
    write_fixture("stream_sample.bin", stream_blob)
    range_crc = crc32_hex(stream_blob[64:192])

    # 7. Optional tiny MP4 video clip
    mp4_path = os.path.join(test_subject_dir, "test_clip.mp4")
    has_mp4 = maybe_generate_test_mp4(mp4_path)
    if has_mp4:
        with open(mp4_path, "rb") as f:
            mp4_bytes = f.read()
        files_meta["test_clip.mp4"] = {"size": len(mp4_bytes), "crc32": crc32_hex(mp4_bytes)}

    manifest = {
        "schema_version": 2,
        "description": "EOS Automated Headless Test Golden Fixtures",
        "files": files_meta,
        "golden_matrices": {
            "color_bars_16x16.png": {
                "width": w,
                "height": h,
                "top_left_argb": "0xFFFF0000",
                "center_argb": "0xFF00FFFF",
                "bottom_right_argb": "0xFF1E293B",
            }
        },
        "stream_sample_range_64_191_crc32": range_crc,
        "has_test_clip_mp4": has_mp4,
    }
    manifest_path = os.path.join(test_subject_dir, "expected_manifest.json")
    with open(manifest_path, "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2)
    return manifest


if __name__ == "__main__":
    import sys
    out_dir = sys.argv[1] if len(sys.argv) > 1 else os.path.abspath("target/EOS_SHARE/TEST_SUBJECT")
    m = generate_fixtures(out_dir)
    print(f"[+] Generated {len(m['files'])} golden fixtures in {out_dir} (mp4={m['has_test_clip_mp4']})")
