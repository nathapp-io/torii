#!/usr/bin/env bash
# Replaces both instances of the Docker Compose example with an image, the
# second only after the first, so that the proxy always has one that is ready.
# The images live in the .env beside the compose file.
set -euo pipefail

usage="usage: replace.sh <image>"

if [ "$#" -ne 1 ] || [ -z "$1" ] || [ "${1#-}" != "$1" ]; then
    echo "$usage" >&2
    exit 2
fi
image=$1
# Only what the name of an image is made of: it is written into .env.
# In this locale a range holds ASCII letters only.
LC_ALL=C
case "$image" in
*[!A-Za-z0-9._:/@-]*)
    echo "$usage" >&2
    exit 2
    ;;
esac

dir=$(cd "$(dirname "$0")" && pwd)
env_file="$dir/.env"
ready_secs=${READY_SECS:-60}
settle_secs=${SETTLE_SECS:-5}

# The two image variables are cleared: an exported one would win over the
# .env file this script edits, so Compose would recreate the old image.
compose() {
    env -u TORII_A_IMAGE -u TORII_B_IMAGE \
        docker compose --project-directory "$dir" -f "$dir/compose.yaml" "$@"
}

# Inspect the reference and immutable ID on the same container.
service_image() {
    local id
    id=$(compose ps -q "$1" 2>/dev/null) || return 1
    [ -n "$id" ] || return 1
    docker inspect -f '{{.Config.Image}} {{.Image}}' "$id"
}

fail() {
    echo "replace.sh: $*" >&2
    exit 1
}

# Whether the instance answers /readyz with 200. Its port is not published on
# the host, so the proxy's container asks, where the instances' names resolve.
# A refused connection, any other status, or no answer within the wait is not
# ready.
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

# Waits at most secs for the instance to become ready.
wait_ready() {
    local deadline=$(($(date +%s) + $2))
    while :; do
        if ready "$1"; then
            return 0
        fi
        if [ "$(date +%s)" -ge "$deadline" ]; then
            return 1
        fi
        sleep 0.2
    done
}

# The image an entry of .env names.
env_image() {
    sed -n "s/^$1=//p" "$env_file" | tail -n 1
}

# Points an entry of .env at an image.
set_image() {
    local tmp="$env_file.tmp.$$"
    sed "s|^$1=.*|$1=$2|" "$env_file" > "$tmp"
    mv "$tmp" "$env_file"
}

[ -f "$env_file" ] || fail "no .env in $dir; copy example.env to .env"

# Two at once could stop both instances, so the second one gives up. A
# directory is made by one of them only.
lock=$dir/.replace.lock
if ! mkdir "$lock"; then
    [ ! -d "$lock" ] || fail "another replace.sh is running; if none is, remove $lock"
    fail "cannot make $lock"
fi
trap 'rmdir "$lock"' EXIT

# A matching name alone cannot tell us whether a local tag moved.
rollback_image() {
    local old live id
    old=$(env_image "$2")
    [ -n "$old" ] || fail "$1: $2 is not set in $env_file"
    live=$(service_image "$1") || fail "$1: cannot inspect the running container"
    id=$(docker image inspect -f '{{.Id}}' "$old") || fail "$1: cannot inspect $old"
    [ -n "$id" ] && [ "$live" = "$old $id" ] ||
        fail "$1: image drift; running $live, expected $old $id"
    echo "$live"
}

# Check b before changing a, then check it again after a has settled.
rollback_image torii-b TORII_B_IMAGE >/dev/null

for name in a b; do
    if [ "$name" = a ]; then
        other=b
        var=TORII_A_IMAGE
        service=torii-a
        other_service=torii-b
    else
        other=a
        var=TORII_B_IMAGE
        service=torii-b
        other_service=torii-a
    fi

    # The other instance must answer, or the proxy could be left with none if
    # this one then failed.
    if ! ready "$other_service"; then
        fail "$other is not ready; $name was not changed"
    fi
    echo "$name: $other is ready"

    prior=$(rollback_image "$service" "$var")
    old=${prior% *}
    old_id=${prior##* }

    set_image "$var" "$image"
    echo "$name: moved to $image"

    if compose up -d --no-deps --force-recreate "$service" >/dev/null 2>&1; then
        echo "$name: restarted"
        if wait_ready "$service" "$ready_secs"; then
            # Ready is not enough: the container must have been made from the
            # image asked for, not from another one in the environment.
            running=$(service_image "$service") || running=none
            running=${running% *}
            running=${running:-none}
            if [ "$running" = "$image" ]; then
                echo "$name: ready on $image"
                if [ "$name" = a ]; then
                    # The proxy takes an instance in only after two successes one
                    # second apart; without this wait it could have neither.
                    sleep "$settle_secs"
                    echo "$name: settled ${settle_secs}s"
                fi
                continue
            fi
            reason="runs $running, not $image"
        else
            reason="not ready within ${ready_secs}s on $image"
        fi
    else
        reason="restart failed on $image"
    fi

    # Put back the image it had, wait for it, and let the proxy take it in
    # again. The other instance is not touched. Ready alone does not say the
    # image was put back: the container must have been made from it.
    set_image "$var" "$old"
    # Refuse a tag that moved during the upgrade. Never pull a fresh copy
    # during recovery, even for :latest.
    if [ "$(docker image inspect -f '{{.Id}}' "$old")" != "$old_id" ]; then
        fail "$name: $reason; $old was not restored: it no longer resolves to $old_id"
    fi
    echo "$name: putting $old back"
    if compose up -d --no-deps --force-recreate --pull never "$service" >/dev/null 2>&1; then
        echo "$name: restarted"
    else
        echo "$name: restart failed" >&2
    fi
    if wait_ready "$service" "$ready_secs"; then
        restored=$(service_image "$service") || restored=none
        restored=${restored:-none}
        if [ "$restored" = "$prior" ]; then
            echo "$name: ready on $old"
            restored_ok=yes
        else
            echo "$name: runs $restored, not $prior" >&2
            restored_ok=no
            reason="$reason; and $old was not restored: $name runs $restored"
        fi
    else
        echo "$name: not ready on $old" >&2
        restored_ok=no
        reason="$reason; and $old was not restored: $name is not ready on it"
    fi
    sleep "$settle_secs"
    if [ "$restored_ok" = yes ]; then
        fail "$name: $reason; back on $old"
    fi
    fail "$name: $reason"
done
