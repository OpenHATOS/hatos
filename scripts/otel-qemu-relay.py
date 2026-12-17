#!/usr/bin/env python3
"""Relay a QEMU guest's HTTPS OTLP requests to an authenticated HTTPS receiver."""
from __future__ import annotations

import argparse
import http.server
import hmac
import os
from pathlib import Path
import secrets
import signal
import ssl
import subprocess
import tempfile
import urllib.error
import urllib.parse
import urllib.request

MAX_BODY = 4 * 1024 * 1024


def stop_on_term(_signum: int, _frame: object) -> None:
    raise KeyboardInterrupt


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req: object, fp: object, code: int, msg: str, headers: object, newurl: str) -> None:
        return None


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upstream", required=True, help="HTTPS OTLP base URL")
    parser.add_argument("--port", type=int, default=18445)
    parser.add_argument("--stream", default="hatos_qemu")
    args = parser.parse_args()
    parsed = urllib.parse.urlsplit(args.upstream)
    if parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.query or parsed.fragment:
        parser.error("upstream must be an HTTPS base URL without credentials, query or fragment")
    authorization = os.environ.get("HATOS_OTEL_UPSTREAM_AUTHORIZATION", "")
    if not authorization or "\n" in authorization or "\r" in authorization:
        parser.error("set HATOS_OTEL_UPSTREAM_AUTHORIZATION to an HTTP authorization header value")
    upstream = args.upstream.rstrip("/")
    targets = {name: upstream + name for name in ("/v1/logs", "/v1/metrics", "/v1/traces")}
    opener = urllib.request.build_opener(NoRedirect())
    guest_auth = "Bearer " + secrets.token_urlsafe(32)

    class Handler(http.server.BaseHTTPRequestHandler):
        def setup(self) -> None:
            super().setup()
            self.connection.settimeout(5)

        def do_POST(self) -> None:
            target = targets.get(self.path)
            if target is None:
                self.send_error(404)
                return
            if not hmac.compare_digest(self.headers.get("Authorization", ""), guest_auth):
                self.send_error(401)
                return
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                self.send_error(400)
                return
            if not 0 < length <= MAX_BODY:
                self.send_error(413)
                return
            body = self.rfile.read(length)
            headers = {"Authorization": authorization, "Content-Type": self.headers.get("Content-Type", "application/x-protobuf"), "stream-name": args.stream}
            if self.headers.get("Content-Encoding"):
                headers["Content-Encoding"] = self.headers["Content-Encoding"]
            request = urllib.request.Request(target, body, headers)
            try:
                with opener.open(request, timeout=10) as response:
                    code, output = response.status, response.read()
            except urllib.error.HTTPError as error:
                code, output = (503 if 300 <= error.code < 400 else error.code), b""
            except (OSError, ValueError):
                code, output = 503, b""
            print(f"{self.path} status={code} bytes={length}", flush=True)
            try:
                self.send_response(code)
                self.send_header("Content-Length", str(len(output)))
                self.end_headers()
                self.wfile.write(output)
            except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
                pass

        def log_message(self, *_args: object) -> None:
            pass

    with tempfile.TemporaryDirectory(prefix="hatos-otel-", dir="/dev/shm") as directory:
        path = Path(directory)
        (path / "headers").write_text("Authorization: " + guest_auth + "\n")
        (path / "headers").chmod(0o600)
        def openssl(*argv: str) -> None:
            subprocess.run(["openssl", *argv], cwd=path, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=HATOS QEMU telemetry CA", "-addext", "basicConstraints=critical,CA:TRUE")
        openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", "server.key", "-out", "server.csr", "-subj", "/CN=HATOS QEMU telemetry relay")
        (path / "server.ext").write_text("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:10.0.2.2\n")
        openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", "server.pem", "-days", "2", "-extfile", "server.ext")
        server = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.minimum_version = ssl.TLSVersion.TLSv1_2
        context.load_cert_chain(path / "server.pem", path / "server.key")
        server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
        runtime = os.environ.get("XDG_RUNTIME_DIR")
        stable = Path(runtime) / "hatos-qemu-otel" if runtime else None
        links = ((stable / "ca.pem" if stable else None, path / "ca.pem"),
                 (stable / "headers" if stable else None, path / "headers"))
        for link, target in links:
            if not link:
                continue
            link.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            temporary_link = link.with_name(link.name + ".new")
            temporary_link.unlink(missing_ok=True)
            temporary_link.symlink_to(target)
            temporary_link.replace(link)
        print(f"CA={path / 'ca.pem'} HEADERS={path / 'headers'} PORT={server.server_port}", flush=True)
        signal.signal(signal.SIGTERM, stop_on_term)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            server.server_close()
            for link, target in links:
                if link and link.is_symlink() and link.resolve() == target:
                    link.unlink()


if __name__ == "__main__":
    main()
