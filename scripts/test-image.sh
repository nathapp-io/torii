#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
image="torii-test:$$"
name="torii-test-$$"
provider="${name}-provider"
tmp="$(mktemp -d)"
volume="${name}-data"
network="${name}-net"
cleanup() {
    docker rm -f -v "$name" >/dev/null 2>&1 || true
    docker rm -f "$provider" >/dev/null 2>&1 || true
    docker volume rm "$volume" >/dev/null 2>&1 || true
    docker network rm "$network" >/dev/null 2>&1 || true
    docker image rm -f "$image" >/dev/null 2>&1 || true
    rm -rf "$tmp"
}
trap cleanup EXIT

openssl req -x509 -newkey rsa:2048 -nodes -keyout "$tmp/ca.key" -out "$tmp/ca.crt" \
    -days 1 -subj '/CN=Torii Image Test CA' -addext 'basicConstraints=critical,CA:TRUE' >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes -keyout "$tmp/server.key" -out "$tmp/server.csr" \
    -subj '/CN=provider' >/dev/null 2>&1
printf 'subjectAltName=DNS:provider\nextendedKeyUsage=serverAuth\n' >"$tmp/server.ext"
openssl x509 -req -in "$tmp/server.csr" -CA "$tmp/ca.crt" -CAkey "$tmp/ca.key" \
    -CAcreateserial -out "$tmp/server.crt" -days 1 -extfile "$tmp/server.ext" >/dev/null 2>&1
cat >"$tmp/https.py" <<'PY'
import http.server, ssl


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b'{"ok":true}'
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format, *args):
        pass


context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(certfile="/cert/server.crt", keyfile="/cert/server.key")
server = http.server.HTTPServer(("0.0.0.0", 8443), Handler)
server.socket = context.wrap_socket(server.socket, server_side=True)
print("provider: listening on 8443", flush=True)
server.serve_forever()
PY
cat >"$tmp/config.toml" <<'EOF'
listen = "0.0.0.0:8060"
[providers.secure]
base_url = "https://provider:8443"
wire = "opaque"
auth = "none"
EOF

docker build --quiet --build-arg TORII_COMMIT=abc123def -t "$image" .
version="$(docker run --rm "$image" --version)"
case "$version" in
    "torii "*" (abc123def)") ;;
    *) echo "the image says it is '$version'" >&2; exit 1 ;;
esac
docker network create "$network" >/dev/null
docker run -d --name "$provider" --network "$network" --network-alias provider \
    -v "$tmp:/cert:ro" -v "$tmp/https.py:/https.py:ro" python:3-alpine python /https.py >/dev/null

# The provider's own answer, asked from inside its container, so that the
# gateway is not tested against one that is not listening yet. Its certificate
# is its own, so it is not checked here.
provider_answers() {
    docker exec -i "$provider" python - <<'PY' >/dev/null 2>&1
import ssl, urllib.request
context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
context.check_hostname = False
context.verify_mode = ssl.CERT_NONE
with urllib.request.urlopen("https://127.0.0.1:8443/", context=context, timeout=2) as reply:
    assert reply.status == 200
PY
}
wait_for_provider() {
    local ready=
    for _ in $(seq 1 100); do
        if provider_answers; then ready=yes; break; fi
        sleep 0.2
    done
    [ "$ready" = yes ] || { docker logs "$provider" >&2; echo "the provider did not answer" >&2; exit 1; }
}
wait_for_provider

docker volume create "$volume" >/dev/null
start_gateway() {
    local trusted="$1"
    local args=(-e TORII_CONFIG_FILE=/config.toml)
    if [ "$trusted" = yes ]; then args+=(-v "$tmp/ca.crt:/ca.crt:ro" -e SSL_CERT_FILE=/ca.crt); fi
    docker run -d --name "$name" --network "$network" --read-only \
        -v "$tmp/config.toml:/config.toml:ro" -v "$volume:/var/lib/torii" \
        "${args[@]}" \
        -p 127.0.0.1::8060 "$image" >/dev/null
}
wait_for_health() {
    local port="" ready=
    for _ in $(seq 1 100); do
        port="$(docker port "$name" 8060/tcp 2>/dev/null | sed 's/.*://' || true)"
        if [ -n "$port" ] && [ "$(curl --silent --output /dev/null --write-out '%{http_code}' "http://127.0.0.1:$port/healthz" || true)" = 200 ]; then ready=yes; break; fi
        if [ "$(docker inspect -f '{{.State.Running}}' "$name" 2>/dev/null || true)" != true ]; then break; fi
        sleep 0.2
    done
    [ "$ready" = yes ] || { docker logs "$name" >&2; echo "health check failed" >&2; exit 1; }
    printf '%s' "$port"
}

# A certificate file that is not there stops the start and is not ignored.
docker run -d --name "$name" --read-only \
    -e TORII_CONFIG_FILE=/config.toml -e SSL_CERT_FILE=/missing.crt \
    -v "$tmp/config.toml:/config.toml:ro" -v "$volume:/var/lib/torii" "$image" >/dev/null
state=
for _ in $(seq 1 50); do
    state="$(docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' "$name")"
    case "$state" in exited*) break ;; esac
    sleep 0.2
done
refused="$(docker logs "$name" 2>&1)"
case "$state" in
    "exited 0" | [!e]*) echo "torii ran without its certificate file ($state): $refused" >&2; exit 1 ;;
esac
case "$refused" in
    *"cannot build the upstream client"*) ;;
    *) echo "torii failed for another reason: $refused" >&2; exit 1 ;;
esac
docker rm -f "$name" >/dev/null

start_gateway no
port="$(wait_for_health)"
[ "$(docker inspect -f '{{.Config.User}}' "$name")" = "65532:65532" ]
[ "$(docker inspect -f '{{.HostConfig.ReadonlyRootfs}}' "$name")" = true ]
docker inspect -f '{{range .Mounts}}{{if eq .Destination "/var/lib/torii"}}found{{end}}{{end}}' "$name" | grep -q found
docker exec "$name" torii status >/dev/null
printf 'test-secret\n' | docker exec -i "$name" torii account add secure image-test
key="$(docker exec "$name" torii key create image-test --providers secure)"

# Without the test CA, the provider request is rejected.
request_url="http://127.0.0.1:$port/p/secure/models"
status="$(curl --silent --output /dev/null --write-out '%{http_code}' -H "Authorization: Bearer $key" "$request_url" || true)"
[ "$status" = 502 ] || { docker logs "$provider" >&2; echo "untrusted provider returned HTTP $status, expected 502" >&2; exit 1; }

# Reuse the same database, key and URL with the test authority trusted.
docker rm -f "$name" >/dev/null
start_gateway yes
trusted_port="$(wait_for_health)"
trusted_url="http://127.0.0.1:$trusted_port/p/secure/models"
status="$(curl --silent --output /dev/null --write-out '%{http_code}' -H "Authorization: Bearer $key" "$trusted_url" || true)"
[ "$status" = 200 ] || { docker logs "$name" >&2; echo "trusted provider returned HTTP $status, expected 200" >&2; exit 1; }
[ "$(docker stop "$name" >/dev/null; docker wait "$name")" = 0 ]
