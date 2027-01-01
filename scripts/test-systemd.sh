#!/usr/bin/env bash
# Runs the plain Linux example in one privileged container with systemd as its
# first process. It builds torii for Linux, installs the example as README.md
# describes, and checks that requests keep being answered 200 while the
# instances are replaced, that a stream longer than a replacement arrives
# whole, that a killed instance comes back on its version, and that bad keys
# are slowed per caller address behind the proxy. Needs Docker, and not a
# Linux machine. It calls no real provider.
set -euo pipefail
cd "$(dirname "$0")/.."

name="torii-test-systemd-$$"
build="torii-test-systemd-build-$$"
tmp="$(mktemp -d)"

cleanup() {
    docker rm -f -v "$name" "$build" >/dev/null 2>&1 || true
    rm -rf "$tmp"
}
trap cleanup EXIT

diag() {
    for unit in torii@a torii@b haproxy; do
        echo "--- $unit" >&2
        docker exec "$name" journalctl -u "$unit" -n 25 --no-pager >&2 2>/dev/null || true
    done
}

fail() {
    echo "test-systemd: $*" >&2
    diag
    exit 1
}

# Waits at most secs for a command of the host to succeed.
wait_for() {
    local secs=$1
    shift
    local deadline=$(($(date +%s) + secs))
    while ! "$@" >/dev/null 2>&1; do
        [ "$(date +%s)" -lt "$deadline" ] || return 1
        sleep 0.2
    done
}

# The container's clock, shared by replace.sh and steady.py.
now() {
    docker exec "$name" date +%s.%N
}

# The example, installed as README.md describes, with the waits shortened:
# the stop's wait is 2 s (longer than the proxy's 1 s health check) and a
# provider that is the fake one is added to the example's config.
example_tree() {
    local listen=$1
    sed -e "s|^listen = .*|listen = \"$listen\"|" \
        -e 's|^wait_secs = .*|wait_secs = 2|' deploy/systemd/torii.toml
    printf '\n[providers.fake]\nbase_url = "http://127.0.0.1:8800"\n'
}

# --- build torii for Linux and install systemd in the run container --------

echo "test-systemd: starting the container and building torii"
# binfmt_misc is one table for every container on the machine. systemd replaces
# it when it starts, which takes away the emulator that Docker registered for
# images of another architecture, until Docker restarts. So mask what does that.
docker run -d --name "$name" --privileged -u 0 \
    -e DEBIAN_FRONTEND=noninteractive haproxy:3.2 \
    bash -c 'apt-get update -qq && apt-get install -y -qq systemd systemd-sysv python3 curl postgresql >/dev/null 2>&1 && ln -s /dev/null /etc/systemd/system/systemd-binfmt.service && ln -s /dev/null /etc/systemd/system/proc-sys-fs-binfmt_misc.automount && exec /sbin/init' \
    >/dev/null

docker run -d --name "$build" rust:1-bookworm sleep 100000 >/dev/null
docker exec "$build" mkdir -p /work
docker cp Cargo.toml "$build":/work/Cargo.toml
docker cp Cargo.lock "$build":/work/Cargo.lock
docker cp build.rs "$build":/work/build.rs
docker cp src "$build":/work/src
if ! docker exec "$build" sh -c 'cd /work && cargo build --release --locked' > "$tmp/build.log" 2>&1; then
    cat "$tmp/build.log" >&2
    fail "cargo build failed"
fi
docker cp "$build":/work/target/release/torii "$tmp/torii"

started=
for _ in $(seq 1 240); do
    state=$(docker exec "$name" systemctl is-system-running 2>/dev/null || true)
    case "$state" in
    running | degraded)
        started=yes
        break
        ;;
    esac
    if [ "$(docker inspect -f '{{.State.Running}}' "$name" 2>/dev/null || true)" != true ]; then
        docker logs "$name" >&2 2>&1 || true
        fail "the container stopped before systemd ran"
    fi
    sleep 0.5
done
[ -n "$started" ] || fail "systemd did not start"

# --- install the example inside the container ------------------------------

docker exec "$name" install -d -m 755 /etc/torii /etc/haproxy /opt/torii /opt/example
docker cp "$tmp/torii" "$name":/usr/local/bin/torii
docker cp deploy/systemd/replace.sh "$name":/opt/torii/replace.sh
docker cp deploy/systemd/torii@.service "$name":/etc/systemd/system/torii@.service
docker cp deploy/systemd/haproxy.cfg "$name":/etc/haproxy/haproxy.cfg
docker cp scripts/examples/provider.py "$name":/opt/example/provider.py
docker cp scripts/examples/steady.py "$name":/opt/example/steady.py
example_tree 127.0.0.1:8071 > "$tmp/a.toml"
# A command that resolves a name and writes a file, as one that sends may do.
cat >> "$tmp/a.toml" <<'EOF'
[alerts]
command = ["/bin/sh", "-c", "getent ahosts localhost > /var/lib/torii-a/told && cat >> /var/lib/torii-a/told"]
EOF
example_tree 127.0.0.1:8072 > "$tmp/b.toml"
docker cp "$tmp/a.toml" "$name":/etc/torii/a.toml
docker cp "$tmp/b.toml" "$name":/etc/torii/b.toml

# The base image brings haproxy 3.2 but no unit for it; the example expects
# the one a distribution package installs.
cat > "$tmp/haproxy.service" <<'EOF'
[Unit]
Description=HAProxy, the proxy of the torii example test
After=network-online.target
Wants=network-online.target

[Service]
RuntimeDirectory=haproxy
ExecStart=/usr/local/sbin/haproxy -Ws -f /etc/haproxy/haproxy.cfg -p /run/haproxy/haproxy.pid
ExecReload=/bin/kill -USR2 $MAINPID
Restart=always

[Install]
WantedBy=multi-user.target
EOF
docker cp "$tmp/haproxy.service" "$name":/etc/systemd/system/haproxy.service

cat > "$tmp/broken-torii" <<'EOF'
#!/bin/sh
# A version that starts but never listens on the caller port.
exec sleep 86400
EOF
docker cp "$tmp/broken-torii" "$name":/opt/torii/broken-torii

docker exec -i "$name" bash -s <<'SH'
set -euo pipefail
chmod 755 /usr/local/bin/torii /opt/torii/replace.sh /opt/torii/broken-torii
useradd --system --no-create-home --shell /usr/sbin/nologin torii
install -d -m 755 /etc/torii /opt/torii/versions /opt/torii/versions/0.1.0 \
    /opt/torii/versions/0.2.0 /opt/torii/versions/broken /opt/example
cp /usr/local/bin/torii /opt/torii/versions/0.1.0/torii
cp /usr/local/bin/torii /opt/torii/versions/0.2.0/torii
mv /opt/torii/broken-torii /opt/torii/versions/broken/torii
ln -sfn versions/0.1.0 /opt/torii/a
ln -sfn versions/0.1.0 /opt/torii/b
chmod 644 /etc/torii/a.toml /etc/torii/b.toml

# The master key and the database address come from files, never the config.
/usr/local/bin/torii master-key new > /etc/torii/master.key 2>/dev/null
printf 'postgres://torii:torii-test@127.0.0.1:5432/torii\n' > /etc/torii/database-url
chown root:torii /etc/torii/master.key /etc/torii/database-url
chmod 640 /etc/torii/master.key /etc/torii/database-url

systemctl enable --now postgresql >/dev/null 2>&1
SH

wait_for 60 docker exec "$name" pg_isready -q -h 127.0.0.1 || fail "PostgreSQL did not start"
docker exec -i "$name" su postgres -c "psql -q" <<'SQL'
CREATE ROLE torii LOGIN PASSWORD 'torii-test';
CREATE DATABASE torii OWNER torii;
SQL

docker exec "$name" systemctl daemon-reload
if ! docker exec "$name" systemctl enable --now torii@a torii@b haproxy >/dev/null 2>&1; then
    fail "the units did not start"
fi

# The fake provider of every example test.
docker exec -d "$name" python3 -u /opt/example/provider.py 8800
wait_for 20 docker exec "$name" curl -fsS -o /dev/null http://127.0.0.1:8800/ ||
    fail "the fake provider did not start"

wait_for 60 docker exec "$name" curl -fsS -o /dev/null http://127.0.0.1:8071/readyz ||
    fail "instance a did not become ready"
wait_for 60 docker exec "$name" curl -fsS -o /dev/null http://127.0.0.1:8072/readyz ||
    fail "instance b did not become ready"
wait_for 60 docker exec "$name" curl -fsS -o /dev/null http://127.0.0.1:8060/readyz ||
    fail "the proxy did not answer"


key=$(docker exec "$name" env TORII_HOME=/var/lib/torii-a /usr/local/bin/torii \
    key create steady --providers fake 2>/dev/null) || fail "cannot create a gateway key"
[ -n "$key" ] || fail "key create printed no key"
printf 'sk-fake\n' | docker exec -i "$name" env TORII_HOME=/var/lib/torii-a \
    /usr/local/bin/torii account add fake one >/dev/null 2>&1 ||
    fail "cannot add an account"

# Sends two requests through the proxy and says whether both instances logged
# one since the time given: the proxy only routes to an instance it has taken
# in, which takes two health check successes one second apart.
both_routed() {
    local since=$1
    local unit requests
    for _ in 1 2; do
        docker exec "$name" curl -fsS -o /dev/null -H "Authorization: Bearer $key" \
            http://127.0.0.1:8060/p/fake/v1/models || return 1
    done
    for unit in torii@a torii@b; do
        requests=$(docker exec "$name" journalctl -u "$unit" --since "@$since" --no-pager 2>/dev/null || true)
        case "$requests" in
        *"proxy::record: request"*) ;;
        *) return 1 ;;
        esac
    done
}

# Both instances must be in the proxy before one of them is stopped.
since=$(docker exec "$name" date +%s)
wait_for 60 both_routed "$since" || fail "the proxy did not take both instances in"

# steady.py's log of one run; it starts in the background and runs until the
# steady requests are done and its stream has ended.
steady_pid=
start_steady() {
    local log=$1
    local seconds=$2
    local stream_seconds=$3
    docker exec "$name" rm -f /tmp/replaced
    docker exec "$name" python3 -u /opt/example/steady.py \
        --url http://127.0.0.1:8060 --key "$key" --provider fake \
        --seconds "$seconds" --stream-seconds "$stream_seconds" \
        --stop-file /tmp/replaced > "$log" 2>&1 &
    steady_pid=$!
}

# --- the unit is locked down, and what torii does in it still works -------

docker exec "$name" systemd-analyze security --no-pager --threshold=20 torii@a > "$tmp/security" 2>&1 || {
    cat "$tmp/security" >&2
    fail "systemd-analyze finds the unit open to more than it needs"
}
docker exec "$name" env TORII_HOME=/var/lib/torii-a /usr/local/bin/torii alerts test >/dev/null ||
    fail "the alert command does not run inside the unit"
docker exec "$name" grep -q '127.0.0.1' /var/lib/torii-a/told ||
    fail "the alert command could not resolve a name"
docker exec "$name" grep -q '{' /var/lib/torii-a/told || fail "the alert command was given no alert"
docker exec "$name" sh -c \
    'printf "\n[providers.later]\nbase_url = \"http://127.0.0.1:8800\"\n" >> /etc/torii/a.toml'
# Kept first: `grep -q` stops reading at its match, and a command that has more to
# say then fails.
said=$(docker exec "$name" env TORII_HOME=/var/lib/torii-a /usr/local/bin/torii reload 2>&1) ||
    fail "a reload inside the unit failed: $said"
grep -q '^added: later$' <<< "$said" ||
    fail "a reload inside the unit did not take the new provider: $said"
echo "test-systemd: the unit is locked down, and alerts and a reload work in it"

# --- replace both instances while requests and a long stream run -----------

log=$tmp/steady-1.log
start_steady "$log" 300 15
wait_for 15 grep -q '^stream began ' "$log" || fail "the long stream did not begin"
kill -0 "$steady_pid" 2>/dev/null || {
    cat "$log" >&2
    fail "steady.py stopped before the replacement began"
}

t_before=$(now)
replace_rc=0
# Every line of stdout is stamped, so the replacement of one instance can be
# timed against the stream.
docker exec "$name" bash -c '
    set -o pipefail
    /opt/torii/replace.sh "$1" | while IFS= read -r line; do
        printf "%s %s\n" "$(date +%s.%N)" "$line"
    done
' _ 0.2.0 > "$tmp/replace-1.log" 2> "$tmp/replace-1.err" || replace_rc=$?
docker exec "$name" touch /tmp/replaced
steady_rc=0
wait "$steady_pid" || steady_rc=$?
steady_pid=

[ "$replace_rc" = 0 ] || {
    cat "$tmp/replace-1.err" >&2
    fail "replace.sh exited $replace_rc while requests ran"
}
grep -q 'a: ready on 0.2.0' "$tmp/replace-1.log" || fail "replace.sh did not replace a"
grep -q 'b: ready on 0.2.0' "$tmp/replace-1.log" || fail "replace.sh did not replace b"
[ "$(docker exec "$name" readlink /opt/torii/a)" = versions/0.2.0 ] || fail "link a is not on versions/0.2.0"
[ "$(docker exec "$name" readlink /opt/torii/b)" = versions/0.2.0 ] || fail "link b is not on versions/0.2.0"
[ "$steady_rc" = 0 ] || {
    cat "$log" >&2
    fail "steady.py saw a request refused or a stream cut"
}
grep -q 'requests answered 200' "$log" || {
    cat "$log" >&2
    fail "steady.py sent no steady requests"
}

# The stream began before the replacement and was longer than the replacement
# of one of the two instances, and it arrived whole.
stream_begin=$(awk '/^stream began / { print $3; exit }' "$log")
stream_end=$(awk '/^stream ended / { print $3; exit }' "$log")
[ -n "$stream_begin" ] && [ -n "$stream_end" ] || {
    cat "$log" >&2
    fail "the long stream did not finish"
}
grep -q 'stream of .* chunks arrived whole' "$log" || {
    cat "$log" >&2
    fail "the long stream did not arrive whole"
}
awk -v a="$stream_begin" -v b="$t_before" 'BEGIN { exit !(a + 0 < b + 0) }' ||
    fail "the long stream did not begin before the replacement"
t_a=$(awk '$2 == "a:" && $3 == "ready" { print $1; exit }' "$tmp/replace-1.log")
t_b=$(awk '$2 == "b:" && $3 == "ready" { print $1; exit }' "$tmp/replace-1.log")
one=$(awk -v t0="$t_before" -v ta="$t_a" -v tb="$t_b" \
    'BEGIN { da = ta - t0; db = tb - ta; print (da < db ? da : db) }')
stream=$(awk -v s="$stream_begin" -v e="$stream_end" 'BEGIN { print e - s }')
awk -v s="$stream" -v o="$one" 'BEGIN { exit !(s + 0 > o + 0) }' ||
    fail "the long stream lasted ${stream}s, not longer than the replacement of one instance (${one}s)"
echo "test-systemd: requests stayed 200 and the stream arrived whole over the replacement"

# --- an instance whose process is killed comes back on its version ---------

old_pid=$(docker exec "$name" systemctl show -p MainPID --value torii@b)
case "$old_pid" in
'' | 0) fail "torii@b has no process to kill" ;;
esac
docker exec "$name" sh -c "kill -9 $old_pid"
new_pid=0
for _ in $(seq 1 100); do
    new_pid=$(docker exec "$name" systemctl show -p MainPID --value torii@b 2>/dev/null || echo 0)
    if [ "$new_pid" != 0 ] && [ "$new_pid" != "$old_pid" ]; then break; fi
    sleep 0.2
done
[ "$new_pid" != 0 ] && [ "$new_pid" != "$old_pid" ] ||
    fail "torii@b was not started again after its process was killed"
# Until it has set the unit up, the process is still systemd's own.
exe=
for _ in $(seq 1 50); do
    exe=$(docker exec "$name" readlink "/proc/$new_pid/exe" 2>/dev/null || true)
    [ "$exe" = /opt/torii/versions/0.2.0/torii ] && break
    sleep 0.2
done
[ "$exe" = /opt/torii/versions/0.2.0/torii ] ||
    fail "torii@b came back as ${exe:-nothing}, not on the version it was on"
wait_for 30 docker exec "$name" curl -fsS -o /dev/null http://127.0.0.1:8072/readyz ||
    fail "torii@b is not ready again after being killed"
# The proxy needs its two successes before the next check stops a, or there
# would be a moment with neither instance in.
since=$(docker exec "$name" date +%s)
wait_for 30 both_routed "$since" ||
    fail "the proxy did not take the restarted instance in again"
echo "test-systemd: the killed instance came back on versions/0.2.0"

# --- a version that never becomes ready leaves every request answered ------

log=$tmp/steady-2.log
start_steady "$log" 300 3
wait_for 15 grep -q '^stream began ' "$log" || fail "the second stream did not begin"
broken_rc=0
docker exec "$name" env READY_SECS=5 SETTLE_SECS=1 /opt/torii/replace.sh broken \
    > "$tmp/replace-2.log" 2> "$tmp/replace-2.err" || broken_rc=$?
docker exec "$name" touch /tmp/replaced
steady_rc=0
wait "$steady_pid" || steady_rc=$?
steady_pid=
[ "$broken_rc" = 1 ] || fail "replace.sh with a broken version exited $broken_rc, not 1"
[ "$steady_rc" = 0 ] || {
    cat "$log" >&2
    fail "requests were refused while the broken version was tried"
}
[ "$(docker exec "$name" readlink /opt/torii/a)" = versions/0.2.0 ] ||
    fail "the link of a is not back on versions/0.2.0"
[ "$(docker exec "$name" readlink /opt/torii/b)" = versions/0.2.0 ] ||
    fail "the link of b is not back on versions/0.2.0"
wait_for 30 docker exec "$name" curl -fsS -o /dev/null http://127.0.0.1:8071/readyz ||
    fail "a is not ready again after the broken version"
wait_for 30 docker exec "$name" curl -fsS -o /dev/null http://127.0.0.1:8072/readyz ||
    fail "b is not ready after the broken version"
echo "test-systemd: the broken version was put back, and every request stayed 200"

# --- bad keys are slowed for one caller address, not for another -----------

bad=torii_definitely_not_a_key
route=http://127.0.0.1:8060/p/fake/v1/models
# One refusal through the proxy from the caller address given, printed as
# "<status> <seconds>".
bad_call() {
    docker exec "$name" curl --silent --output /dev/null \
        --write-out '%{http_code} %{time_total}' \
        --interface "$1" -H "Authorization: Bearer $bad" "$route"
}
for i in 1 2 3 4 5 6 7 8 9 10 11; do
    out=$(bad_call 127.0.0.2)
    [ "${out%% *}" = 401 ] || fail "bad key $i from address A was answered ${out%% *}"
done
out=$(bad_call 127.0.0.2)
[ "${out%% *}" = 401 ] || fail "the twelfth bad key from address A was answered ${out%% *}"
took=${out##* }
awk -v t="$took" 'BEGIN { exit !(t + 0 >= 1.0) }' ||
    fail "the twelfth bad key from address A took ${took}s, not a second"
out=$(bad_call 127.0.0.3)
[ "${out%% *}" = 401 ] || fail "a bad key from address B was answered ${out%% *}"
took=${out##* }
awk -v t="$took" 'BEGIN { exit !(t + 0 < 1.0) }' ||
    fail "a bad key from address B took ${took}s, not less than a second"
echo "test-systemd: bad keys were slowed per caller address behind the proxy"

echo "test-systemd: all checks passed"
