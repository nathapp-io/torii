#!/usr/bin/env bash
# Replaces both torii instances with a version, the second only after the
# first, so that the proxy always has one that is ready. The links in
# TORII_ROOT (default /opt/torii) name the version each instance runs.
set -euo pipefail

usage="usage: replace.sh <version>"

if [ "$#" -ne 1 ] || [ -z "$1" ] || [ "${1#-}" != "$1" ]; then
    echo "$usage" >&2
    exit 2
fi
version=$1
# The name of a directory in versions, and no way out of it.
# In this locale a range holds ASCII letters only.
LC_ALL=C
case "$version" in
*[!A-Za-z0-9._+-]* | . | ..)
    echo "$usage" >&2
    exit 2
    ;;
esac

root=${TORII_ROOT:-/opt/torii}
ready_secs=${READY_SECS:-60}
settle_secs=${SETTLE_SECS:-5}

fail() {
    echo "replace.sh: $*" >&2
    exit 1
}

# The readiness address the proxy asks; the ports are the ones the configs
# give instances a and b.
ready_url() {
    case "$1" in
    a) echo "http://127.0.0.1:8071/readyz" ;;
    b) echo "http://127.0.0.1:8072/readyz" ;;
    esac
}

# Whether the instance answers /readyz with 200, which is the only status the
# proxy takes an instance in on. A refused connection, any other status, a
# redirect among them, or no answer within the wait is not ready.
ready() {
    local status
    status=$(curl --silent --output /dev/null --write-out '%{http_code}' \
        --max-time 2 "$(ready_url "$1")") || return 1
    [ "$status" = 200 ]
}

# Waits at most secs for the instance to become ready.
wait_ready() {
    local name=$1
    local deadline=$(($(date +%s) + $2))
    while :; do
        if ready "$name"; then
            return 0
        fi
        if [ "$(date +%s)" -ge "$deadline" ]; then
            return 1
        fi
        sleep 0.2
    done
}

# Points the instance's link at a version's directory.
link_to() {
    ln -sfn "$2" "$root/$1"
}

# Restarts the instance. The unit waits for the old process to finish before
# it starts the new one.
restart() {
    systemctl restart "torii@$1"
}

[ -d "$root/versions/$version" ] || fail "no such version: $version"

# Two at once could stop both instances, so the second one gives up. A
# directory is made by one of them only.
lock=$root/.replace.lock
if ! mkdir "$lock"; then
    [ ! -d "$lock" ] || fail "another replace.sh is running; if none is, remove $lock"
    fail "cannot make $lock"
fi
trap 'rmdir "$lock"' EXIT

for name in a b; do
    if [ "$name" = a ]; then other=b; else other=a; fi

    # The other instance must answer, or the proxy could be left with none if
    # this one then failed.
    if ! ready "$other"; then
        fail "$other is not ready; $name was not changed"
    fi
    echo "$name: $other is ready"

    link=$root/$name
    old_target=$(readlink "$link") || fail "$name: $link is not a link to a version"
    old_version=${old_target##*/}

    link_to "$name" "versions/$version"
    echo "$name: moved to $version"

    if restart "$name"; then
        echo "$name: restarted"
        if wait_ready "$name" "$ready_secs"; then
            echo "$name: ready on $version"
            if [ "$name" = a ]; then
                # The proxy takes an instance in only after two successes one
                # second apart; without this wait it could have neither.
                sleep "$settle_secs"
                echo "$name: settled ${settle_secs}s"
            fi
            continue
        fi
        reason="not ready within ${ready_secs}s on $version"
    else
        reason="restart failed on $version"
    fi

    # Put back the version it had, wait for it, and let the proxy take it in
    # again. The other instance is not touched.
    link_to "$name" "$old_target"
    echo "$name: putting $old_version back"
    if restart "$name"; then
        echo "$name: restarted"
    else
        # What answers now may still be the new version's process.
        echo "$name: restart failed" >&2
        fail "$name: $reason; and the restart on $old_version failed too"
    fi
    if wait_ready "$name" "$ready_secs"; then
        echo "$name: ready on $old_version"
    else
        echo "$name: not ready on $old_version" >&2
        sleep "$settle_secs"
        fail "$name: $reason; and it is not ready on $old_version either"
    fi
    sleep "$settle_secs"
    fail "$name: $reason; back on $old_version"
done
