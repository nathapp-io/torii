#!/usr/bin/env python3
"""A fake provider for the example tests: it needs no key and calls nothing.

    provider.py [PORT]

Every request but /stream is answered 200 with a short JSON body. A request to
/stream is answered 200 with a chunk every CHUNK_SECS seconds for a while and
then an ending chunk that says how many there were, so that a reply can outlast a replacement of an instance.
The stream's length is the `seconds` query argument, or STREAM_SECS (10 by
default), and the interval between chunks is CHUNK_SECS (0.25 by default).

Needs only the standard library, version 3.9 or later.
"""

import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

STREAM_SECS = float(os.environ.get("STREAM_SECS", "10"))
CHUNK_SECS = float(os.environ.get("CHUNK_SECS", "0.25"))
BODY = b'{"ok":true}'


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        print("provider: " + (fmt % args), flush=True)

    def do_GET(self):
        self.answer()

    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        if length:
            self.rfile.read(length)
        self.answer()

    def answer(self):
        url = urlsplit(self.path)
        if url.path == "/stream":
            self.stream(url.query)
            return
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(BODY)))
        self.end_headers()
        self.wfile.write(BODY)

    def stream(self, query):
        seconds = STREAM_SECS
        asked = parse_qs(query).get("seconds")
        if asked:
            seconds = float(asked[0])
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("transfer-encoding", "chunked")
        self.end_headers()
        deadline = time.monotonic() + seconds
        number = 0
        try:
            while time.monotonic() < deadline:
                number += 1
                self.chunk(b"data: %d\n\n" % number)
                time.sleep(CHUNK_SECS)
            self.chunk(b"data: end %d\n\n" % number)
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            print("provider: stream cut", flush=True)
        self.close_connection = True

    def chunk(self, data):
        self.wfile.write(b"%x\r\n%s\r\n" % (len(data), data))
        self.wfile.flush()


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else int(os.environ.get("PORT", "8800"))
    server = ThreadingHTTPServer(("0.0.0.0", port), Handler)
    server.daemon_threads = True
    print("provider: listening on %d" % port, flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
