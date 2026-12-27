#!/usr/bin/env bash
# The tests on PostgreSQL: starts a server in a container of its own, runs
# `cargo test` with the given arguments against it, and removes the container.
set -euo pipefail
cd "$(dirname "$0")/.."

name="torii-test-pg-$$"
password=torii-test
trap 'docker rm -f -v "$name" >/dev/null 2>&1 || true' EXIT

# An ICU locale does not sort text by byte, so that the tests notice an order
# that depends on the database's locale. The image trusts its own loopback,
# which a client that shares the server's network would arrive on.
docker run --rm -d --name "$name" -p 127.0.0.1::5432 \
    -e POSTGRES_PASSWORD="$password" \
    -e POSTGRES_INITDB_ARGS="--locale-provider=icu --icu-locale=en-US --auth-host=scram-sha-256" \
    postgres:17-alpine -c max_connections=500 -c fsync=off >/dev/null

# The server the image runs while it initialises does not listen on TCP.
ready=
for _ in $(seq 1 300); do
    if docker exec "$name" pg_isready -q -h 127.0.0.1; then
        ready=yes
        break
    fi
    sleep 0.2
done
[ -n "$ready" ] || { echo "PostgreSQL did not start" >&2; exit 1; }

address=$(docker port "$name" 5432/tcp | head -n 1)
export TORII_TEST_DATABASE_URL="postgres://postgres:$password@$address/postgres"
cargo test "$@"
