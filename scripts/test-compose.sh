#!/usr/bin/env bash
# Runs the Docker Compose example: starts it, sends requests, replaces the
# instances while requests run, and removes everything it made, also when it
# fails. It shortens the stop's wait, adds the fake provider and tries an image
# that never becomes ready. Needs Docker and not a Linux machine. It calls no
# real provider.
set -euo pipefail
cd "$(dirname "$0")/.."

project="torii-test-compose-$$"
export COMPOSE_PROJECT_NAME=$project
image="torii-compose-test:$$"
next_image="torii-compose-test-next:$$"
broken_image="torii-compose-test-broken:$$"
provider="torii-test-compose-provider-$$"
work="$(mktemp -d)"
example="$work/compose"
steady_pid=

fail() {
    echo "test-compose: $*" >&2
    exit 1
}

compose() {
    docker compose --project-directory "$example" -f "$example/compose.yaml" "$@"
}

cleanup() {
    if [ -n "$steady_pid" ]; then
        kill "$steady_pid" 2>/dev/null || true
    fi
    docker rm -f -v "$provider" >/dev/null 2>&1 || true
    if [ -f "$example/compose.yaml" ]; then
        compose down -v --remove-orphans --timeout 10 >/dev/null 2>&1 || true
    fi
    docker image rm -f "$image" "$next_image" "$broken_image" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

# Waits at most secs for a command of the host to succeed.
wait_for() {
    local secs=$1
    shift
    local deadline=$(($(date +%s) + secs))
    while ! "$@" >/dev/null 2>&1; do
        if [ "$(date +%s)" -ge "$deadline" ]; then
            return 1
        fi
        sleep 0.2
    done
}

# Whether the instance answers /readyz with 200, asked from the proxy's
# container, where the instances' names resolve and their ports are not
# published on the host.
ready() {
    local line
    line=$(compose exec -T proxy bash -c '
        exec 3<>/dev/tcp/$1/8060 || exit 1
        printf "GET /readyz HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n\r\n" "$1" >&3
        IFS= read -r -t 2 line <&3 || exit 1
        printf "%s\n" "$line"
    ' ready "$1" 2>/dev/null) || return 1
    case "$line" in
    *" 200 "*) return 0 ;;
    esac
    return 1
}

wait_ready() {
    local deadline=$(($(date +%s) + $2))
    until ready "$1"; do
        if [ "$(date +%s)" -ge "$deadline" ]; then
            return 1
        fi
        sleep 0.2
    done
}

# The image a variable of the example's .env holds.
env_image() {
    sed -n "s/^$1=//p" "$example/.env" | tail -n 1
}

# The image a container of a service was made from.
container_image() {
    local id
    id=$(compose ps -q "$1") || return 1
    [ -n "$id" ] || return 1
    docker inspect -f '{{.Config.Image}}' "$id"
}

# The status one request to an instance got, sent from the provider's
# container, where the instances' names resolve. A request that could not be
# made is 0.
status() {
    local host=$1 method=$2 path=$3 key=$4 session=${5:-}
    docker exec -i "$provider" python3 - "$host" "$method" "$path" "$key" "$session" <<'PY'
import http.client, sys
host, method, path, key, session = sys.argv[1:6]
conn = http.client.HTTPConnection(host, 8060, timeout=60)
headers = {"authorization": "Bearer " + key}
if session:
    headers["x-session-id"] = session
body = None
if method == "POST":
    body = b"{}"
    headers["content-type"] = "application/json"
try:
    conn.request(method, path, body=body, headers=headers)
    reply = conn.getresponse()
    reply.read()
    print(reply.status)
except Exception as error:
    print("status: %s" % error, file=sys.stderr)
    print(0)
finally:
    conn.close()
PY
}

# Asks the database of the example one question, as one number or word.
sql() {
    compose exec -T db psql -U torii -d torii -tA -c "$1"
}

count() {
    sql "$1" | tr -d '[:space:]'
}

# The fake provider's log lines for one path, in order.
provider_log() {
    docker logs "$provider" 2>&1 | grep -F "fake: POST $1 " || true
}

# How many requests the fake provider got for one path.
provider_requests() {
    provider_log "$1" | wc -l | tr -d '[:space:]'
}

# The log line of the last such request.
provider_last() {
    provider_log "$1" | tail -n 1
}

for file in compose.yaml example.env config/torii.toml haproxy.cfg replace.sh; do
    [ -f "deploy/compose/$file" ] || fail "deploy/compose/$file is missing"
done

echo "test-compose: building the image"
docker build --quiet -t "$image" . >/dev/null || fail "cannot build the image"
docker tag "$image" "$next_image"
# An image that starts, never answers /readyz, and still ends promptly when
# the platform stops it.
cat > "$work/broken.Dockerfile" <<'DOCKER'
FROM alpine:3.22
CMD ["sh", "-c", "trap 'exit 0' TERM INT; while :; do sleep 1; done"]
DOCKER
docker build --quiet -t "$broken_image" - < "$work/broken.Dockerfile" >/dev/null ||
    fail "cannot build the broken image"

# The example, copied so that the test can shorten the waits and add the fake
# providers without touching the files of the repository.
mkdir -p "$example/config"
# The example publishes the proxy and the UI on fixed host ports. The test
# binds them on free ports of the loopback address instead, so that it runs
# beside a gateway of the machine.
sed -e 's|"127\.0\.0\.1:8060:8060"|"127.0.0.1::8060"|' \
    -e 's|"127\.0\.0\.1:8061:8061"|"127.0.0.1::8061"|' \
    deploy/compose/compose.yaml > "$example/compose.yaml"
cp deploy/compose/haproxy.cfg deploy/compose/replace.sh "$example/"
sed -e "s|^TORII_A_IMAGE=.*|TORII_A_IMAGE=$image|" \
    -e "s|^TORII_B_IMAGE=.*|TORII_B_IMAGE=$image|" deploy/compose/example.env > "$example/.env"
grep -q '^TORII_A_IMAGE=' "$example/.env" || fail "example.env does not name TORII_A_IMAGE"
grep -q '^TORII_B_IMAGE=' "$example/.env" || fail "example.env does not name TORII_B_IMAGE"
sed -e 's|^wait_secs = .*|wait_secs = 2|' deploy/compose/config/torii.toml > "$example/config/torii.toml"
printf '\n[providers.fake]\nbase_url = "http://10.87.0.14:8800/fake"\nallow_insecure_http = true\n' \
    >> "$example/config/torii.toml"
printf '\n[providers.switch]\nbase_url = "http://10.87.0.14:8800/switch"\nallow_insecure_http = true\n' \
    >> "$example/config/torii.toml"

# The master key and the database address are files of the host, mounted
# read-only. User 65532 owns the master key and only it may read it; a
# short-lived container sets the owner, so that the test needs no root on the
# host.
(umask 077; docker run --rm "$image" master-key new > "$example/master.key")
printf '%s\n' 'postgres://torii@db:5432/torii?sslmode=disable' > "$example/database-url"
chmod 0400 "$example/master.key" "$example/database-url"
docker run --rm -v "$example:/keys" --entrypoint sh postgres:17-alpine -c \
    'chown 65532:65532 /keys/master.key /keys/database-url 2>/dev/null || true'

# The fake provider, on the network of the example at the address its config
# names.
mkdir -p "$work/provider"
cat > "$work/provider/provider.py" <<'PY'
"""The fake provider of the compose example test: it needs no key and calls
nothing. It logs which account each request was sent with, and answers 429 for
the first account of the provider named switch."""
import sys
from urllib.parse import urlsplit

sys.path.insert(0, "/examples")
import provider

BODY = b'{"ok":true}'
ACCOUNTS = {"sk-one": "one", "sk-two": "two"}


class Handler(provider.Handler):
    def answer(self):
        url = urlsplit(self.path)
        secret = self.headers.get("authorization") or ""
        if secret.startswith("Bearer "):
            secret = secret[len("Bearer "):]
        account = ACCOUNTS.get(secret, "other")
        print("fake: %s %s account %s" % (self.command, url.path, account), flush=True)
        if url.path.startswith("/switch/") and account == "one":
            body = b'{"error":{"type":"rate_limit"}}'
            self.reply(429, body)
            return
        if url.path == "/fake/stream":
            self.stream(url.query)
            return
        self.reply(200, BODY)

    def reply(self, status, body):
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


server = provider.ThreadingHTTPServer(("0.0.0.0", 8800), Handler)
server.daemon_threads = True
print("fake provider: listening on 8800", flush=True)
server.serve_forever()
PY

echo "test-compose: starting the example"
compose up -d || fail "docker compose up failed"

network="${project}_example"
docker run -d --name "$provider" --network "$network" --ip 10.87.0.14 \
    -v "$work/provider:/app:ro" -v "$PWD/scripts/examples/provider.py:/examples/provider.py:ro" \
    python:3-alpine python3 -u /app/provider.py >/dev/null ||
    fail "cannot start the fake provider"
wait_for 30 docker exec "$provider" python3 -c \
    'import socket; socket.create_connection(("127.0.0.1", 8800), 2).close()' ||
    fail "the fake provider did not start"

proxy_port=$(compose port proxy 8060 | sed 's/.*://') ||
    fail "the proxy's port is not published"
ui_port=$(compose port torii-a 8061 | sed 's/.*://') ||
    fail "the web UI's port is not published"
[ -n "$proxy_port" ] && [ -n "$ui_port" ] || fail "the published ports were not reported"
proxy_url="http://127.0.0.1:$proxy_port"
wait_ready torii-a 60 || fail "torii-a did not become ready"
wait_ready torii-b 60 || fail "torii-b did not become ready"
wait_for 60 curl -fsS -o /dev/null "$proxy_url/readyz" ||
    fail "the proxy did not answer"

printf 'sk-steady\n' | compose exec -T torii-a torii account add fake steady >/dev/null ||
    fail "cannot add the account of the fake provider"
printf 'sk-one\n' | compose exec -T torii-a torii account add switch one >/dev/null ||
    fail "cannot add the first account of the switch provider"
printf 'sk-two\n' | compose exec -T torii-a torii account add switch two >/dev/null ||
    fail "cannot add the second account of the switch provider"

# --- AC-2: a key made through instance a is accepted by both instances -----

key=$(compose exec -T torii-a torii key create caller) || fail "cannot create a gateway key"
[ -n "$key" ] || fail "torii key create printed no key"
for host in torii-a torii-b; do
    code=$(status "$host" POST /p/fake/v1/models "$key")
    [ "$code" = 200 ] || fail "the key was answered $code by $host"
done
echo "test-compose: both instances accepted the key"

# --- the proxy's log has the request, but not what a caller put in its query

curl --silent --output /dev/null "$proxy_url/p/fake/v1/models?key=in-the-query" || true
proxy_logged() {
    compose logs --no-log-prefix proxy 2>/dev/null | grep -q ' 40[01] .* GET$'
}
wait_for 10 proxy_logged || fail "the proxy did not log the refused request"
logged=$(compose logs proxy 2>&1) || fail "cannot read the proxy's log"
case "$logged" in
*in-the-query* | */v1/models*) fail "the proxy logged the path or the query of a request" ;;
esac
echo "test-compose: the proxy logged a request without its path and query"

# --- a config file replaced by a new one, as an editor does, is taken over --

sed 's|10\.87\.0\.14:8800/switch|10.87.0.14:8800/fake|' "$example/config/torii.toml" \
    > "$example/config/torii.toml.new"
cp "$example/config/torii.toml" "$work/torii.toml.before"
mv "$example/config/torii.toml.new" "$example/config/torii.toml"
for service in torii-a torii-b; do
    said=$(compose exec -T "$service" torii reload) || fail "torii reload failed in $service"
    case "$said" in
    *"switch (base_url)"*) ;;
    *) fail "$service did not take the replaced config file over: $said" ;;
    esac
done
cp "$work/torii.toml.before" "$example/config/torii.toml.new"
mv "$example/config/torii.toml.new" "$example/config/torii.toml"
for service in torii-a torii-b; do
    compose exec -T "$service" torii reload >/dev/null || fail "torii reload failed in $service"
done
echo "test-compose: torii reload took over a config file that was replaced"

# --- AC-8: the web UI of torii-a answers on its published port -------------

ui_login() {
    [ "$(curl --silent --output /dev/null --write-out '%{http_code}' \
        "http://127.0.0.1:$ui_port/login" || true)" = 200 ]
}
wait_for 20 ui_login ||
    fail "the web UI did not answer GET /login on its published port with 200"
echo "test-compose: the web UI answered /login on the host"

# --- AC-6: a limit is shared by the two instances --------------------------

limited=$(compose exec -T torii-a torii key create limited --limit day:requests=2) ||
    fail "cannot create a limited key"
[ -n "$limited" ] || fail "torii key create printed no limited key"
for i in 1 2; do
    code=$(status torii-a POST /p/fake/v1/limited "$limited")
    [ "$code" = 200 ] || fail "request $i through torii-a with the limited key was answered $code"
done
stored() {
    [ "$(count "SELECT count(*) FROM ledger WHERE key_id = (SELECT id FROM gateway_keys WHERE label = 'limited')")" -ge 2 ]
}
wait_for 30 stored || fail "the usage of the two requests was not stored"
code=$(status torii-b POST /p/fake/v1/limited "$limited")
[ "$code" = 429 ] || fail "the third request, through torii-b, was answered $code, not 429"
[ "$(provider_requests /fake/v1/limited)" = 2 ] ||
    fail "the fake provider got $(provider_requests /fake/v1/limited) requests, not 2"
echo "test-compose: torii-b refused the limited key with 429 after torii-a's two requests"

# --- AC-7: a conversation moved to the second account by one instance ------

before=$(provider_requests /switch/v1/messages)
code=$(status torii-a POST /p/switch/v1/messages "$key" conversation-one)
[ "$code" = 200 ] || fail "the conversation through torii-a was answered $code"
[ "$(provider_requests /switch/v1/messages)" = $((before + 2)) ] ||
    fail "the 429 did not move the conversation to the second account"
provider_last /switch/v1/messages | grep -q ' account two$' ||
    fail "the second account did not answer the conversation"
conversation_stored() {
    [ "$(count "SELECT count(*) FROM sessions WHERE provider = 'switch'")" -ge 1 ]
}
wait_for 30 conversation_stored || fail "the conversation was not stored"
before=$(provider_requests /switch/v1/messages)
code=$(status torii-b POST /p/switch/v1/messages "$key" conversation-one)
[ "$code" = 200 ] || fail "the conversation through torii-b was answered $code"
[ "$(provider_requests /switch/v1/messages)" = $((before + 1)) ] ||
    fail "torii-b did not send the conversation to one account only"
provider_last /switch/v1/messages | grep -q ' account two$' ||
    fail "torii-b did not send the conversation to the second account"
echo "test-compose: torii-b sent the conversation to the second account"

# --- AC-3 and AC-4: replace both instances while steady requests and one
# stream run ----------------------------------------------------------------

# The proxy takes an instance in only after two health checks, so wait until
# both are in before one is replaced.
log_count() {
    local id
    id=$(compose ps -q "$1") || return 1
    docker logs "$id" 2>&1 | grep -c 'proxy::record: request' || true
}
both_routed() {
    local before_a before_b
    before_a=$(log_count torii-a)
    before_b=$(log_count torii-b)
    for _ in 1 2; do
        curl --silent --output /dev/null -H "Authorization: Bearer $key" \
            "$proxy_url/p/fake/v1/models" || return 1
    done
    [ "$(log_count torii-a)" -gt "$before_a" ] && [ "$(log_count torii-b)" -gt "$before_b" ]
}
wait_for 60 both_routed || fail "the proxy did not take both instances in"

log="$work/steady.log"
python3 scripts/examples/steady.py --url "$proxy_url" --key "$key" \
    --provider fake --seconds 300 --stream-seconds 15 --stop-file "$work/replaced" > "$log" 2>&1 &
steady_pid=$!
stream_began() {
    grep -q '^stream began ' "$log"
}
wait_for 15 stream_began || {
    cat "$log" >&2
    fail "the long stream did not begin"
}
kill -0 "$steady_pid" 2>/dev/null || {
    cat "$log" >&2
    fail "steady.py stopped before the replacement began"
}
begin=$(python3 -c 'import time; print("%.3f" % time.time())')
replace_rc=0
READY_SECS=30 SETTLE_SECS=3 "$example/replace.sh" "$next_image" \
    > "$work/replace.log" 2> "$work/replace.err" || replace_rc=$?
touch "$work/replaced"
steady_rc=0
wait "$steady_pid" || steady_rc=$?
steady_pid=
[ "$replace_rc" = 0 ] || {
    cat "$work/replace.err" >&2
    fail "replace.sh exited $replace_rc while requests ran"
}
grep -F -q "a: ready on $next_image" "$work/replace.log" ||
    fail "replace.sh did not print that a is ready on the new image"
grep -F -q "b: ready on $next_image" "$work/replace.log" ||
    fail "replace.sh did not print that b is ready on the new image"
[ "$(env_image TORII_A_IMAGE)" = "$next_image" ] ||
    fail "TORII_A_IMAGE in .env is not the new image"
[ "$(env_image TORII_B_IMAGE)" = "$next_image" ] ||
    fail "TORII_B_IMAGE in .env is not the new image"
for service in torii-a torii-b; do
    now_image=$(container_image "$service") || fail "$service has no container"
    [ "$now_image" = "$next_image" ] || fail "$service runs $now_image, not the new image"
done
[ "$steady_rc" = 0 ] || {
    cat "$log" >&2
    fail "steady.py saw a request refused or a stream cut"
}
grep -q 'requests answered 200' "$log" || {
    cat "$log" >&2
    fail "steady.py sent no steady requests"
}
grep -q 'stream of .* chunks arrived whole' "$log" || {
    cat "$log" >&2
    fail "the long stream did not arrive whole"
}
awk -v began="$(awk '/^stream began / { print $3; exit }' "$log")" \
    -v before="$begin" 'BEGIN { exit !(began + 0 < before + 0) }' ||
    fail "the long stream did not begin before the replacement"
echo "test-compose: requests stayed 200 and the stream arrived whole over the replacement"

# --- AC-5: an image that never becomes ready is put back -------------------

old_a=$(env_image TORII_A_IMAGE)
old_b=$(env_image TORII_B_IMAGE)
old_id=$(docker inspect -f '{{.Image}}' "$(compose ps -q torii-a)")
broken_rc=0
READY_SECS=5 SETTLE_SECS=2 "$example/replace.sh" "$broken_image" \
    > "$work/broken.log" 2> "$work/broken.err" || broken_rc=$?
[ "$broken_rc" = 1 ] || {
    cat "$work/broken.err" >&2
    fail "replace.sh with an image that never becomes ready exited $broken_rc, not 1"
}
[ "$(env_image TORII_A_IMAGE)" = "$old_a" ] ||
    fail "TORII_A_IMAGE in .env is not back on the old image"
[ "$(env_image TORII_B_IMAGE)" = "$old_b" ] ||
    fail "TORII_B_IMAGE in .env is not the image b had"
now_image=$(container_image torii-a) || fail "torii-a has no container"
[ "$now_image" = "$old_a" ] || fail "torii-a runs $now_image, not the old image again"
[ "$(docker inspect -f '{{.Image}}' "$(compose ps -q torii-a)")" = "$old_id" ] ||
    fail "torii-a did not return to its original image ID"
grep -F -q "back on $old_a" "$work/broken.err" ||
    fail "replace.sh did not say which image it went back to"
wait_ready torii-a 30 || fail "torii-a is not ready again after the broken image"
echo "test-compose: the broken image was put back, and torii-a is ready again"

# Move the tag behind both running containers. Neither may be recreated.
before_a=$(compose ps -q torii-a)
before_b=$(compose ps -q torii-b)
docker tag "$broken_image" "$next_image"
if READY_SECS=5 SETTLE_SECS=0 "$example/replace.sh" "$image" > "$work/drift.log" 2>&1; then
    fail "replace.sh accepted a moved tag"
fi
grep -q 'image drift' "$work/drift.log" || fail "replace.sh did not report the moved tag"
[ "$(compose ps -q torii-a)" = "$before_a" ] && [ "$(compose ps -q torii-b)" = "$before_b" ] ||
    fail "replace.sh recreated a container despite a moved tag"
[ "$(env_image TORII_A_IMAGE)" = "$old_a" ] && [ "$(env_image TORII_B_IMAGE)" = "$old_b" ] ||
    fail "replace.sh changed .env despite a moved tag"
echo "test-compose: a moved tag stopped the replacement before either container changed"

echo "test-compose: all checks passed"
