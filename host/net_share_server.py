#!/usr/bin/env python3
"""EOS Host HTTP File Share Server (read-only directory listing & file streaming)."""

import argparse
import http.server
import os
import socketserver
import sys
import urllib.parse


class EosNetShareHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):
        if getattr(self.server, "verbose", False):
            sys.stderr.write(f"[NET_SHARE] {self.client_address[0]} -> {format % args}\n")

    def _resolve_fs_path(self, url_path):
        clean = urllib.parse.unquote(url_path.split("?", 1)[0]).lstrip("/")
        if "\x00" in clean:
            return None
        root = os.path.realpath(self.server.share_dir)
        target = os.path.realpath(os.path.join(root, clean))
        try:
            if os.path.commonpath([root, target]) != root:
                return None
        except ValueError:
            return None
        return target

    def _send_error_text(self, code, msg):
        body = (msg + "\n").encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        raw_unquoted = urllib.parse.unquote(parsed.path)

        # Reject raw traversal segments early
        if any(seg == ".." for seg in raw_unquoted.replace("\\", "/").split("/")):
            self._send_error_text(403, "Forbidden")
            return

        fs_path = self._resolve_fs_path(parsed.path)
        if fs_path is None:
            self._send_error_text(403, "Forbidden")
            return
        if not os.path.exists(fs_path):
            self._send_error_text(404, "Not Found")
            return

        if os.path.isdir(fs_path):
            lines = []
            try:
                for name in sorted(os.listdir(fs_path)):
                    if name.startswith("."):
                        continue
                    full = os.path.join(fs_path, name)
                    if os.path.isdir(full):
                        lines.append(f"D|0|{name}")
                    else:
                        sz = os.path.getsize(full)
                        lines.append(f"F|{sz}|{name}")
            except OSError:
                pass
            body = ("\n".join(lines) + ("\n" if lines else "")).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)
            return

        file_size = os.path.getsize(fs_path)
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(file_size))
        self.send_header("Connection", "close")
        self.end_headers()
        with open(fs_path, "rb") as f:
            while True:
                chunk = f.read(65536)
                if not chunk:
                    break
                try:
                    self.wfile.write(chunk)
                except (BrokenPipeError, ConnectionResetError):
                    break


class ReusableTCPServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def parse_args(argv):
    parser = argparse.ArgumentParser(description="EOS HTTP Network Share Server")
    parser.add_argument("share_dir_pos", nargs="?", default=None, help="Directory to share (positional)")
    parser.add_argument("port_pos", nargs="?", type=int, default=None, help="Port to bind (positional)")
    parser.add_argument("--dir", dest="share_dir", default=None, help="Directory to share")
    parser.add_argument("--port", type=int, default=None, help="TCP port (default: 8000)")
    parser.add_argument("--bind", default="127.0.0.1", help="Bind address (default: 127.0.0.1)")
    parser.add_argument("--verbose", action="store_true", help="Log HTTP requests")
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(argv if argv is not None else sys.argv[1:])
    share_dir = args.share_dir or args.share_dir_pos or os.path.abspath("target/EOS_SHARE")
    port = args.port if args.port is not None else (args.port_pos if args.port_pos is not None else 8000)
    os.makedirs(share_dir, exist_ok=True)
    try:
        httpd = ReusableTCPServer((args.bind, port), EosNetShareHandler)
        httpd.share_dir = os.path.realpath(share_dir)
        httpd.verbose = args.verbose
        print(f"[*] EOS Network Share Server listening on {args.bind}:{port} -> {httpd.share_dir}", flush=True)
        httpd.serve_forever()
    except OSError as e:
        print(f"[!] Network Share Server skipped (port {port} busy): {e}", flush=True)
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
