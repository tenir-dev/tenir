#!/usr/bin/env python3
"""An HTTPS echo server whose certificate comes from Agent Substrate's
servicedns signer, as AX's own end-to-end test runs one (test/e2e/manifests/
echo.yaml). It answers every request with the headers it received, and logs
them."""
import json
import ssl
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Echo(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        print(time.strftime("%H:%M:%S"), self.client_address[0], fmt % args, flush=True)

    def answer(self):
        body = json.dumps({"path": self.path, "method": self.command, "headers": dict(self.headers)}).encode()
        print(time.strftime("%H:%M:%S"), "echo", body.decode(), flush=True)
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = do_PUT = answer


server = ThreadingHTTPServer(("", 8443), Echo)
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain("/run/servicedns.podcert.ate.dev/credential-bundle.pem")
server.socket = tls.wrap_socket(server.socket, server_side=True)
print("echo listening on 8443", file=sys.stderr, flush=True)
server.serve_forever()
