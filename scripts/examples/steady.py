#!/usr/bin/env python3
"""Sends steady requests through a proxy and one long stream, while instances
behind the proxy are replaced. Exits 0 when every request was answered 200 and
the stream arrived whole, and 1 when any was refused or the stream was cut.

    steady.py --url http://127.0.0.1:8060 --key torii_... [--seconds 15]
              [--stream-seconds 10] [--provider fake] [--stop-file PATH]

The stream starts first, so that a replacement begins after it: the line
`stream began <time>` is printed once the first chunk has arrived. Steady
requests follow every --interval seconds for --seconds seconds. With --stop-file
they go on until that file is there, and for AFTER_STOP requests more, so that
they cover all of a replacement however long it takes; --seconds is then the
longest it may take. The line `stream ended <time>` is printed when the
provider's ending chunk has arrived. The stream is whole when its chunks are
numbered from 1 without a gap up to the count the ending chunk gives.

Needs only the standard library, version 3.9 or later.
"""

import argparse
import http.client
import os
import sys
import threading
import time
from urllib.parse import urlsplit

parser = argparse.ArgumentParser()
parser.add_argument("--url", default="http://127.0.0.1:8060")
parser.add_argument("--key", required=True)
parser.add_argument("--provider", default="fake")
parser.add_argument("--seconds", type=float, default=15.0)
parser.add_argument("--stream-seconds", type=float, default=10.0)
parser.add_argument("--interval", type=float, default=0.2)
parser.add_argument("--stop-file")
args = parser.parse_args()

base = args.url.rstrip("/") + "/p/" + args.provider
TIMEOUT = 30.0
AFTER_STOP = 5


def connect(url):
    parts = urlsplit(url)
    if parts.scheme == "https":
        return http.client.HTTPSConnection(parts.hostname, parts.port or 443, timeout=TIMEOUT)
    return http.client.HTTPConnection(parts.hostname, parts.port or 80, timeout=TIMEOUT)


def request(method, path, body=None):
    conn = connect(args.url)
    headers = {"authorization": "Bearer " + args.key}
    if body is not None:
        headers["content-type"] = "application/json"
    try:
        conn.request(method, path, body=body, headers=headers)
        return conn, conn.getresponse()
    except Exception:
        conn.close()
        raise


result = {"failed": False, "ended": False}


def fail(message):
    if not result["failed"]:
        print("steady: " + message, file=sys.stderr, flush=True)
    result["failed"] = True


def stream():
    path = base + "/stream?seconds=" + str(args.stream_seconds)
    try:
        conn, reply = request("POST", path, b"{}")
    except Exception as error:
        fail("the stream was refused: %s" % error)
        result["ended"] = True
        return
    if reply.status != 200:
        fail("the stream was refused with %d" % reply.status)
        reply.read()
        conn.close()
        result["ended"] = True
        return
    chunks = 0
    began = False
    try:
        while True:
            line = reply.readline()
            if not line:
                break
            if not line.startswith(b"data: "):
                continue
            said = line[len(b"data: "):].strip()
            if not said.startswith(b"end"):
                if not began:
                    began = True
                    print("stream began %.3f" % time.time(), flush=True)
                chunks += 1
                if said != b"%d" % chunks:
                    fail("chunk %d of the stream was %r" % (chunks, said))
                    break
            else:
                if said != b"end %d" % chunks:
                    fail("the stream of %d chunks ended with %r" % (chunks, said))
                    break
                print("stream ended %.3f" % time.time(), flush=True)
                result["ended"] = True
                reply.read()
                conn.close()
                print("steady: stream of %d chunks arrived whole" % chunks, flush=True)
                return
    except Exception as error:
        fail("the stream was cut after %d chunks: %s" % (chunks, error))
        result["ended"] = True
        conn.close()
        return
    fail("the stream was cut after %d chunks" % chunks)
    result["ended"] = True
    conn.close()


thread = threading.Thread(target=stream, daemon=True)
thread.start()

answered = 0
started = time.monotonic()
deadline = started + args.seconds
left = None
while not result["failed"] and left != 0:
    if left is not None:
        left -= 1
    elif args.stop_file and os.path.exists(args.stop_file):
        left = AFTER_STOP - 1
    elif time.monotonic() >= deadline:
        if args.stop_file:
            fail("%s was not there after %g seconds" % (args.stop_file, args.seconds))
        break
    try:
        conn, reply = request("POST", base + "/v1/models", b'{"probe":true}')
        body = reply.read()
        status = reply.status
        conn.close()
    except Exception as error:
        fail("request %d failed: %s" % (answered + 1, error))
        break
    if status != 200:
        fail("request %d was answered %d" % (answered + 1, status))
        break
    if body != b'{"ok":true}':
        fail("request %d was answered with another body: %r" % (answered + 1, body))
        break
    answered += 1
    time.sleep(args.interval)

thread.join(timeout=args.stream_seconds + TIMEOUT)
if thread.is_alive():
    fail("the stream never ended")
elif not result["ended"]:
    fail("the stream did not report its end")

if result["failed"]:
    sys.exit(1)
print("steady: %d requests answered 200" % answered, flush=True)
