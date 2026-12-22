#!/usr/bin/env python3
"""Throwaway static server for headless field screenshots. Serves index.html and a mock /v1/map."""
import http.server, json, sys, os

MOCK = json.load(open(os.path.join(os.path.dirname(__file__), "map.json")))

class H(http.server.SimpleHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/v1/map"):
            body = json.dumps(MOCK).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        super().do_GET()
    def log_message(self, *a): pass

http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()