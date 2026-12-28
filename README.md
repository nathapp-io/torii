# torii

## What it is

A small pass-through gateway between your tools and LLM providers. A tool sends a
request in the provider's own API format with a gateway key (`torii_...`). torii
checks the key and its limits, picks one of the provider's accounts, swaps in
that account's secret, forwards the request and streams the reply back.

- One internal address in front of several providers.
- One kind of key for every tool; provider secrets stay in the gateway.
- Several accounts of one provider used as one.
- A usage ledger, and limits per key and per project.

It does not convert between API formats and does not fall back from one provider
to another.

Request and reply bodies are forwarded unchanged, byte for byte. Nothing from a
body is logged or stored (the ledger keeps the token counts and the model name
that a reply reports, and nothing else from it).

The upstream host comes only from the config file, and redirects from a provider
are not followed.

Not built yet:

- Claude API access without a stored key (workload identity federation).
- ChatGPT/Codex sign-in.

Every account today holds an API key.

## Install

macOS with a Rust toolchain.

```sh
deploy/install-service.sh
```

The script builds a release binary, copies it to `~/.torii/bin/torii`, writes
`~/.torii/config.toml` from `config.example.toml` if there is none (it never
overwrites one), and installs the launchd user service `io.torii`, which starts
at login and is restarted if it exits. The example config names placeholder
providers: edit it, then run the script again. Running it again is safe.

Put `~/.torii/bin` on your `PATH` to use the `torii` command.

To run it by hand instead: `cargo run --release -- serve`.

**The script runs torii on SQLite only.** It does not pass the database or
master key variables to the service, and it rewrites the service file on each
run, so an edit to that file does not last. For PostgreSQL, or for a key file of
your own choosing, run `torii serve` under a service manager of your own with
the variables set.

Before upgrading a working installation, see
[Going back to an older version](#going-back-to-an-older-version).

The home directory is `~/.torii`, or `$TORII_HOME`, which must be an absolute
path. Set it to the same value for the install script, the service and the CLI.
Keep the path short: a Unix socket path has a length limit of about 100 bytes.

| File | Holds |
|---|---|
| `config.toml` | providers and prices, no secrets |
| `gateway.db` | keys (hashed), projects, accounts (secrets sealed), ledger; not used with PostgreSQL |
| `master.key` | the key that seals account secrets; keep a copy (see [Master key](#master-key)) |
| `admin.sock` | the socket the CLI talks to, owner only |
| `logs/` | service output; not rotated |

`serve` keeps the directory open to its owner only.

The CLI talks to the running gateway, so every command except `serve` and
`master-key` needs it to be running. `master-key new` runs on its own, and
`master-key reset` with torii stopped. If the service does not stay up, read `~/.torii/logs/torii.err.log`;
a bad config, a port in use, a database that cannot be opened or a wrong master
key makes launchd restart it over and over.

## Databases

torii keeps its data in SQLite, in `gateway.db` in the home directory, unless it
is given a PostgreSQL server. SQLite needs no setup and is enough for one
machine. Use PostgreSQL when the data should live on a database server, under
that server's backups and access control. Several torii instances behind a load
balancer are not supported yet: run one against a database.

Data is not copied from one to the other. A new database starts empty: add the
accounts and gateway keys again.

`serve` and `master-key reset` read these variables; an empty one counts as
unset. The other commands need none of them.

| Variable | Meaning |
|---|---|
| `TORII_DATABASE_URL` | A `postgres://` address. |
| `TORII_DATABASE_URL_FILE` | A file that holds the address, so that the password is not in the environment. Not together with the one above. |
| `TORII_DATABASE_ALLOW_PLAINTEXT` | `true` permits an unencrypted connection to another machine. |
| `TORII_MASTER_KEY_FILE` | The master key file, on either database (see [Master key](#master-key)). |

### Setting up PostgreSQL

PostgreSQL 17 is the tested version. torii makes its own tables, so its role must
be able to create them; a database that the role owns does that. As a PostgreSQL
administrator, in `psql`:

```sql
CREATE ROLE torii LOGIN;
\password torii
CREATE DATABASE torii OWNER torii;
```

`\password` asks for the password, which so stays out of the history.

Then, on the torii machine, from a checkout of this repository. If the launchd
service is installed, remove it first (see [Uninstall](#uninstall)): both would
use the same home and port.

```sh
cargo build --release
PATH="$PWD/target/release:$PATH"
mkdir -p ~/.torii && chmod 700 ~/.torii

# Then edit it: it names placeholder providers.
[ -e ~/.torii/config.toml ] || cp config.example.toml ~/.torii/config.toml

# Makes a key unless there is one. Safe to run again after a failure.
[ -e ~/.torii/master.key ] || (umask 077
  torii master-key new > ~/.torii/master.key.new &&
    mv ~/.torii/master.key.new ~/.torii/master.key ||
    rm -f ~/.torii/master.key.new)

# An empty file that only you can read, for the address.
(umask 077; touch ~/.torii/database-url)
```

Open `~/.torii/database-url` in an editor, so that the password does not reach
the shell history, and put the address in it on one line:

```text
postgres://torii:PASSWORD@db.example.test:5432/torii
```

Then start torii:

```sh
TORII_DATABASE_URL_FILE=~/.torii/database-url torii serve
```

The line `listening` in the log says `database="postgresql"`.

In the address, percent-encode characters such as `@ : / # ? %` in the user
name and password. For a Unix socket, give its directory, percent-encoded, as
the host: `postgres://torii:PASSWORD@%2Fvar%2Frun%2Fpostgresql/torii`. The
settings torii accepts are `sslmode`, `sslrootcert`, `sslcert`, `sslkey`,
`application_name`, `options[search_path]` and `host` (a socket directory); any
other refuses the start. The `PG*` variables have no say over the host or the
`sslmode` (`PGHOSTADDR`, when it holds an address, refuses the start). They can
supply what the address leaves out, such as the password, and `PGSSLROOTCERT`
counts as a root certificate.

torii uses only a server that accepts writes, not a standby or a read-only one.
Connection poolers that refuse start-up options do not work.

### TLS

| Server | `sslmode` when the address names none |
|---|---|
| this machine (`localhost`, `127.0.0.0/8`, `::1`, a Unix socket) | `prefer` |
| another machine | `verify-full` |

- `verify-full` checks the certificate and that it names the server.
- `require` encrypts but does not check who answers.
- `verify-ca` does not check the name. A root certificate you give is added to
  the system's trusted roots, not put in their place, so `verify-ca` also
  accepts any publicly trusted certificate.
- `disable`, `allow` and `prefer` to another machine need
  `TORII_DATABASE_ALLOW_PLAINTEXT=true`.
- A root certificate (`sslrootcert` or `PGSSLROOTCERT`) is always used once
  given: `require` then means `verify-full`, and `disable`, `allow` and `prefer`
  are refused. A Unix socket has no TLS, and `sslrootcert` in its address is
  refused.

For a server whose certificate comes from a private certificate authority, name
that authority's certificate in the address. The server's certificate must name
the host as the address writes it:

```text
postgres://torii:PASSWORD@db.example.test:5432/torii?sslrootcert=/etc/torii/ca.pem
```

### When the database cannot be reached

torii does not start without its database. Bringing a PostgreSQL schema up to
date is given 60 s in all, of which at most 30 s waiting for another process that
is doing it; then the start fails. While torii runs and the database cannot be
reached or used:

- requests that need it, and CLI commands, are answered 503 (see
  [Account switching](#account-switching));
- usage rows wait in memory, up to 10,000, and are stored when the database is
  back; beyond that new rows are dropped and counted in the log;
- **rows still waiting when torii stops or restarts are lost**, up to all
  10,000, and they no longer count toward limits;
- a shutdown may wait up to 5 seconds for waiting rows to be stored;
- a change that was answered with the 503 may still have been made, so look
  (`torii key list`, `torii project list`, `torii account list`) before
  repeating it. A `torii key replace` answered that way may have happened too,
  and `key list` cannot tell: run it again and use the new key.

Do not restart torii to get out of a database outage. It does not help: torii
carries on by itself once the database is back, it cannot start without it, and
the waiting rows would be lost.

Also in normal running, a usage row is stored moments after its request, so a
crash can lose the newest ones.

### Database copies

For SQLite, either stop torii and copy `gateway.db`, together with
`gateway.db-wal` if there is one, or take a copy while it runs:

```sh
(umask 077; sqlite3 ~/.torii/gateway.db ".backup gateway-copy.db")
```

The copy holds the key hashes and sealed secrets; the `umask` keeps it readable
by you only.

A plain copy of `gateway.db` alone can miss the newest rows, which may still be
in the `-wal` file. For PostgreSQL use the server's own tools.

### Going back to an older version

A version of torii from before projects refuses a database that this version has
opened, SQLite and PostgreSQL alike: it does not start, and says
`database schema version <n> is not supported by this build`. So before you
install this version over such a one, copy the database.

torii checks that version only when it starts. So stop every torii of the older
version, on every machine, before this one opens the database, also for the dry
run of `torii master-key reset`: an older one left running would go on without
knowing projects, their limits or a disabled project.

A version without the [Web UI](#web-ui) does not start with a `[ui]` table in
`config.toml`, whatever it says. Remove the table before you go back to one.

#### Before the upgrade: the copy

For SQLite (`~/.torii` here and below stands for the home):

```sh
launchctl bootout gui/$(id -u)/io.torii
# Wait until it has stopped: it may still be writing for a few seconds.
while launchctl print gui/$(id -u)/io.torii >/dev/null 2>&1; do sleep 1; done
# A -wal file left from an earlier copy must not be paired with this one.
rm -f ~/gateway.db.before-upgrade-wal
# Overwrites an earlier copy of this name.
cp ~/.torii/gateway.db ~/gateway.db.before-upgrade
# Only if it exists:
cp ~/.torii/gateway.db-wal ~/gateway.db.before-upgrade-wal
```

For PostgreSQL, once torii is stopped. An existing
`torii.before-upgrade.dump` is overwritten, and it is your way back:

```sh
(umask 077; pg_dump --host=db.example.test --username=torii --format=custom \
  --file=torii.before-upgrade.dump torii)
```

#### Going back

A copy opens with the master key that was in use when it was made.
**Everything since the copy was made is lost.** While this version still runs,
note what is disabled (`torii key list`, `torii project list`,
`torii account list`), and which keys were deleted or replaced since the copy:
the log has a line for each such change, with the key's id, but the listings do
not show it. The copy knows none of this.

Keep this order. `deploy/install-service.sh` starts the service as soon as it
has installed it, so the database must be back before.

1. Stop torii, and make sure that nothing starts it again. For the launchd
   service, remove it (see [Uninstall](#uninstall)):
   `deploy/install-service.sh uninstall`. After that
   `launchctl print gui/$(id -u)/io.torii` finds no service. A torii under a
   service manager of your own, or run by hand: stop it there, every instance.
2. Put the database back.

   SQLite. The `-wal` and `-shm` files go with the database they belong to, and
   nothing is removed unless the copy is there:

   ```sh
   [ -f ~/gateway.db.before-upgrade ] &&
     rm -f ~/.torii/gateway.db ~/.torii/gateway.db-wal ~/.torii/gateway.db-shm &&
     cp ~/gateway.db.before-upgrade ~/.torii/gateway.db
   # Only if there is a copy of it:
   cp ~/gateway.db.before-upgrade-wal ~/.torii/gateway.db-wal
   ```

   PostgreSQL. As an administrator, in `psql`, make a new database:

   ```sql
   CREATE DATABASE torii_before OWNER torii;
   ```

   Fill it from the dump, and in the address torii is given put its name,
   `torii_before`, in place of the database's (before a `?`, if there is one):

   ```sh
   pg_restore --host=db.example.test --username=torii --dbname=torii_before \
     torii.before-upgrade.dump
   ```

3. Install the older version, from a checkout of it: with SQLite, its
   `deploy/install-service.sh`; with PostgreSQL, build it and start it as you
   did before.

What was changed since the copy was made is as it was before:

- **What was disabled since then works again**: keys, accounts, and the keys of
  a project that was disabled. Disable them again, with `torii key disable <id>`
  and `torii account disable <id>`; the older version has no projects, so the
  keys of one are disabled one by one.
- A key that was deleted or replaced works again with its old secret. The older
  version cannot delete or replace a key, so disable such a key.
- An account has its earlier secret. If you replaced it because it leaked,
  **revoke it at the provider**: the older version has no `account replace`. Add
  the new secret with `torii account add` under another name, and disable the old
  account.

## Master key

Account secrets are sealed with a 32-byte master key. It is read from the file
named by `TORII_MASTER_KEY_FILE`, or else from `master.key` in the home.

- A file named by the variable must exist; torii never creates it.
- On SQLite, a missing `master.key` is made at start while there are no
  accounts. On PostgreSQL torii never makes one.
- `torii master-key new` prints a new key and stores nothing.
- The file holds either the 32 bytes themselves or their standard base64, with
  padding, as that command prints it.
- It must be a file (a link to one is followed) that others cannot access and
  that its group can at most read: `600`, `400`, `440` and `640` are accepted.

The database remembers which key it was set up with. With another key torii
refuses to start, except on a SQLite database without accounts, which takes the
new one. So keep the same key: if it is lost once there are accounts (on
PostgreSQL, at any time), torii will not start on that database again until the
key is reset, and the account secrets are gone. Keep a copy of the key, apart
from the copies of the database.

A database from before it remembered its key may hold accounts that the key at
hand opens none of. torii then starts, with a warning, and refuses
`torii account add` and `torii account replace`: put the right key back and
restart.

### A lost key

If the lost key can be found or restored, do that. Otherwise
`torii master-key reset` gives the database the key torii has now.

- **Discarded:** the account secrets that this key cannot open. Their accounts
  are disabled.
- **Kept:** gateway keys, projects, limits, usage, and the accounts' names and
  order. A secret that the key does open stays, with its account as it was.

In this order:

1. Stop torii; with PostgreSQL, every instance. The launchd service:
   `launchctl bootout gui/$(id -u)/io.torii`, and wait until
   `launchctl print gui/$(id -u)/io.torii` finds no service.
2. With PostgreSQL, copy the database, as torii makes no copy of it. Use a file
   name of its own: an existing file of that name is overwritten, and
   `torii.before-upgrade.dump` is the way back to an older version. The last
   word is the database that torii's address names.

   ```sh
   (umask 077; pg_dump --host=db.example.test --username=torii --format=custom \
     --file=torii.before-reset.dump torii)
   ```

3. The new key is the one in the home, or in the file `TORII_MASTER_KEY_FILE`
   names for the service too. On SQLite a missing `master.key` is made by the
   reset. On PostgreSQL, or for a named file, make one first with
   `torii master-key new` (as in [Setting up PostgreSQL](#setting-up-postgresql)).
4. Run `torii master-key reset`, with the same `TORII_` variables as `serve`,
   also those of the service: they say which database it works on and where the
   key is read from. If the service relies on `PG*` variables (a password, a
   root certificate), set those too. With PostgreSQL, first check the address
   in `TORII_DATABASE_URL`, or in the file that `TORII_DATABASE_URL_FILE` names:
   the command says only `database: PostgreSQL, the server the environment
   names`.

   It lists what would be lost and exits with status 2. It names the key file,
   and for SQLite the database file: check both before the next step.
5. Run `torii master-key reset --discard-secrets`.
6. Keep a copy of the new key.
7. Start torii again (the launchd service:
   `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/io.torii.plist`),
   and give each account the reset lists a new secret with
   `torii account replace <id>`.

Without `--discard-secrets` the command changes nothing itself, but opening the
database may bring its schema up to date, after which an older torii refuses it.
The reset refuses when the key is the database's own, when `gateway.db` is a
symbolic link, and on a PostgreSQL database without torii's tables.

On SQLite the database is first copied to `gateway.db.before-reset-<seconds>` in
the home, readable by its owner only. That copy still needs the old key. To go
back to it, stop torii, delete `gateway.db-wal` and `gateway.db-shm` if they are
there, rename the copy to `gateway.db`, and put the old key back.

With PostgreSQL, the dump of step 2 needs the old key too. To go back to it,
stop torii, and as an administrator run
`CREATE DATABASE torii_before_reset OWNER torii;`. Fill that database from the
dump:

```sh
pg_restore --host=db.example.test --username=torii --dbname=torii_before_reset \
  torii.before-reset.dump
```

Then put its name in place of the database's in the address torii is given, put
the old key back, and start torii.

Files in the home named `.master.key.tmp-…` or `.gateway.db.before-reset-…tmp-…`
are what a process killed while writing a key or a copy left behind; the next
start or reset removes them.

## Config reference

At a stop, requests in flight get 3 seconds to finish. Those still running are
cut and recorded in the ledger as not completed. A second SIGINT or SIGTERM ends
the wait at once. A torii that is still starting, for instance waiting for its
database, stops at the first signal without finishing the start.

The config is read at start. After changing it, apply it to the running
gateway:

```sh
torii reload
```

It reads the file again and prints what changed, by provider id and setting
name, or `nothing changed`:

```text
added: my-provider
changed: other-provider (base_url, prices)
removed: old-provider
```

The whole file is applied or none of it. A file that cannot be used, or one that
changes `listen`, is refused with the reason, and the config in use stays. The
file must be a regular file (a link to one is followed) of at most 1 MB, at
start too.

A request keeps the config that was current when it arrived to its end, prices
included. No connection is closed, and account rests and sticky sessions stay.
Once a provider's `base_url` or `auth` has changed, requests that still use the
old one rest, wake and disable no account and bind no session.

A removed provider gets no new requests (404), and those running end normally.
Its accounts, and the keys and projects that name it, stay and work again once
it is back, so look at the `removed` lines for one removed by mistake.

When a provider moves to another address or gets another `auth`, keep this
order: edit the file, run `torii reload`, and only then `torii account replace`
with the secret for the new place. Until the reload the old address is in use
for every request, and requests still waiting at the reload are never sent a
secret stored after they arrived. Between the reload and the replacement the new
address is sent the old secret. If that must not happen, or the old address must
get no new request, disable the provider's accounts first; `account replace`
enables them again. Requests already under way end as they would have.

A restart is still needed for `listen`, the `TORII_` variables, the master key
and a new version of torii. The launchd service:

```sh
launchctl kickstart -k gui/$(id -u)/io.torii
```

A changed `TORII_` variable needs the service to be loaded again by its service
manager, not only restarted.

```toml
listen = "127.0.0.1:8060"        # default

[ui]                             # see Web UI
enabled = false                  # default
listen = "127.0.0.1:8061"        # default

[providers.my-provider]          # id: a-z, 0-9 and "-"
base_url = "https://api.example.test/v1"
wire = "auto"                    # default
auth = "mirror"                  # default
idle_timeout_secs = 600          # default
allow_insecure_http = false      # default
# user_agent = "example-tool/1.0"  # unset by default

[providers.my-provider.prices."example-model"]
input = 0.5                      # USD per million tokens
output = 2.0
cache_read = 0.05                # default 0
cache_write = 0.6                # default 0
```

| Setting | Meaning |
|---|---|
| `listen` | Address callers use. A LAN address is an explicit choice: it is plain HTTP, so put TLS in front. |
| `ui.enabled` | Whether the [Web UI](#web-ui) is served. Default `false`. |
| `ui.listen` | The UI's address: loopback only, and not on the port of `listen`. |
| `base_url` | Where `/p/<id>/<rest>` goes: `<base_url>/<rest>`. `http` or `https`, no credentials, query or fragment. |
| `wire` | `auto`, `anthropic-messages`, `openai-chat`, `openai-responses` or `opaque`. `auto` reads the path: `/messages`, `/chat/completions`, `/responses`, else `opaque`. It decides how usage is read and the shape of gateway errors. |
| `auth` | How the account secret is sent: `mirror` (the header the caller used for its key), `bearer`, `x-api-key`, `header:<name>` or `none`. |
| `allow_insecure_http` | Default `false`. An `http` `base_url` is otherwise accepted only for a loopback host (`127.0.0.0/8`, `::1`, `localhost`), since the account secret would cross the network unencrypted. |
| `user_agent` | Unset by default: the caller's `user-agent` is forwarded. When set (1 to 128 visible ASCII characters or spaces), torii sends this value instead, also when the caller sent none. Apart from the key and `accept-encoding` (always `identity`), it is the one header torii overwrites, and only when configured. |
| `idle_timeout_secs` | A request or reply that stays silent this long is cut. Before the response headers arrive it limits sending the request and waiting for them together; for a body over 32 MB, which is streamed, that includes the whole upload. A reply that keeps coming has no overall deadline. |
| `prices` | Per model, matched against the model name the reply reports. |

Proxy variables in the environment are ignored.

For an Anthropic API provider, set `auth = "x-api-key"`. With the default
`mirror`, a caller that sends its gateway key as `Authorization: Bearer` would
make torii send the Anthropic key as Bearer too, which Anthropic rejects for API
keys.

## Adding accounts and keys

```sh
# The secret is read from stdin, never from the command line.
pbpaste | torii account add my-provider first
torii account add my-provider second < secret-file
torii account add my-provider third    # asks for it; typing is not echoed
torii account list
torii account order my-provider third second first
torii account disable 1
torii account enable 1        # also ends a cooldown
torii account replace 1       # a new secret, read as `add` reads it

# The key is printed once. Only a hash of it is stored.
torii key create nax --providers my-provider --limit day:requests=500
torii key create ci           # --project NAME puts it in a project
torii key list
torii key edit 1 --label laptop    # also --project, --providers, --all-providers
torii key limit 1 day:requests=500 month:cost=20
torii key limit 1             # no rules: clears the limits
torii key disable 1
torii key enable 1
torii key replace 1           # a new secret, printed once; the old one stops
torii key delete 2            # for good

torii status                  # each account, today's requests and tokens (UTC), live sessions
torii usage --by key --since 24h   # key, project, provider, account, model or tag; <n>h or <n>d
```

The `COST_USD` of `torii usage` is worked out from the token counts and the
model's price when a request is stored; a price set later changes no earlier
row. It reads:

- a number, such as `1.2345`: the cost of the group;
- the number and `(partial)`: some requests with token counts have no cost, so
  more was used than it says;
- `no price set`: none of the requests with token counts has a cost;
- `-`: there is no cost, and no request reported a token count.

On PostgreSQL the report behind `torii usage` and `torii status` may take 60 s,
where other calls to the database get 5 s.

Account names, key labels and project names are 1 to 64 of `a-z 0-9 . _ -`; a
project name starts with a letter or digit. Changes take effect at once. There
is no command to delete an account: disable it.

`key replace` keeps the key's id, label, project, providers, limits and usage,
and leaves a disabled key disabled. To change a key without a gap, create a
second one, move the tool to it, and delete the first later; the new key starts
with no usage against its own limits. A deleted key's label can be used again,
as can a deleted project's name. Their usage stays in the reports, under the
name followed by the id and a mark, such as `app#1 (deleted)`.

When a provider key expires or is revoked, `account replace` keeps the account's
id, name, place in the order and usage, and leaves it enabled and not resting,
also if it was disabled. A request already under way finishes with the old
secret, and what it learns does not rest or disable the account; the same holds
after `account enable`. On PostgreSQL each instance keeps its own rests. A torii
whose database had its master key changed since it started stores no secret,
whether added or replaced, until it is restarted with the new key. An account
without a secret is listed as `disabled` and cannot be enabled until `replace`
has given it one.

**If the new secret is for a new `base_url` or `auth`, edit the config and run
`torii reload` before `account replace`**: until then the secret is sent to the
old address (see [Config reference](#config-reference)).

A reorder does not move conversations already bound to an account by a session
header: each stays where it is until that account rests, is disabled, or the
binding has been idle for an hour.

An account whose stored secret the master key does not open is listed as
`unreadable`, and `serve` logs how many there are.

## Account switching

torii stays on the first healthy account, in the order set, so that the
provider's prompt cache keeps being used; a session stays on its own account
(see Sticky sessions below). It moves on only before any byte of the
reply has reached the caller.

| Reply from the provider | Effect |
|---|---|
| 429 or 402 | The account rests for the provider's `retry-after` (at most 1 hour), else 5 minutes, doubling each time up to 1 hour. The next account is tried. |
| 401 | The next account is tried. The first rests (5 minutes, doubling to 1 hour) only if a later account then succeeds. |
| 403 | Passed back unchanged. Nothing else happens. |
| 5xx, connect error, no headers within the idle timeout | The account rests 30 seconds. The next account is tried. |
| Anything else | Passed back to the caller. |

A resting account is tried last, not skipped: the healthy accounts come first, in
the order set, then the resting ones, the soonest to be done first. A success
ends an account's rest. So a forwarded request gets a provider's reply whenever
one can be had, and when every attempt fails the caller gets the last provider
reply unchanged.

torii answers a forwarded request itself only:

- 503, when the provider has no enabled account (or none whose stored secret can
  be used), or when the database cannot be reached or used and no account has
  replied yet;
- 502, when no account produced any reply: the provider was unreachable or timed
  out;
- 400, when the request body could not be read, and 500, when torii's own store
  failed in another way.

When an account has already replied and the database then fails before another
can be tried, the caller gets that reply.

No reply from a provider disables an account. An account is disabled permanently
only by the operator, or when its stored secret is unusable. Rest periods are
kept in memory and end at a restart.

A body larger than 32 MB is sent to one account only, with no retry.

### Sticky sessions

A provider's prompt cache belongs to an account, so a conversation stays on the
account that last answered it. torii takes the session id from the first of
these request headers that is present and not empty:

`x-opencode-session`, `x-session-affinity`, `x-session-id`, `session_id`,
`x-client-request-id`

A value longer than 256 bytes, or not visible ASCII, means no session. The
headers are forwarded unchanged, and the body is never read for this.

The account that gives a session a successful reply is tried first for its next
request, unless that account is resting or disabled; then the usual order
applies, and the account that answers takes the session over. A request without
a session follows the usual order.

Bindings are kept in memory, with a SHA-256 hash in place of the session id.
One ends an hour after its last successful reply, or at a restart. At most
10,000 are kept; the least recently used is dropped first. The `SESSIONS` column
of `torii status` counts those of each account.

## Pointing tools at it

A tool needs a base URL, `http://127.0.0.1:8060/p/<provider>`, and a gateway key
in place of the provider's key, sent in `Authorization: Bearer`, `x-api-key` or
`x-goog-api-key`. The key is removed before forwarding.

An optional `x-torii-tag` header (at most 64 characters) is recorded with the
request, to mark a project or feature. `x-torii-*` headers are never forwarded.

### nax

Add an entry under `agent.native.catalogOverrides` in the nax config, and store a
gateway key as that provider's credential (`nax auth login <provider>`). An entry
needs `baseUrl` and at least one declared model. The model below is a placeholder
that only makes the entry valid; all values are examples.

```json
{
  "agent": {
    "native": {
      "catalogOverrides": [
        {
          "provider": "my-provider",
          "baseUrl": "http://127.0.0.1:8060/p/my-provider",
          "models": [
            {
              "id": "example-placeholder-model",
              "protocol": "openai-completions",
              "contextWindow": 128000,
              "supportsTools": true,
              "thinkingLevels": [],
              "pricing": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }
            }
          ]
        }
      ]
    }
  }
}
```

Plain `http://127.0.0.1` needs no `allowInsecureHttp`.

The `baseUrl` redirect applies to every model of that nax provider. So the
provider's `base_url` in torii must be the address nax used before. Some
providers in nax's catalog use a different base URL for each protocol; one
redirect can then serve only the models of one of them. In that case set
`base_url` and the path in `baseUrl` for the protocol you need, and check which
models you use.

### Other tools

koda runs nax, so it needs the same override, with a gateway key stored in its
vault under the provider id. Scripts and SDKs need only the base URL and the key.

## The decision route

A decision service is one more provider, passed through untouched:

```toml
[providers.decision]
base_url = "http://127.0.0.1:8020"
wire = "opaque"
auth = "bearer"
```

Point the caller at
`http://127.0.0.1:8060/p/decision/t/<task>/v1/systemone`, with a gateway key as
its token. Add the service's own token with `torii account add decision <name>`.
The service's status codes and bodies come back unchanged, also while its account
rests; torii answers 502 itself when the service gives no reply.

## Projects

Every gateway key is in one project. A project can restrict which providers its
keys may use, and set limits that its keys share. There is always the project
`default`, which a key made without `--project` is in. At the upgrade from a
version without projects the existing keys go there; it has no restriction and
no limit, so nothing changes for them. `default` cannot be renamed or deleted;
it can be limited, restricted and disabled like any other.

Two keys that share one limit:

```sh
torii project create team --limit day:requests=1000
torii key create anna --project team --limit day:requests=600
torii key create ben --project team
torii project list
```

The two may make 1000 requests a day between them, and `anna` no more than 600
of those.

The other commands, where 3 and 4 are the ids of those two keys:

```sh
torii project limit team day:requests=2000   # replaces the rules; none clears them
torii project disable team                   # refuses every key of it
torii project enable team
torii project edit team --providers my-provider   # or --all-providers
torii project edit team --name crew
torii key edit 3 --project default           # moves a key
torii key delete 4
torii project delete crew                    # only once it has no keys
```

- A request is held to the limits of its key and of its project; both apply. The
  429 says `gateway key limit reached: day requests 600` or
  `project limit reached: day requests 1000`, without the project's name. When
  several rules are reached it names the one whose window ends last, and in the
  same window the key's before the project's; `retry-after` is that rule's.
- What a project has used is what the keys now in it have used, deleted keys
  included, so deleting a key frees no budget. `torii usage --by project` counts
  the same way.
- Moving a key brings its use of the present day, week and month with it: a
  limited project may be over its limit at once, and the project it left has
  that much room again.
- A key can use the providers that both its own list and its project's allow.
  Creating a key, moving it or changing its list is refused when its list names a
  provider the project does not allow. Narrowing a project is accepted even when
  keys of it list others; they can no longer use those.
- A disabled project's keys are refused (see
  [Refused requests](#refused-requests)).

## Limits

A key and a project may each have one rule for each window and metric, written
`<window>:<metric>=<ceiling>`: `day`, `week` or `month`, and `requests`,
`tokens` or `cost` (USD). Windows are UTC calendar periods: from midnight, from
Monday, from the first of the month. For a request held to both, see
[Projects](#projects).

- Limits are checked before forwarding. Requests already in flight can overshoot.
- A reply that reports no usage adds nothing toward token and cost limits. An
  OpenAI chat stream reports usage only when the caller asks for it.
- A model without a configured price adds nothing toward cost limits.
- Every forwarded request counts toward a requests limit, also one that no
  account could answer (502, 503). Requests refused before forwarding (see
  below) are not counted, nor is one answered 503 because the database could not
  be used before any account was tried.
- A reached limit answers 429 with `retry-after`.

`key create`, `key limit`, `project create` and `project limit` print two
warnings when they apply:

- `a token or cost limit can under-count when a provider reports no usage; add a
  requests limit`
- `provider <id> has no prices configured, so its usage will not count toward a
  cost limit`

`torii usage` shows how many successful requests had unknown usage.

## Web UI

Pages for projects, keys, accounts and usage, on a port of their own. It is off
unless `config.toml` says otherwise, so an upgrade leaves it off:

```toml
[ui]
enabled = true
listen = "127.0.0.1:8061"        # default; loopback only
```

`torii reload` turns it on, moves it and turns it off without a restart, and
forwarding goes on as before. While it is on and its port is taken, a reload
refuses the whole file, until the port is free or the UI is off. At start, a
port that is taken is only logged, and torii runs without the UI.

After an upgrade from a version without the UI, the service must be restarted
once before `[ui]` can be used: until then the torii that runs is the old one,
and `torii reload` refuses the file. `deploy/install-service.sh` restarts it.

**Whoever can run torii commands as the operator can use the UI, and nobody
else.** To sign in, run:

```sh
torii ui
```

It prints a link that works once, within 2 minutes: open it and press **Sign
in**. Once used, the link left in the terminal is worthless. The session ends
after 1 hour without use or 12 hours in all, on **Sign out**, when the UI is
moved or turned off, and when torii stops.

From another machine, forward the port over SSH and open the same link there:

```sh
ssh -o ExitOnForwardFailure=yes -L 127.0.0.1:8061:127.0.0.1:8061 user@gateway-host
# or from another local port; then put 9000 in the link
ssh -o ExitOnForwardFailure=yes -L 127.0.0.1:9000:127.0.0.1:8061 user@gateway-host
```

With `ExitOnForwardFailure`, ssh gives up when another program on your machine
already listens on that port. Without it ssh connects all the same, and the link
would hand that program the code.

The UI keeps out other web pages, other local web apps and other users of the
machine. It does not keep out a program running as you, which can ask torii for
a link as you do.

If the browser shows an error 431 for the UI, other local apps have set too many
cookies for `127.0.0.1`, which the browser sends to every port. Clear the cookies
of `127.0.0.1` and sign in again.

| Page | What it does |
|---|---|
| All projects | each project with its keys, requests today and shared limits; makes a project |
| A project | its shared limits, keys and usage by model; edits, disables, enables and deletes it; makes, edits, replaces, disables, enables and deletes keys |
| Accounts | each account's state and use today; orders, disables and enables them |
| Usage | totals for 24 hours, 7 or 30 days, by project, key, provider, account, model or tag |

Adding an account, and giving one a new secret, stay commands: a secret is never
typed into a page. A new or replaced gateway key is shown once. A number on a
page may be 5 seconds old. Everything works without JavaScript except **Copy**.

## Refused requests

The gateway answers these itself, without calling a provider (but see the
database, last):

- methods other than GET, POST, PUT, PATCH, DELETE, HEAD and OPTIONS: 405;
- paths with `..` or `.` segments, encoded slashes or over-encoded characters,
  doubled slashes or backslashes: 400;
- a gateway key in the query string, or in a header that would be forwarded:
  400;
- a missing, unknown, disabled or deleted key, or one of a disabled project:
  401;
- a provider that the key or its project does not allow: 403; an unknown
  provider: 404;
- a reached limit: 429;
- a database that cannot be reached or used, so that a key, a limit or an
  account cannot be read: 503. This can also follow an account that gave no
  reply.

After 5 bad keys from one address within 60 seconds, each further one from that
address waits 1 second for its 401, until 60 seconds pass without one. A valid
key is never delayed. `GET /healthz` needs no key.

### Connections

The port callers use takes a limited number of connections at once: a quarter of
the file descriptors the process may have open, from 16 to 4096. That is 1024
under the launchd service, and 256 where the limit is 1024, as it is by default
on many Linux systems. Further connections, those for `/healthz` too, wait until
one ends; when more wait than the system queues, connecting fails. The log says
when all are in use. Raise the process's limit (`ulimit -n`, or `LimitNOFILE=` in
a systemd unit) to allow more.

A connection is closed when:

- no complete request header arrives for 120 seconds, also between two requests.
  If a proxy in front of torii keeps connections open, have it close idle ones
  sooner than that;
- the caller takes nothing of its reply for 10 minutes.

A request that is being answered, or whose body is still arriving, is not idle.

This keeps connections from taking the descriptors that the database, the web UI
and the `torii` commands need. It does not keep a caller who wants to from holding
every place, without a key too: by opening new connections all the time, or with
a request now and then on each. Only let networks you trust reach the port.

## What is logged

One line for each request to `/p/<provider>/<rest>`, on stderr, with these
fields and no others (a bare `/p/<provider>` or `/p/<provider>/` matches no
route: it gets an empty 404 and no line):

`key_id`, `provider`, `account_id`, `wire`, `status`, `latency_ms`, `attempts`

A field with no value is left out: a refused request has no `account_id`, one
with a bad key has no `key_id`, and `provider` appears only when it is a
configured one. `attempts` is the number of accounts the request was sent to.
Status 499 means the caller left before there was a reply.

Other lines report account failures and errors, by provider id and account id,
and each change made with the CLI or the web UI, by the id of the key, project or
account (for a new order, the provider) and by `cli` or `ui`. Signing in to the
UI and out of it are a line each. A reload of the config is one line too, with the
number of providers added, changed and removed and whether the UI was turned on,
off or moved, or why it was refused.
`torii master-key reset` runs in the command, not in the gateway, and writes no
log line.
No path, query string, header, tag, body, gateway key, account secret, sign-in
code or cookie is logged.

A port whose connections are all in use is one line, at most once a minute, with
`callers` or `web UI` and the number.

The line written when `serve` starts listening names the database, `sqlite` or
`postgresql`, never its address.

The ledger holds one row for each forwarded request (see [Limits](#limits) for
what is not counted): time, key id, tag, provider, account id, wire, model (as
the reply names it), status, latency, whether the reply completed, input,
output, cache read and cache write tokens, and cost. Unknown counts and costs
are left empty, not zero. It never holds bodies, keys or secrets.

## Tests

```sh
cargo test                  # on SQLite
scripts/test-postgres.sh    # on PostgreSQL; needs Docker
```

The script starts a PostgreSQL server in a container of its own, runs
`cargo test` with any arguments you give it, and removes the container.

## Uninstall

```sh
deploy/install-service.sh uninstall
```

This stops the service and removes the plist and the installed binary. The home
directory is left in place. With SQLite, delete it to remove the keys, accounts
and ledger.

With PostgreSQL they are in the database on the server, but the home directory
still holds `master.key`, without which the account secrets in that database
cannot be opened (see [A lost key](#a-lost-key)). Copy the key somewhere safe
before you delete the directory:

```sh
(umask 077; cp ~/.torii/master.key ~/torii-master.key.copy)
```
