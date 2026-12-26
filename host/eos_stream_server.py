#!/usr/bin/env python3
"""EOS Host Media Stream Server (read-only HTTP/1.1 with RFC 9110 Range 206 support)."""

import argparse
import http.server
import json
import os
import shlex
import socket
import socketserver
import sys
import threading
import time
import urllib.parse

CATALOG_LOCK = threading.Lock()
CATALOG = {}  # id -> dict
NEXT_ID = 1


def get_local_ip():
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.connect(("8.8.8.8", 80))
        ip = s.getsockname()[0]
        s.close()
        return ip
    except Exception:
        return "127.0.0.1"


def fmt_size(num):
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if num < 1024.0:
            return f"{num:.1f} {unit}" if unit != "B" else f"{int(num)} B"
        num /= 1024.0
    return f"{num:.1f} PB"


def add_path(raw_path):
    global NEXT_ID
    path = os.path.abspath(os.path.expanduser(raw_path))
    if not os.path.exists(path):
        print(f"  [!] Not found: {raw_path}")
        return 0
    added = 0
    files = []
    if os.path.isdir(path):
        for name in sorted(os.listdir(path)):
            if name.startswith("."):
                continue
            full = os.path.join(path, name)
            if os.path.isfile(full):
                files.append(full)
    elif os.path.isfile(path):
        files.append(path)

    with CATALOG_LOCK:
        existing_paths = {v["path"] for v in CATALOG.values()}
        for fpath in files:
            if fpath in existing_paths:
                continue
            sz = os.path.getsize(fpath)
            ext = os.path.splitext(fpath)[1].lower().lstrip(".")
            cid = NEXT_ID
            NEXT_ID += 1
            CATALOG[cid] = {
                "id": cid,
                "name": os.path.basename(fpath),
                "path": fpath,
                "size": sz,
                "ext": ext or "bin",
                "status": "READY",
                "bytes_sent": 0,
                "last_client": "-",
            }
            existing_paths.add(fpath)
            added += 1
    return added


def print_status_table(port):
    host_ip = get_local_ip()
    with CATALOG_LOCK:
        items = list(CATALOG.values())
        total_sz = sum(x["size"] for x in items)
    print("\n" + "=" * 78)
    print(f"  EOS STREAM SERVER  |  Host IP: {host_ip}:{port}  |  QEMU Gateway: 10.0.2.2:{port}")
    print(f"  Files: {len(items)}  |  Total Size: {fmt_size(total_sz)}  |  Mode: Read-Only HTTP Range (206)")
    print("-" * 78)
    if not items:
        print("  (empty) Drag & drop files/folders here and press Enter.")
    else:
        print(f"  {'ID':<4} {'STATUS':<11} {'SIZE':>10}  {'SENT':>10}  {'CLIENT':<12} {'NAME'}")
        print("-" * 78)
        for it in items:
            print(
                f"  {it['id']:<4} {it['status']:<11} {fmt_size(it['size']):>10}  "
                f"{fmt_size(it['bytes_sent']):>10}  {it['last_client']:<12} {it['name']}"
            )
    print("=" * 78)
    print("  Commands: <drag&drop path> | add <path> | rm <id> | ls | clear | quit\n")


class EosStreamHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        if not getattr(self.server, "quiet", False):
            print(f"\n  [HTTP] {self.client_address[0]} -> {fmt % args}", flush=True)

    def _send_bytes(self, code, body, ctype="text/plain; charset=utf-8"):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        path = urllib.parse.unquote(parsed.path)
        client_ip = self.client_address[0]

        if path == "/api/info":
            with CATALOG_LOCK:
                total_sz = sum(x["size"] for x in CATALOG.values())
                count = len(CATALOG)
            payload = json.dumps({
                "server": "EOS-Stream/1.0",
                "host_ip": get_local_ip(),
                "qemu_ip": "10.0.2.2",
                "port": self.server.server_address[1],
                "client_ip": client_ip,
                "file_count": count,
                "total_size": total_sz,
                "mode": "read-only-range",
            }).encode("utf-8")
            self._send_bytes(200, payload, "application/json")
            return

        if path == "/api/catalog" or path == "/":
            with CATALOG_LOCK:
                lines = [
                    f"{x['id']}|{x['size']}|{x['status']}|{x['name']}"
                    for x in CATALOG.values()
                ]
            self._send_bytes(200, ("\n".join(lines) + ("\n" if lines else "")).encode("utf-8"))
            return

        if path.startswith("/stream/"):
            raw_id = path.split("/stream/", 1)[1].split("/", 1)[0]
            try:
                cid = int(raw_id)
            except ValueError:
                self._send_bytes(400, b"Invalid ID\n")
                return

            with CATALOG_LOCK:
                entry = CATALOG.get(cid)
                if not entry:
                    self._send_bytes(404, b"Not Found\n")
                    return
                fpath = entry["path"]
                fsize = entry["size"]
                entry["last_client"] = client_ip

            if not os.path.isfile(fpath):
                with CATALOG_LOCK:
                    if cid in CATALOG:
                        CATALOG[cid]["status"] = "MISSING"
                self._send_bytes(404, b"File Missing\n")
                return

            range_hdr = self.headers.get("Range")
            start, end = 0, max(fsize - 1, 0)
            is_partial = False

            if range_hdr and range_hdr.startswith("bytes="):
                rng = range_hdr[6:].split(",", 1)[0].strip()
                if "-" not in rng:
                    self._send_bytes(416, b"Invalid Range\n")
                    return
                s_str, e_str = rng.split("-", 1)
                try:
                    if s_str:
                        start = int(s_str)
                    if e_str:
                        end = min(int(e_str), max(fsize - 1, 0))
                    elif not s_str:
                        raise ValueError("empty range")
                    if not s_str and e_str:
                        # Suffix byte range: bytes=-N
                        suffix = int(e_str)
                        start = max(0, fsize - suffix)
                        end = max(fsize - 1, 0)
                except ValueError:
                    self._send_bytes(416, b"Invalid Range\n")
                    return
                if fsize == 0 or start >= fsize or start > end or start < 0:
                    self.send_response(416)
                    self.send_header("Content-Range", f"bytes */{fsize}")
                    self.send_header("Content-Length", "0")
                    self.send_header("Connection", "close")
                    self.end_headers()
                    return
                is_partial = True

            length = max(0, end - start + 1) if fsize > 0 else 0
            self.send_response(206 if is_partial else 200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Accept-Ranges", "bytes")
            if is_partial:
                self.send_header("Content-Range", f"bytes {start}-{end}/{fsize}")
            self.send_header("Content-Length", str(length))
            self.send_header("Connection", "close")
            self.end_headers()

            with CATALOG_LOCK:
                CATALOG[cid]["status"] = "STREAMING"

            sent = 0
            try:
                with open(fpath, "rb") as f:
                    f.seek(start)
                    rem = length
                    while rem > 0:
                        chunk = f.read(min(65536, rem))
                        if not chunk:
                            break
                        self.wfile.write(chunk)
                        sent += len(chunk)
                        rem -= len(chunk)
            except (BrokenPipeError, ConnectionResetError):
                pass
            finally:
                with CATALOG_LOCK:
                    if cid in CATALOG:
                        CATALOG[cid]["bytes_sent"] += sent
                        CATALOG[cid]["status"] = "READY"
            return

        self._send_bytes(404, b"Not Found\n")


class ReusableTCPServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def parse_args(argv):
    parser = argparse.ArgumentParser(description="EOS Media HTTP Range Stream Server")
    parser.add_argument("items", nargs="*", help="Optional port (digits) or file/folder paths")
    parser.add_argument("--port", type=int, default=None, help="TCP port to listen on (default: 8000)")
    parser.add_argument("--bind", default="0.0.0.0", help="Bind address (default: 0.0.0.0)")
    parser.add_argument("--add", action="append", default=[], help="Add file or directory to catalog (repeatable)")
    parser.add_argument("--headless", "--no-repl", action="store_true", dest="headless", help="Run without interactive stdin REPL")
    parser.add_argument("--quiet", action="store_true", help="Suppress per-request HTTP logging")
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(argv if argv is not None else sys.argv[1:])
    port = args.port if args.port is not None else 8000
    initial_paths = list(args.add)

    for arg in args.items:
        if args.port is None and arg.isdigit():
            port = int(arg)
        else:
            initial_paths.append(arg)

    for p in initial_paths:
        add_path(p)

    httpd = ReusableTCPServer((args.bind, port), EosStreamHandler)
    httpd.quiet = args.quiet

    if args.headless:
        actual_port = httpd.server_address[1]
        print(f"[*] EOS Stream Server listening on {args.bind}:{actual_port} (headless, {len(CATALOG)} files)", flush=True)
        try:
            httpd.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            httpd.server_close()
        return

    t = threading.Thread(target=httpd.serve_forever, daemon=True)
    t.start()
    print_status_table(port)
    try:
        while True:
            raw = input("eos-share> ").strip()
            if not raw:
                continue
            if raw in ("quit", "exit", "q"):
                break
            elif raw in ("ls", "status", "list"):
                print_status_table(port)
            elif raw == "clear":
                with CATALOG_LOCK:
                    CATALOG.clear()
                print("  [+] Catalog cleared (original host files untouched).")
            elif raw.startswith("rm "):
                try:
                    cid = int(raw[3:].strip())
                    with CATALOG_LOCK:
                        removed = CATALOG.pop(cid, None)
                    print(f"  [+] Removed #{cid}" if removed else f"  [!] ID #{cid} not found")
                except ValueError:
                    print("  [!] Usage: rm <id>")
            else:
                line = raw[4:].strip() if raw.startswith("add ") else raw
                try:
                    parts = shlex.split(line)
                except ValueError:
                    parts = [line.strip("'\"")]
                total = 0
                for p in parts:
                    total += add_path(p)
                print(f"  [+] Added {total} file(s).")
                print_status_table(port)
    except (EOFError, KeyboardInterrupt):
        pass
    finally:
        httpd.shutdown()
        httpd.server_close()


if __name__ == "__main__":
    main()
