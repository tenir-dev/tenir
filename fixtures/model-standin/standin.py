# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""An OpenAI-compatible stand-in for a model, for Tenir's suite.

It answers chat completions with a text that quotes the question, and only
to the key it expects, so a run that gets an answer proves that the egress
gateway replaced the agent's placeholder with the charter's credential. It
logs one line for each request, with whether the key was the expected one,
and never the key itself.

In the cluster it serves HTTPS with the pod's service certificate, which
Agent Substrate's egress gateway trusts, the way AX's own echo server does
in its tests. Without that certificate it serves plain HTTP, as a plain
container does in CI.
"""

import http.server
import json
import os
import ssl
import sys

KEY = os.environ.get("STANDIN_KEY", "sk-dummy-tenir")
BUNDLE = os.environ.get(
    "STANDIN_TLS_BUNDLE", "/run/servicedns.podcert.ate.dev/credential-bundle.pem"
)
PORT = int(os.environ.get("STANDIN_PORT", "8443"))


class StandIn(http.server.BaseHTTPRequestHandler):
    server_version = "model-standin"

    def send(self, status, body, note=""):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        print(f"{self.command} {self.path} {status} {note}".rstrip(), flush=True)

    def do_GET(self):
        if self.path in ("/", "/healthz"):
            self.send(200, {"ok": True})
        elif self.path == "/v1/models":
            self.send(200, {"object": "list", "data": [{"id": "standin", "object": "model"}]})
        else:
            self.send(404, {"error": {"message": f"no {self.path} here"}})

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send(404, {"error": {"message": f"no {self.path} here"}})
            return
        if self.headers.get("Authorization", "") != f"Bearer {KEY}":
            self.send(
                401,
                {"error": {"message": "invalid api key", "type": "invalid_request_error"}},
                "key=unexpected",
            )
            return
        length = int(self.headers.get("Content-Length") or 0)
        try:
            request = json.loads(self.rfile.read(length) or b"{}")
        except json.JSONDecodeError:
            self.send(400, {"error": {"message": "the body is not JSON"}}, "key=expected")
            return
        question = next(
            (
                m.get("content", "")
                for m in reversed(request.get("messages", []))
                if m.get("role") == "user"
            ),
            "",
        )
        self.send(
            200,
            {
                "id": "chatcmpl-standin",
                "object": "chat.completion",
                "created": 0,
                "model": request.get("model", "standin"),
                "choices": [
                    {
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": f"Stand-in answer to: {question}",
                        },
                        "finish_reason": "stop",
                    }
                ],
                "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
            },
            "key=expected",
        )

    def log_message(self, format, *args):
        pass


def main():
    server = http.server.ThreadingHTTPServer(("", PORT), StandIn)
    scheme = "http"
    if os.path.exists(BUNDLE):
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(BUNDLE)
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        scheme = "https"
    print(f"model-standin serves {scheme} on {PORT}", flush=True)
    sys.stdout.flush()
    server.serve_forever()


if __name__ == "__main__":
    main()
