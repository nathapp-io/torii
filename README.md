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

An account holds an API key or a ChatGPT sign-in.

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

Put `~/.torii/bin` on your `PATH` to use the `torii` command. `torii --version`
names the release and the commit it was built from, with `-modified` after it if
the source had other changes. It speaks of the command, not of a service that is
already running: that one names its own version in the log when it starts.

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
| `logs/` | the service's log, `torii.log`, and what it says without a log, `torii.err.log` (see [What is logged](#what-is-logged)) |

`serve` keeps the directory open to its owner only.

The CLI talks to the running gateway, so every command except `serve`,
`backup`, `config check`, `alerts check` and `master-key` needs it to be running. `backup`,
`config check`, `alerts check` and `master-key new` run on their own, and `master-key reset` with torii stopped. If the service does not stay up, read `~/.torii/logs/torii.err.log`;
a bad config, a port in use, a database that cannot be opened or a wrong master
key makes launchd restart it over and over.

## Databases

torii keeps its data in SQLite, in `gateway.db` in the home directory, unless it
is given a PostgreSQL server. SQLite needs no setup and is enough for one
machine. Use PostgreSQL when the data should live on a database server, under
that server's backups and access control. Several torii instances behind a load
balancer need PostgreSQL; see [Several instances](#several-instances).

Data is not copied from one to the other. A new database starts empty: add the
accounts and gateway keys again.

`serve`, `master-key reset` and `backup` read these variables; an empty one counts
as unset. The other commands need none of them.

| Variable | Meaning |
|---|---|
| `TORII_DATABASE_URL` | A `postgres://` address. |
| `TORII_DATABASE_URL_FILE` | A file that holds the address, so that the password is not in the environment. Not together with the one above. |
| `TORII_DATABASE_ALLOW_PLAINTEXT` | `true` permits an unencrypted connection to another machine. |
| `TORII_MASTER_KEY_FILE` | The master key file, on either database (see [Master key](#master-key)). |
| `TORII_LOG_FILE` | A file for the log of `serve`, an absolute path (see [What is logged](#what-is-logged)). Without it the log goes to stderr. |
| `TORII_CONFIG_FILE` | The config file, for `serve` and `backup`: `config.toml` in the home directory without it. It may be outside the home directory, and a reload reads the same file. |

On Linux, `SSL_CERT_FILE` names the certificate authorities that providers are
checked against, in place of the system's: the file must hold every one needed,
the public ones too. If it cannot be read or holds no certificate, torii does not
start. On macOS providers are checked against the system's authorities whatever
it says. For a PostgreSQL server it counts on both.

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

The upgrade to SQLite schema 13 or PostgreSQL schema 11 recalculates daily
costs from the retained ledger. Allow time for this scan before restarting
other instances. Ledger writes wait during the migration.

PostgreSQL schema 12 adds a column to the ledger. That takes a moment, but waits at most
5 seconds for whoever reads the ledger, such as a long `torii usage`, and meanwhile holds
up other instances. If the start fails on that wait, start torii again once the report is
done: nothing was changed.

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

### Backup and restore

With SQLite, torii running or not:

```sh
torii backup ~/torii-backups             # prints the folder it made
torii backup ~/torii-backups --keep 14   # and deletes all but the newest 14
```

It makes a folder such as `torii-20270115T080000Z`, named by the time in UTC, with
`gateway.db` and `config.toml`, for you only. The copy holds all that was stored
when it began, and requests go on meanwhile. It is checked before the folder gets
its name: a backup that fails leaves nothing behind, deletes no older one and
exits with 1. One that is killed leaves a hidden folder, `.torii-<time>.tmp-<random>`,
which the next backup deletes once it is 12 hours old. `--keep` deletes only
folders with a backup's name that hold nothing but a backup's files. Where other
users may write to the folder, or to one above it that is not sticky as `/tmp` is,
nothing is deleted, and the command says so: `chmod go-w` on that one changes it.

With the launchd service, `deploy/install-service.sh` can make one every day:

```sh
deploy/install-service.sh backup-daily ~/torii-backups   # at 03:30, keeps 14
launchctl kickstart gui/$(id -u)/io.torii.backup         # one now, as a test
deploy/install-service.sh backup-off                     # no more of them
```

It writes to `~/.torii/logs/backup.log`: the folder it made, or why there is none.
Look there after the first one. macOS may keep a job in the background out of
Documents, Desktop, Downloads and other disks. On Linux, for one torii on SQLite
with its home in `/var/lib/torii`, use `torii-backup.service` and
`torii-backup.timer` in `deploy/systemd/`.

**The master key is not in it.** Without that key the secrets of the accounts in a
backup cannot be opened. Keep a copy of it in another place (see
[Master key](#master-key)), or add it with `--with-master-key`: then whoever has
the folder can use every account. A backup holds the hashes of the gateway keys in
any case.

A folder on the same disk helps after a mistake, not after the loss of the disk:
copy the backups to another machine as well.

If the service has `TORII_HOME`, `TORII_CONFIG_FILE` or `TORII_MASTER_KEY_FILE` set,
set the same ones for the command. For PostgreSQL it refuses: use the server's own
tools, such as `pg_dump`, and copy the config and the master key yourself.

To go back to a backup, on macOS (`~/.torii` stands for the home):

```sh
backup=~/torii-backups/torii-20270115T080000Z   # the one to go back to
aside=~/torii-before-restore-$(date +%s)        # the present database goes here

# Each step only after the one before it. With the -wal and -shm files, as they
# must not be paired with another database.
test -f "$backup/gateway.db" &&
  { launchctl bootout gui/$(id -u)/io.torii
    while launchctl print gui/$(id -u)/io.torii >/dev/null 2>&1; do sleep 1; done; } &&
  mkdir -m 700 "$aside" &&
  mv ~/.torii/gateway.db* "$aside"/ &&
  cp -p "$backup/gateway.db" ~/.torii/ &&
  launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/io.torii.plist &&
  echo "torii runs on $backup"
```

On Linux, stop and start torii with `systemctl` instead, and copy as the user that
torii runs as.

**Keys, accounts and projects are then as they were at the time of the backup.** A
key that was deleted, replaced, disabled or limited since works again as before:
do that again at once. Keys made since are gone.

Copy `config.toml` too if you want the settings of that time. On a new machine,
put both files and the master key, as `master.key` with mode 600, into the home
before the first start. With another master key torii does not start and says so,
if there are accounts in the backup.
Usage from after the backup is gone, so limits count less than was used. A ChatGPT
sign-in from before may have to be made again, as each refresh ends the token
before it.

### Going back to an older version

A version of torii from before projects refuses a database that this version has
opened, SQLite and PostgreSQL alike: it does not start, and says
`database schema version <n> is not supported by this build`. So before you
install this version over such a one, copy the database.

torii checks that version only when it starts. So stop every torii of the older
version, on every machine, before this one opens the database, also for the dry
run of `torii master-key reset`: an older one left running would go on without
knowing projects, their limits or a disabled project.

A version from before ChatGPT sign-ins does not start on a database that holds
a `chatgpt` account: it cannot read the kind. A database without such an account
still works for it, the new table of refresh claims being ignored. Once an
account has been signed in, the way back is the copy made before the upgrade.
Deleting the account does not make the database work for such a version again:
its row stays, marked deleted, and the kind is still `chatgpt`.

A version from before this one does not start on a database in which
`uncounted refuse`, an expiry or a cap of its own has ever been set on a key or
project. Taking them away again does not remove this compatibility restriction.
Before the first of them is set, replace **every older instance**, on every
machine: an older instance already running does not recheck the database version
and would let stopped and expired keys go on. Keep a database copy from before
if you need to roll back. Without ever setting one, this upgrade leaves the
database compatible
with the preceding version (subject to the other restrictions here).

After `torii master-key rotate`, no version from before that command starts on the
database (see [Changing the key](#changing-the-key)).

A version from before this one does not know that an account is deleted and,
unless one of these has ever been set, starts on the database all the same. It lists
a deleted account as a disabled one without a secret, under its name followed
by `#` and its id, such as
`one#1`: it sends no request to it and refuses to enable it. Such an account
must not be given a secret there with `torii account replace <id>`, also when a
reset of the master key lists it, as that version would use it again.
`torii account order` there must name such an account too, by that name, or it
refuses the order. This version goes on treating the account as deleted.

A version without the [Web UI](#web-ui) does not start with a `[ui]` table in
`config.toml`, whatever it says. Remove the table before you go back to one.

Version 0.1.0 and those before it do not start with `tiers` in a price. Remove
them before you go back to one.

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
`torii account list`), and which keys were deleted or replaced and which
accounts were deleted since the copy: the log has a line for each such change,
with its id, but the listings do not show it. The copy knows none of this.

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
- An account that was deleted since the copy was made works again, with the
  secret it had, and requests go to it again. An older version cannot delete an
  account, so disable it there.
- An account has its earlier secret. If you replaced it because it leaked,
  **revoke it at the provider**: the older version has no `account replace`. Add
  the new secret with `torii account add` under another name, and disable the old
  account.

## Several instances

Several torii instances can serve one PostgreSQL database behind a load
balancer, so that one can be restarted while the others keep answering. They
share which account a conversation uses, through the database (see
[Sticky sessions](#sticky-sessions)). Each learns by itself which accounts are
resting. A limit can still be passed by requests that are in flight at the same
moment, as it can on one instance.

**The operator adds TLS in front, a PostgreSQL server and backups.** The database
in the Compose example is only for trying it out. No example holds a usable
secret: the master key and the
database address come from files, through `TORII_MASTER_KEY_FILE` and
`TORII_DATABASE_URL_FILE`.

**When a provider's `base_url` or `auth` changes**, a request keeps the provider
address it took when it arrived, and each instance sees only the secrets
replaced through itself. So the new secret must not be written while a request
that took the old address is still running anywhere: change the config of every
instance and run `torii reload` on each, wait until every request that was
running before that has finished, and only then run `torii account replace`.
Restarting every instance is the sure way to wait, because an instance finishes
the requests it has before it exits and the process that replaces it reads the
new config: roll each instance onto the new config, wait until every old
process has exited, and then replace the secret. On Kubernetes the kubelet
copies a changed ConfigMap into a pod some time after the change, so there
`torii reload` must be run again in a pod until it reports the change, before
any request is waited for. A pod that started after the change may never report
it; [Kubernetes](#kubernetes) says what to do then.

The proxy must replace any `X-Forwarded-For` the caller sent with the caller's
address, and the config must name the proxy in `trusted_proxies` (see
[Refused requests](#refused-requests)): then the refusal slowdown sees the
caller's address, not the proxy's. torii uses that address for nothing else and
does not log it.

### Plain Linux

`deploy/systemd/` holds the example for one machine with systemd:
`torii@.service`, `torii.toml`, `haproxy.cfg` and `replace.sh`. It runs the two
instances `torii@a` and `torii@b` behind HAProxy 3.2, which listens on the
callers' port 8060 and asks each instance for `GET /readyz` every second. It
takes an instance out after 1 failure and in after 2 successes, never retries a
request and never sends it to the second instance, passes replies on as they
arrive with a silent stream allowed an hour, and closes its connection to torii
after each reply, so that no connection to torii is left idle to torii's 120
seconds.

`torii@a` and `torii@b` have a home directory each, `/var/lib/torii-a` and
`/var/lib/torii-b`, a config each, `/etc/torii/a.toml` and `/etc/torii/b.toml`,
and listen on `127.0.0.1:8071` and `127.0.0.1:8072`. The unit starts
`/opt/torii/<instance>/torii`, a link to the version it runs, and names the
config in `TORII_CONFIG_FILE`. The instances restart whenever they exit, without
a limit on how often, so that a version that does not start cannot block the way
back.

Install HAProxy 3.2 and PostgreSQL (see [Setting up PostgreSQL](#setting-up-postgresql)).
Then, from a checkout of this repository, as root:

```sh
# Safe to run again: what is there already is kept, but for replace.sh, the
# unit and haproxy.cfg, which are the ones of this checkout again.

# The unprivileged user the instances run as.
id -u torii >/dev/null 2>&1 ||
  useradd --system --no-create-home --shell /usr/sbin/nologin torii

# A config per instance. Edit the providers in both: b's differs only in port.
install -d -m 755 /etc/torii
[ -e /etc/torii/a.toml ] ||
  install -m 644 deploy/systemd/torii.toml /etc/torii/a.toml
[ -e /etc/torii/b.toml ] ||
  sed 's/:8071/:8072/' deploy/systemd/torii.toml > /etc/torii/b.toml

# Versions are kept as /opt/torii/versions/<version>/torii. The links a and b
# name the version each instance runs.
install -d -m 755 /opt/torii/versions/0.3.0
[ -e /opt/torii/versions/0.3.0/torii ] ||
  install -m 755 target/release/torii /opt/torii/versions/0.3.0/torii
[ -L /opt/torii/a ] || ln -s versions/0.3.0 /opt/torii/a
[ -L /opt/torii/b ] || ln -s versions/0.3.0 /opt/torii/b
install -m 755 deploy/systemd/replace.sh /opt/torii/replace.sh

# The master key and the database address live in files, which only the torii
# user may read. Both are written where no other user can read them, even
# before the owner and the mode below.
# A key that is there is kept: a database opens only with the key it was set
# up with, so for one that is in use, put its key here first.
[ -e /etc/torii/master.key ] || (umask 077
  torii master-key new > /etc/torii/master.key.new &&
    mv /etc/torii/master.key.new /etc/torii/master.key ||
    rm -f /etc/torii/master.key.new)
[ -e /etc/torii/database-url ] || (umask 077
  printf '%s\n' 'postgres://torii:PASSWORD@db.example.test:5432/torii' \
    > /etc/torii/database-url)
chown root:torii /etc/torii/master.key /etc/torii/database-url
chmod 640 /etc/torii/master.key /etc/torii/database-url

# The instance unit and the proxy.
install -m 644 deploy/systemd/torii@.service /etc/systemd/system/
install -m 644 deploy/systemd/haproxy.cfg /etc/haproxy/haproxy.cfg
systemctl daemon-reload
systemctl enable --now torii@a torii@b haproxy
```

Point callers and the tools at the proxy's address, which is port 8060: they
need no change beyond that (see [Pointing tools at it](#pointing-tools-at-it)).

To install a new version, put it in its own directory under
`/opt/torii/versions/` and run:

```sh
/opt/torii/replace.sh 0.4.0
```

`replace.sh <version>` replaces both instances, the second only after the
first. `TORII_ROOT` replaces `/opt/torii`, for a test to run it on a directory
of its own. Each instance, in turn:

1. The other instance must answer `/readyz` with 200. If not, nothing is
   changed and the script fails.
2. The link moves to the new version and the instance is restarted, which waits
   until the old process has finished its replies.
3. Its `/readyz` must answer 200 within `READY_SECS`, by default 60. If not (a
   restart that fails counts as not ready), the link goes back to the version it
   had and it is restarted again; the script waits until the restored instance
   is ready, `READY_SECS` at most, and then `SETTLE_SECS`, and fails without
   touching the other instance.
4. After an instance is ready, the script waits `SETTLE_SECS`, by default 5,
   before it goes on to the other one: the proxy takes an instance in only
   after 2 successes one second apart, so without this wait it could be left
   with none.

An instance that crashes during the upgrade is restarted by systemd with the
version it was on.

While the script runs, a second one gives up and changes nothing: the directory
`.replace.lock` beside the links says so. If the script was killed, remove it.

The script exits 0 when both instances run the new version, 1 when they do not,
and 2 for wrong usage. On stdout it prints one line for each step, such as
`a: ready on 0.4.0`; on stderr why it failed, or its usage.

The unit lets torii, and a command of [`[alerts]`](#alerts), reach the network and
its own home, and little else: no other files to write, no devices, no capabilities.
If such a command needs more, `systemctl edit torii@` adds it without a change to
the unit. An instance that is installed already keeps its unit until you copy the
new one and run `systemctl daemon-reload`.

`scripts/test-systemd.sh` runs this example in a privileged container with
systemd as its first process; it needs Docker and not a Linux machine.

### Docker Compose

`deploy/compose/` holds the example for one machine with Docker Compose:
`compose.yaml`, `example.env`, `config/torii.toml`, `haproxy.cfg` and
`replace.sh`. It runs the services `torii-a` and `torii-b` on one PostgreSQL database `db`
behind HAProxy 3.2 in `proxy`, with the proxy rules of the plain Linux example.
Only the proxy's port is published, on `127.0.0.1:8060`, and the web UI's port
of `torii-a`, on `127.0.0.1:8061`.

Both torii services mount the directory `config` and name
`/etc/torii/config/torii.toml` in `TORII_CONFIG_FILE`, so `torii reload` in each
takes over a changed file, also one that an editor replaced. It listens on `0.0.0.0:8060` and turns the web UI on with
`listen = "0.0.0.0:8061"` and `allow_non_loopback = true`; the UI serves only a
`Host` that names loopback, so publishing its port on the host's loopback
address is safe.

Each service has a fixed address in the network of the example, `10.87.0.10` to
`10.87.0.13`, and `trusted_proxies` holds the proxy's address `10.87.0.13`: the
proxy looks names up only when it starts, and a service that was made anew
could otherwise get another address. If `10.87.0.0/24` is in use where you run
it, change it in `compose.yaml`, `haproxy.cfg` and `config/torii.toml`.

The database of the example speaks no TLS and asks for no password, so the
torii services set `TORII_DATABASE_ALLOW_PLAINTEXT=true`. **Use a PostgreSQL
server with TLS and a password, and backups, elsewhere** (see
[Setting up PostgreSQL](#setting-up-postgresql)).

The master key and the database address are files of the host, mounted
read-only at `/etc/torii/master.key` and `/etc/torii/database-url`. User 65532,
which the image runs as, must own the master key, with mode 0400: torii refuses
one that others can read. `.env` holds `TORII_A_IMAGE` and `TORII_B_IMAGE`, and
nothing secret. From a checkout of this repository, on the Docker host:

```sh
docker build -t torii:0.3.0 --build-arg TORII_COMMIT="$(git describe --always --abbrev=9 --exclude='*' --dirty=-modified)" .
[ -e deploy/compose/.env ] || cp deploy/compose/example.env deploy/compose/.env

# The master key and the database address live in files, which only the
# image's user may read. Both are written where no other user can read them,
# even before the owner and the mode below.
# A key that is there is kept: the database opens only with the key it was set
# up with.
[ -e deploy/compose/master.key ] || (umask 077
  docker run --rm torii:0.3.0 master-key new > deploy/compose/master.key.new &&
    mv deploy/compose/master.key.new deploy/compose/master.key ||
    rm -f deploy/compose/master.key.new)
[ -e deploy/compose/database-url ] || (umask 077
  printf '%s\n' 'postgres://torii@db:5432/torii?sslmode=disable' \
    > deploy/compose/database-url)
sudo chown 65532:65532 deploy/compose/master.key deploy/compose/database-url
sudo chmod 0400 deploy/compose/master.key deploy/compose/database-url

cd deploy/compose
docker compose up -d
```

Point callers and the tools at the proxy's address, `http://127.0.0.1:8060`:
they need no change beyond that (see [Pointing tools at it](#pointing-tools-at-it)).

To replace both instances with a new image (here tagged `torii:0.4.0`), from the
checkout:

```sh
deploy/compose/replace.sh torii:0.4.0
```

`replace.sh <image>` changes `TORII_A_IMAGE` or `TORII_B_IMAGE` in `.env` and
recreates that service only, one instance at a time, with the same steps, exit
codes and output as the plain Linux script above. It asks for `/readyz` from
inside the proxy's container, where the instances' names resolve, since their
ports are not published on the host.

`scripts/test-compose.sh` runs this example with the waits shortened, a fake
provider and an image that never becomes ready, and removes everything it made;
it needs Docker and not a Linux machine. It sets the owner of the master key and
the database address from a short-lived container, so that it needs no root on
the host.

### Kubernetes

`deploy/kubernetes/torii.yaml` holds the example for Kubernetes: a ConfigMap, a
Deployment of 2 replicas, a Service, a PodDisruptionBudget and a NetworkPolicy.
The Deployment rolls one pod over at a time (`maxUnavailable: 0`, `maxSurge: 1`), so a rolling
update starts a new pod before it takes an old one away, and the
PodDisruptionBudget keeps 1 pod serving during a disruption such as a node
drain. Readiness asks `GET /readyz` and liveness `GET /healthz`. A stopping pod
has 3700 seconds before the platform kills it, more than `wait_secs` and
`finish_secs` together and the storing of usage after them.

The ConfigMap holds `torii.toml` and is mounted read-only at
`/etc/torii/config/torii.toml`, named by `TORII_CONFIG_FILE`. It listens on
`0.0.0.0:8060` and has `wait_secs = 10` and `finish_secs = 3600`. A change of
the ConfigMap is taken over by `torii reload` in a running pod, without a
restart. The kubelet copies a mounted ConfigMap into a pod some time after the
ConfigMap changed, though, so until it has, the file in the pod still holds the
config it had, and a `torii reload` there reads that one and answers
`nothing changed`.

When a provider's `base_url` or `auth` changes, change the ConfigMap, run
`torii reload` in each pod, and read what each one answers: a pod that has the
new file names the provider and what changed, as in
`changed: example (base_url)`, while one that has not answers
`nothing changed`. Run `torii reload` in a pod again until its answer names the
change, and take no pod for done on `nothing changed`. A pod that started after
the change may have read the new file already, and then never names it: where
you cannot tell, use the rollout below instead. Only after every pod has the
change: wait until every request that was running before the reload
has finished, and then run `torii account replace`. A request keeps the
provider address it took when it arrived, and a pod sees only the secrets
replaced through itself.

To have the rollout carry the config instead, give each version of the config a
ConfigMap of its own (`torii-0.4.0`, say), name it in the Deployment, and roll
the pods onto it: a new pod is made with the config its own ConfigMap holds, so
a completed rollout is the confirmation that every pod has the new one. Waiting
until every old pod has ended is the sure way to wait for the requests that
were running before the change, for the reason
[Several instances](#several-instances) gives.

The master key and the database address come from the Secret `torii`, with the
keys `master-key` and `database-url`. The Secret is mounted read-only with
`defaultMode: 0440` and the pod has `fsGroup: 65532`, so only user 65532 may
read the key: torii refuses a master key that others can read. The pod runs
unprivileged, without the possibility to gain privileges, with all capabilities
dropped and a read-only root file system. An `emptyDir` is mounted on
`/var/lib/torii`, which holds the home directory torii makes and owns, not the
home directory itself. The pod gets no token for the cluster's API, which torii
never calls.

Before you apply it, fit two things to your cluster:

- **The network policy.** Pods take callers on port 8060 only, and reach port 53
  for names, 5432 for PostgreSQL and 443 for providers, there without link-local
  addresses. A provider or a database on another port is not reached until you add
  it. Name your callers' and your database's place there too. The policy does
  nothing in a cluster whose network plugin does not enforce policies.
- **The limits.** A pod may take 1280 MiB of memory and 2 CPUs. Request bodies that
  are kept for another attempt may take 512 MB of it, and replies whose usage is
  read 256 MB, beside the first 64 KB of each. If you raise `load.body_memory_mb`, raise the memory limit by one
  and a half times as much, or the pod is killed with the streams it has.

**The operator adds TLS in front, a PostgreSQL server and backups.** The
example speaks plain HTTP to its callers. It reaches a database on another
machine only with TLS, and checks the server's certificate and name unless the
address in the Secret asks for less (see [TLS](#tls)). A database without TLS is
refused, and the pods do not start, unless you add
`TORII_DATABASE_ALLOW_PLAINTEXT=true` to the Deployment. When an
Ingress or a proxy is in front, name it in `trusted_proxies` in the ConfigMap
and have it replace any `X-Forwarded-For` the caller sent with the caller's
address.

Build and publish the image under a tag the cluster can pull, or with `kind`
load it (`kind load docker-image torii:0.3.0`). From a checkout of this
repository:

```sh
docker build -t torii:0.3.0 --build-arg TORII_COMMIT="$(git describe --always --abbrev=9 --exclude='*' --dirty=-modified)" .

# The master key and the database address live only in the Secret. Keep a copy
# of the key: it is the one the database was set up with. Both are made in a
# directory of their own, which only you can enter and which is removed when
# this shell ends, also when a command fails.
(umask 077
  set -e
  keys=$(mktemp -d)
  trap 'rm -rf "$keys"' EXIT
  docker run --rm torii:0.3.0 master-key new > "$keys/master.key"
  printf '%s\n' 'postgres://torii:PASSWORD@db.example.test:5432/torii' \
    > "$keys/database-url"
  kubectl create secret generic torii \
    --from-file=master-key="$keys/master.key" \
    --from-file=database-url="$keys/database-url")

kubectl apply -f deploy/kubernetes/torii.yaml
```

Point callers and the tools at the Service's address on port 8060: they need no
change beyond that (see [Pointing tools at it](#pointing-tools-at-it)).

Accounts and keys are added in a pod of the Deployment, as with any instance:

```sh
kubectl exec deploy/torii -- torii status
pbpaste | kubectl exec -i deploy/torii -- torii account add example first
```

`scripts/test-kubernetes.sh` runs this example in a cluster of its own made
with `kind`, with PostgreSQL and the fake provider in the cluster: it starts the
example, checks that both pods are ready and the Service answers 200, rolls the
pods over to a second image tag while `steady.py` sends requests and one stream,
puts an image that never becomes ready, checks that both old pods still answer,
changes the ConfigMap and checks that `torii reload` in a pod takes the change
over without a restart, and removes everything it made. It keeps the cluster's
access file in a temporary directory of its own and never reads or changes your
kube config; it needs Docker, kind and kubectl.

## Master key

Account secrets are sealed with a 32-byte master key. It is read from the file
named by `TORII_MASTER_KEY_FILE`, or else from `master.key` in the home.

- A file named by the variable must exist; torii never creates it.
- On SQLite, a missing `master.key` is made at start while there are no
  accounts. On PostgreSQL torii never makes one.
- `torii master-key new` prints a new key and stores nothing. To change the key of a
  database, see [Changing the key](#changing-the-key).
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

torii wipes the key, the secrets it opens and the tokens of sign-ins from its memory
once it is done with them, and sets the core dump limit to 0 for itself and what it
starts. On Linux, a crash handler that is given dumps through a pipe decides for
itself whether it keeps to that; systemd's own does.
It cannot wipe the copies that the HTTP library makes to send a request. So whoever
may read the memory of the running process, as root may, can still find secrets.

A database from before it remembered its key may hold accounts that the key at
hand opens none of. torii then starts, with a warning, and refuses
`torii account add` and `torii account replace`: put the right key back and
restart.

### Changing the key

`torii master-key rotate` gives the database a new key and keeps every account with
its secret. Nothing else is asked of you: no secret has to be entered again.

It changes the key only. If the old key may have been seen **together with** the
database or a copy of it, the accounts' secrets may have been too: replace those at
the providers as well.

1. Stop torii; with PostgreSQL, every instance, and then copy the database as in
   step 2 of [A lost key](#a-lost-key), as torii makes no copy of it. An instance
   left running can no longer open the secrets, and would lose a sign-in that it
   renews.
2. Run `torii master-key rotate`, with the same `TORII_` variables as `serve`.
3. Keep a copy of the new key on another machine. Keep the old one too, for as long
   as you keep backups from before: they open only with it.
4. Start torii again. With PostgreSQL, give every other instance the new key first.

If one secret does not open, nothing is changed, and the accounts are named. Else
everything is sealed anew in one step. In the home, the old key stays as
`master.key.before-rotate-<seconds>`, and on SQLite the database from before as
`gateway.db.before-rotate-<seconds>`. To go back to them, stop torii and first move
the present `master.key` and `gateway.db`, with its `-wal` and `-shm` files, to a
folder of their own: they belong together, and the new key opens nothing else. Then
copy the two from before to `master.key` and `gateway.db`. What was changed since is
not in them.

If the command is cut off, start torii or run it again: the new key waits as
`master.key.new` until the database has it, and either puts it in its place.

Where `TORII_MASTER_KEY_FILE` names the key, torii only reads your files. Make the
new one with `torii master-key new`, give its path with `--new-key-file`, and have
the variable name it before you start torii again. Take a key that was never in use:
with an earlier one, what was sealed then would open again. Here only the command
itself finishes one that was cut off, so run it again. All of this also holds when
`master.key` is a link.

**Each secret is tied to its account** from the first rotation on. Before, whoever
could write to the database, without having the key, could copy one account's
secret into the row of another, and torii would send it to that other provider. Now
it does not open there. A version of torii from before this command does not start
on such a database.

### A lost key

If the lost key can be found or restored, do that. A key that was only changed is not
lost (see [Changing the key](#changing-the-key)): torii says where it is when it
knows, and then refuses the reset. Otherwise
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
   `torii account replace <id>`. For a ChatGPT account the reset prints
   `torii account login <provider> <name>` instead: sign in again.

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

Files in the home with `.tmp-` in their name, such as `.master.key.tmp-…` or
`.gateway.db.before-reset-…tmp-…`, are what a process killed while writing a key or
a copy left behind; the next start, rotation or reset removes them.

## Config reference

At a stop, the gateway goes on serving for `stop.wait_secs` (0 by default) and
then gives the replies in flight `stop.finish_secs` (3 by default) to finish.
Those still running are cut and recorded in the ledger as not completed. A
second SIGINT or SIGTERM ends the stop at once. A torii that is still starting,
for instance waiting for its database, stops at the first signal without
finishing the start. [Readiness and stopping](#readiness-and-stopping) describes
the phases and `GET /readyz`.

The config is read at start, from `config.toml` in the home directory, or from
the file `TORII_CONFIG_FILE` names: a path outside the home, so that a container
can mount it read-only. An empty variable counts as unset. After changing it,
try it out, and then apply it to the running gateway:

```sh
torii config check              # or a copy: torii config check new.toml
torii reload
```

`config check` reads the file as a start does and changes nothing. It prints `the config is
good`, or says what is wrong and exits with 1. torii need not run. If it does, the file is
compared with what it has, and there is a warning about:

- accounts whose provider the file does not have;
- models that were used in the last 7 days (in the last 1,000 requests), have no cost and no price in the
  file, where the provider has prices for others.

It also warns of an alerts program that cannot be run, and as `reload` does of paths that
every key reaches. A start can still fail for what is not in the file, such as a port in
use, and a reload is refused when `listen` or `[metrics]` changed.

`reload` reads the file again and prints what changed, by provider id and setting
name, or `nothing changed`:

```text
added: my-provider
changed: other-provider (base_url, prices)
removed: old-provider
settings: stop, trusted_proxies
```

A `settings` line names the settings that belong to no provider, after the
providers and before the web UI's line.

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
with the secret for the new place. **With several instances that is not enough:**
an instance does not see a secret replaced through another one, so also wait for
the requests that were running, as [Several instances](#several-instances) says.
What follows here is about one instance. Until the reload the old address is in use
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

# Proxies in front of torii whose X-Forwarded-For is believed. Empty by
# default: no header is believed.
trusted_proxies = ["192.0.2.10", "198.51.100.0/24", "2001:db8::/32"]

[stop]                           # how a stop ends
wait_secs = 0                    # default, at most 3600
finish_secs = 3                  # default, from 1 to 86400

[ui]                             # see Web UI
enabled = false                  # default
listen = "127.0.0.1:8061"        # default

# [chatgpt]                      # for providers with auth = "chatgpt"
# client_id = "example-client-id"  # default: the public one of the Codex CLI
# issuer = "https://auth.openai.com"  # default

[providers.my-provider]          # id: a-z, 0-9 and "-"
base_url = "https://api.example.test/v1"
wire = "auto"                    # default
auth = "mirror"                  # default
idle_timeout_secs = 600          # default
allow_insecure_http = false      # default
# user_agent = "example-tool/1.0"  # unset by default
# test_path = "models"           # unset by default; see Testing an account
# disable_revoked = true         # false by default; see A key that is refused
# quota_path = "v1/usage"        # unset by default; see How full an account is
# prefer = "emptiest"            # "order" by default; see Which account is tried first

[providers.my-provider.prices."example-model"]
input = 0.5                      # USD per million tokens
output = 2.0
cache_read = 0.05                # default 0
cache_write = 0.6                # default: the price of input
# Optional: other prices for long prompts, all four of them again.
tiers = [
  { above_tokens = 200000, input = 1.0, output = 3.0, cache_read = 0.1, cache_write = 1.2 },
]
```

| Setting | Meaning |
|---|---|
| `listen` | Address callers use. A LAN address is an explicit choice: it is plain HTTP, so put TLS in front. |
| `trusted_proxies` | Addresses and networks, in CIDR form, of the proxies in front of torii, whose `X-Forwarded-For` is believed. Empty by default: no caller's header is believed. A host name, a prefix length too long for its family and a network with host bits set (`198.51.100.7/24`) are refused. |
| `stop.wait_secs` | How long a stop goes on serving after its signal, before it takes no new request. Default `0`, at most `3600`. |
| `stop.finish_secs` | How long the replies in flight have to end, counted from when the stop takes no new request. Default `3`, from `1` to `86400`. The web UI's own connections always have 3 seconds. |
| `ui.enabled` | Whether the [Web UI](#web-ui) is served. Default `false`. |
| `ui.listen` | The UI's address: loopback only by default, and not on the port of `listen`. `0.0.0.0` or `[::]` also works when `allow_non_loopback = true`. |
| `ledger.keep_days` | How many days usage is kept; from 35 to 3650. Without it, for good. See [How long usage is kept](#how-long-usage-is-kept). |
| `alerts.command` | The program that is told what needs you: a list with its absolute path and then its arguments. None by default. See [Alerts](#alerts). |
| `alerts.limit_percent` | How full a limit is when it is first told of, of a key or project and of a provider's account; from 1 to 99, by default 80. |
| `load.parallel_per_key`, `load.parallel_per_project` | How many requests one key, or all keys of one project together, may have under way; from 1 to 4096. No cap by default. See [Parallel requests](#parallel-requests). |
| `load.body_memory_mb` | Memory for all the request bodies that are kept for another attempt; from 32 to 65536, by default 512. Replies and streamed events may take half as much again while their usage is read, beside the first 64 KB of each. |
| `metrics.listen` | The address of the port for a collector, `127.0.0.1:8062` by default. Without a `[metrics]` table there is no such port (see [Metrics](#metrics)). A change needs a restart. |
| `metrics.allow_non_loopback` | `true` allows an address that other machines reach. |
| `chatgpt.client_id` | The client id a ChatGPT sign-in uses. Default: the public client id of the Codex CLI. 1 to 128 visible ASCII characters, without a space. A sign-in belongs to the client id it was made with: after a change, sign in again. |
| `chatgpt.issuer` | The issuer a ChatGPT sign-in talks to. Default `https://auth.openai.com`. `http` or `https`, no user name, password, query or fragment; plain `http` only to a loopback host, and there is no `allow_insecure_http` for it. A trailing slash makes no difference. |
| `base_url` | Where `/p/<id>/<rest>` goes: `<base_url>/<rest>`. `http` or `https`, no credentials, query or fragment. |
| `wire` | `auto`, `anthropic-messages`, `openai-chat`, `openai-responses` or `opaque`. `auto` reads the path: `/messages`, `/chat/completions`, `/responses` and `/responses/compact`, else `opaque`. It decides how usage is read and the shape of gateway errors. |
| `auth` | How the account secret is sent: `mirror` (the header the caller used for its key), `bearer`, `x-api-key`, `header:<name>`, `chatgpt` or `none`. |
| `allow_paths` | What a gateway key may call at this provider; see [Paths a key can reach](#paths-a-key-can-reach). Every path by default. |
| `test_path` | The path below `base_url` that `torii account test` asks for; see [Testing an account](#testing-an-account). Unset by default. |
| `disable_revoked` | `true` takes an account out of use once its key is refused; see [A key that is refused](#a-key-that-is-refused). Needs `test_path`; not for `auth` `chatgpt` or `none`. Default `false`. |
| `prefer` | Which account a request gets that belongs to no running conversation: `order`, the first in the order set, or `emptiest`, the one whose own limits are the least used; see [Which account is tried first](#which-account-is-tried-first). `emptiest` needs `quota_path` or `auth = "chatgpt"`. Default `order`. |
| `quota_path` | The path below `base_url` where opencode Go or OpenRouter says how full an account's limits are; see [How full an account is](#how-full-an-account-is). Not for `auth` `chatgpt` or `none`. Unset by default. |
| `allow_insecure_http` | Default `false`. An `http` `base_url` is otherwise accepted only for a loopback host (`127.0.0.0/8`, `::1`, `localhost`), since the account secret would cross the network unencrypted. |
| `user_agent` | Unset by default: the caller's `user-agent` is forwarded. When set (1 to 128 visible ASCII characters or spaces), torii sends this value instead, also when the caller sent none. Apart from the key and `accept-encoding` (always `identity`), it is the one header torii overwrites, and only when configured. |
| `idle_timeout_secs` | A request or reply that stays silent this long is cut. Before the response headers arrive it limits sending the request and waiting for them together; for a body that is streamed (over 32 MB, or without room in `load.body_memory_mb`), that includes the whole upload. A reply that keeps coming has no overall deadline. |
| `prices` | Per model, matched against the model name the reply reports. Not used for a reply that says what was billed, as those of OpenRouter do in the formats torii reads. |
| `prices.<model>.tiers` | Prices for long prompts. The tier with the highest `above_tokens` that the prompt is above prices the whole request, the reply too. The size of a prompt includes the tokens read from and written to the cache. A cache price that the model has must be given again in each tier. |

Proxy variables in the environment are ignored.

For an Anthropic API provider, set `auth = "x-api-key"`. With the default
`mirror`, a caller that sends its gateway key as `Authorization: Bearer` would
make torii send the Anthropic key as Bearer too, which Anthropic rejects for API
keys.

The provider `openai-codex` is built in, for ChatGPT sign-ins: it has the
`base_url` `https://chatgpt.com` and `auth = "chatgpt"`, and serves nothing until
you sign in with `torii account login openai-codex`. It has no prices, so its
usage does not count toward cost limits. A `[providers.openai-codex]` table of
your own replaces it whole, so give `base_url` and `auth` there too.

The issuer sends the browser back to `http://localhost:1455`, where the command
waits for up to 15 minutes. So the browser must run on the same machine as the
command, and the port must be free: the Codex CLI uses the same one.

For another provider whose accounts are ChatGPT sign-ins, set `auth = "chatgpt"`.
The sign-in reads its settings from the `[chatgpt]` table, which is optional. By
default torii signs in as the Codex CLI does, with its public client id. OpenAI
may restrict this sign-in to its own tools. A changed `[chatgpt]` table is
applied by `torii reload`, which names `chatgpt` among the changed settings.

Point a tool at such a provider with the gateway key as its API key and
`http://<gateway>/p/<provider>/backend-api/codex` as its base address (with a
`base_url` of `https://chatgpt.com`). Only paths that begin with
`/backend-api/codex/` at the provider are forwarded; any other gets 403, because
the access token opens the whole ChatGPT account. torii sets `authorization` and
`chatgpt-account-id` from the account and drops the caller's own
`chatgpt-account-id`. An account whose kind does not fit the provider's `auth`
(after a config change) is skipped and listed as `disabled`; reload the old
config and it serves again.

## Paths a key can reach

An account's secret opens all of a provider's API: also stored files, batches and
fine-tuning jobs, which may belong to other tools. By default a gateway key that
may use the provider reaches all of that too, and torii warns of it at start and
at each `torii reload`. Hold it to what your tools call:

```toml
[providers.openai]
base_url = "https://api.openai.com"
allow_paths = ["inference", "POST v1/audio"]
```

- `inference` is `POST` to `messages`, `messages/count_tokens`,
  `chat/completions`, `responses`, `responses/input_tokens`, `responses/compact`
  and `embeddings`, and `GET` of `models`, the list only: alone, or after a
  version, `openai` or `codex`, as in `v1/messages`, `api/v1/chat/completions` or
  `v1beta/openai/chat/completions`.
- Any other entry is a path after `/p/<provider>/`, which allows it and what is
  below it: `v1/audio` allows `v1/audio/speech` but not `v1/audiobooks`. With a
  method and a space before it, it allows only that method. There are no
  wildcards.

Anything else gets 403 before its body is read, and no account is used. So does a
request with a header such as `X-HTTP-Method-Override`. A query plays no part, and
torii does not look into bodies: a call to `responses` may still name a stored
conversation or file in its own. There is no warning for a provider with `auth = "none"`, nor for
one with `auth = "chatgpt"`, which is held to the Codex paths in any case.

## Readiness and stopping

`GET /readyz` on the port callers use needs no key, reads nothing but the phase
and writes no log line. It answers `200` with the body `ready` while the gateway
serves, and `503` with the body `stopping` once a stop signal has arrived. It
does not look at the database: while the database is away it stays `200`, so
that callers get torii's own `503` instead of a load balancer taking the
instance out. `GET /healthz` stays `200` in every phase in which a connection is
served.

A stop runs through four phases:

| Phase | Begins | `/readyz` | New connections | Requests |
|---|---|---|---|---|
| Serving | once torii listens | `200`, `ready` | taken | served |
| Leaving | first SIGTERM or SIGINT | `503`, `stopping` | taken | served, and every reply on this port carries `connection: close` |
| Finishing | `stop.wait_secs` later | no new connection is taken | refused | those in flight go on |
| Ended | all are done, or `stop.finish_secs` after Finishing began | | | those left are dropped, queued usage is stored as today, exit 0 |

Both waits are the ones in the config in use when the first signal arrives, so a
`torii reload` of `[stop]` applies to the stop that follows. `wait_secs = 0` goes
from Serving to Finishing at once, which with `finish_secs = 3` is the previous
behaviour. A second SIGTERM or SIGINT during Leaving or Finishing drops what is
left at once. The admin socket and the web UI go on serving during Leaving.

The launchd service ships with `ExitTimeOut` of 10 seconds, which is longer than
the default stop but not than a longer `wait_secs` and `finish_secs` together.
Raise `ExitTimeOut` in the plist before you raise the waits, or launchd will
kill the process before the last replies and usage rows are stored.

## Adding accounts and keys

```sh
# The secret is read from stdin, never from the command line.
pbpaste | torii account add my-provider first
torii account add my-provider second < secret-file
torii account add my-provider third    # asks for it; typing is not echoed
torii account list
# ChatGPT takes a sign-in instead of a secret, and needs no config. Press Enter
# and approve it in the browser. The account is called `main`. For a second one
# add a name; signing in again under a name replaces its sign-in.
torii account login openai-codex
torii account login openai-codex second
# On a machine without a browser: prints a code, which you enter at the address
# it shows, on any machine. Only do so for a sign-in you started yourself.
torii account login openai-codex --device-code
torii account order my-provider third second first
torii account disable 1
torii account enable 1        # also ends a cooldown
torii account replace 1       # a new secret, read as `add` reads it
torii account delete 2        # for good; the name can be used again
torii account test 1          # does its secret work? needs `test_path` in the config

# The key is printed once. Only a hash of it is stored.
torii key create nax --providers my-provider --limit day:requests=500
torii key create ci           # --project NAME puts it in a project
torii key create trial --expires 30d       # or up to a date: --expires 2027-03-01
torii key list
torii key edit 1 --label laptop    # also --project, --providers, --all-providers
torii key edit 1 --expires 90d     # or --no-expiry
torii key parallel 1 8        # its own cap on requests at a time; default: the config's
torii key limit 1 day:requests=500 month:cost=20
torii key limit 1             # no rules: clears the limits
torii key uncounted 1 refuse  # stop on use a token or cost limit cannot count
torii key uncounted 1 allow   # the default; allow such use
torii key disable 1
torii key enable 1
torii key replace 1           # a new secret, printed once; the old one stops
torii key delete 2            # for good

torii status                  # each account, today's requests and tokens (UTC), live sessions, quota
torii refused --since 24h     # which keys were refused, why and how often
torii requests --failed       # single requests; also --key, --project, --account
torii health                  # how often each account fails, and how soon it replies
torii alerts test             # runs the command under [alerts] with a test alert
torii alerts check            # tells when torii does not answer; see Alerts
torii usage --by key --since 24h   # key, project, provider, account, model or tag; <n>h or <n>d
```

The `COST_USD` of `torii usage` is worked out from the token counts and the
model's price when a request is stored; a price set later changes no earlier
row. Where the reply says what was billed, that is the cost instead, with or
without a price. OpenRouter's replies do, in the three formats torii reads (not
on an `opaque` route); for a request made with your own provider key there, the
cost includes what that provider bills. It reads:

- a number, such as `1.2345`: the cost of the group;
- the number and `(partial)`: some requests with token counts have no cost, so
  more was used than it says;
- `no price set`: none of the requests with token counts has a cost;
- `-`: there is no cost, and no request reported a token count.

`torii usage` counts all requests of the time, or only some of them:

```sh
torii usage --by key --then model        # a row for each key and model that it used
torii usage --by model --key 3           # only the key with the id 3; also --project NAME,
                                         # --account ID, --provider NAME and --model NAME
torii usage --model -                    # the requests that name no model
torii usage --hide-deleted               # without the usage of deleted keys
torii usage --by tag --since 30d --csv   # comma-separated values, for a spreadsheet
```

`--then` takes what `--by` takes, and the options can be given together. With `--csv` the
cost is the sum of what is known, and the columns `counted` and `unpriced` say how many
requests had token counts and how many of those no cost. A name that a spreadsheet would
take for a formula, as a tag may be, begins with `'` there.

On PostgreSQL the report behind `torii usage` and `torii status` may take 60 s,
where other calls to the database get 5 s.

At a terminal, `key replace`, `key delete` and `account delete` first name what
they are about to change and ask. Anything but `y` or `yes` changes nothing and
exits with 1. `--yes` skips the question. Nothing is asked when stdin is not a
terminal, as in a cron job or a pipe; a script that you start from a terminal
is asked, so give it `--yes`.

A key with an expiry works up to that time and then gets the same 401 as an
unknown one. Days count from now, and a date means its first moment in UTC. The
key stays, with its label and limits: give it a later expiry, or `--no-expiry`,
and it works again. `key replace` keeps the expiry. A reply that is under way at
that time goes on to its end.

`key list` shows the expiry and when the key was last used: the time of its last
request that was not refused, also if no account could answer it, and `-` when
there was none. The web UI also names, under
**Needs attention**, a key that has expired or will within 7 days, and one that
was not used for 30 days.

Account names, key labels and project names are 1 to 64 of `a-z 0-9 . _ -`; a
project name starts with a letter or digit. Changes take effect at once. An
account can be deleted for good, with `torii account delete <id>` or on the
Accounts page of the web UI; disable it instead if you may want it back. torii empties the
stored secret, and no command brings the account back: add a new one.

`key replace` keeps the key's id, label, project, providers, limits and usage,
and leaves a disabled key disabled. To change a key without a gap, create a
second one, move the tool to it, and delete the first later; the new key starts
with no usage against its own limits. A deleted key's label can be used again,
as can a deleted project's name. Their usage stays in the reports, under the
name followed by the id and a mark, such as `app#1 (deleted)`.

The same holds for a deleted account: its name can be used again, for a new
account of the same provider, and both keep their rows in the reports, the
deleted one as `prov/one#1 (deleted)`. A request already under way when it is
deleted finishes, and no new one is sent to it. torii forgets the secret, and
nothing else: the key, or the ChatGPT sign-in, stays valid at the provider until
you revoke it there.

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
`unreadable`, and `serve` logs how many there are. A ChatGPT account whose sign-in
was left by a refresh that did not finish is listed as `stuck` (see
[Refreshing a ChatGPT sign-in](#refreshing-a-chatgpt-sign-in)).

## Account switching

torii stays on the first healthy account, in the order set, so that the
provider's prompt cache keeps being used; a session stays on its own account
(see Sticky sessions below). It moves on only before any byte of the
reply has reached the caller.

An account that rests is tried after those that do not, and one whose own limit is
spent after all others (see [Which account is tried first](#which-account-is-tried-first)).
Neither is left out, so a caller gets a reply while the provider has an enabled account.

| Reply from the provider | Effect |
|---|---|
| 429 or 402 | The account rests for the provider's `retry-after` (at most 1 hour), else 5 minutes, doubling each time up to 1 hour. The next account is tried. A later `retry-after` prolongs a rest that is running, and never shortens it. |
| 401 | A `chatgpt` account first gets one retry (see below). The next account is tried. The first rests (5 minutes, doubling to 1 hour) only if a later account then succeeds. With `disable_revoked` its key is checked. |
| 403 | Passed back unchanged. With `disable_revoked` the account's key is checked; otherwise nothing else happens. |
| 5xx, or no connection | The same account is tried again after 1 second and once more after 2, or after the time a 5xx asks for in `retry-after`, if that is at most 10 seconds. Then it rests 30 seconds and the next account is tried. |
| No headers within the idle timeout, or a connection that is lost before them | The account rests 30 seconds. The request is **not sent again**, as the provider may have done the work and may bill for it. One that is not billed, such as listing models or counting tokens, goes to the next account. With an `idle_timeout_secs` of 10 or less this can also be a connection that takes as long to open. |
| Anything else | Passed back to the caller. |

A provider's `x-should-retry: false` header says not to send the request again with the same
credentials. So a 5xx that has it is passed back at once, with no further try. A 401, 402 or
429 that has it still goes to the next account, as the account did no work: Anthropic sends
the header with the 401 of a key it refuses. Only torii's own mark beside it,
`x-torii-maybe-done: true`, keeps such a reply from another account too.

The two further tries are for the whole request: when the first account took them, the
next ones are tried once each. A tool that sends a failed request again itself can still
have it billed twice. So the reply to a request that may have been done has the header
`x-should-retry: false`, which the SDKs of OpenAI and Anthropic keep to: the 502 below, or
the reply of an earlier attempt. It also has `x-torii-maybe-done: true`, for a torii that
this one stands behind.

A resting account is tried last, not skipped: the healthy accounts come first, in
the order set, then the resting ones, the soonest to be done first. A success
ends an account's rest, unless its request was sent before the 429 or 402 that
the account rests for. So a forwarded request gets a provider's reply whenever
one can be had without doing it twice, and when every attempt fails the caller gets the
last provider reply, unchanged but for that header and the
[id of the request](#the-id-of-a-request).

torii answers a forwarded request itself only:

- 503, when the provider has no enabled account (or none whose stored secret can
  be used), or when the database cannot be reached or used and no account has
  replied yet;
- 502, when no account produced any reply: the provider was unreachable or timed
  out. The message says when the provider may have done the work;
- 400, when the request body could not be read, and 500, when torii's own store
  failed in another way.

When an account has already replied and the database then fails before another
can be tried, the caller gets that reply.

No reply to a caller disables an account. An account is disabled permanently
only by the operator, when its stored secret is unusable, or, if the config asks
for it, when its key is refused (see [A key that is refused](#a-key-that-is-refused)). Rest periods are
kept in memory and end at a restart.

A body larger than 32 MB is sent to one account only, with no retry. So is one
that comes while the kept bodies of other requests take all of
`load.body_memory_mb`.

The headers of a request may take about 64 KB. More are answered with 431 and the
connection is closed.

A 401 from a `chatgpt` account may mean the access token was revoked early, so
the request is sent once more: with a newer sign-in if one has been stored, else
after a refresh, but only when the tokens were obtained more than 10 minutes ago
and no refresh of them failed in the last 30 seconds. The retry needs the body
to be resendable, so a body over the size limit above, or a streamed one, is not
retried. A retry without a reply
counts as in the table above. Otherwise the 401 is
handled as for any account.

### A key that is refused

A caller can have any key refused with a bad request, so a 401 or 403 alone says
little. With `disable_revoked = true` torii finds out by itself:

```toml
[providers.my-provider]
base_url = "https://api.example.test/v1"
test_path = "models"
disable_revoked = true
```

- After a 401 or 403 torii sends a request of its own with the account's key, as
  [`torii account test`](#testing-an-account) does, at most once in 5 minutes for an
  account. The caller does not wait for it.
- If the key works, a rest that the refusal began ends, unless a 429 or 402 has come since. An answer other than 2xx, 401
  and 403 says nothing.
- After three checks in a row that were refused with 401, with no good answer to a caller
  between them, the account is **disabled**, but only if another account of the provider has served a
  request meanwhile. So a fault at the provider that refuses everybody disables nobody,
  and a provider's only account stays in use.
- A key that is refused with 403 may still be good for models, so its account is never
  disabled for that. From the third refused check on it rests, 5 minutes at first and up
  to 1 hour, and other accounts go first.
- With [alerts](#alerts) on, you are told of both.

`torii account replace <id>` gives the account a new key and puts it back in use. So does
`torii account enable <id>` with the old one.

`test_path` must refuse a wrong key. If it accepts any, a revoked one is never noticed.
With `auth = "mirror"` torii does not know which header the provider reads, so a check
tries the key in each of the three it knows:

- Where the key gets a good answer, a made-up one (`torii-made-up-key`) is sent in the same
  header. If that is refused, the key works. If it gets a good answer too, the header says
  nothing, and if it gets another one, neither does the check.
- If one header says nothing and the key is refused in the others, a request without a key
  shows whether the path is open to anybody. Only then does the refusal count.

So a check is up to seven requests, of at most 10 seconds each. Name the header in `auth` if
you know it: then it is one.

What the checks found is kept in memory, by each instance for itself. Disabling the account or a
restart forgets it (another instance does so once it serves a request of that provider
while the account is disabled), and so do 2 hours without another refused check and a change of `base_url`, `auth` or
`test_path`. A version from before this setting does not start with it in the config.

### How full an account is

Some subscriptions and keys have limits of their own at the provider, such as for 5 hours and for a week. Where torii knows
how full they are, `torii status` shows it under `QUOTA`, and so does the page Accounts:

```
5h 30% (15:00), week 82% (4 Jan)
```

That is 30% of the 5 hours used, which begin anew at 15:00 UTC, and 82% of the week, until
4 January. With [alerts](#alerts) on, you are told when `alerts.limit_percent` of one is used.

- **ChatGPT** says it in its replies to Codex, so it is known from an account's first request on,
  without a setting.
- **opencode Go** says it at an address of its own. Name it, and torii asks there for each enabled
  account at the start and every 5 minutes, with the account's key:

  ```toml
  [providers.opencode-go]
  base_url = "https://opencode.ai"
  quota_path = "inference/go/v1/usage"
  ```

  A version from before this setting does not start with it in the config.
- **OpenRouter** says it of the spending limits that apply to a key, with `quota_path = "key"` where
  `base_url` is `https://openrouter.ai/api/v1`. They are shown as `day`, `week`, `month` and, for one that
  never resets, `total`: the fullest where several have the same length. It is not the credit left in the
  OpenRouter account, and a key without a limit shows nothing.

An account is neither rested nor disabled for what comes of asking, and no request is refused or
held up for it. Only the order in which the accounts are tried goes by it; see
[Which account is tried first](#which-account-is-tried-first). When an answer fails, the last numbers stay, and the page says from
when they are once they are 15 minutes old; `torii status --json` always has the time, as `seen`. A limit whose reset has passed is left
out until there is a new number. The numbers are in memory, by each instance for itself, and begin anew
with a new secret or sign-in, with `torii account enable` and with a restart. So does the alert, and
those of a provider whose `base_url`, `auth` or `quota_path` you change are no longer shown.

### Which account is tried first

Where torii knows how full the accounts are, two things go by it.

**A full account is tried last.** An account with a limit at 100% is tried after all others, also
after those that rest, until that limit resets. `torii status` and the page Accounts show it as
`full`, with the time of the reset and the limit:

```
ID  PROVIDER     NAME   STATE  UNTIL                 REASON
1   opencode-go  go-01  full   2027-01-04T00:00:00Z  week limit
```

A conversation that was on it moves to another account. This needs no setting. It ends as soon
as the provider tells a lower number, or when you run `torii account enable`, which forgets the
numbers of the account. ChatGPT tells its numbers only in replies, so a full ChatGPT account stays
`full` until its reset, unless it is tried because no other account answered.

**New conversations can go to the emptiest account.** By default the first account in the order
set takes every request until it fails, and the others only what it cannot take. With

```toml
[providers.opencode-go]
quota_path = "inference/go/v1/usage"
prefer = "emptiest"
```

a request that belongs to no running conversation goes to the account whose fullest limit is the
least used, so the accounts fill evenly. A conversation stays on its account, as before.

- torii changes to another account only when that one is emptier by 10 points of a hundred or
  more, or when the one in use rests or is full. Requests of one account share more of the
  provider's prompt cache.
- An account of which torii knows no number counts as empty, so it is tried: it may have no
  limit, or its numbers come only with a reply, as those of ChatGPT do. Equal accounts are
  taken in the order set.
- `prefer = "emptiest"` needs `quota_path`, or a provider whose accounts sign in to ChatGPT. A
  version from before this setting does not start with it in the config.
- With several instances each chooses for itself, by the numbers it has.

### Refreshing a ChatGPT sign-in

Before a request uses a `chatgpt` account, torii looks at how long its tokens
have left. With more than 5 minutes they are used; otherwise they are refreshed
at the issuer first, and the new tokens are stored before any request sends
them.

- One refresh of an account runs at a time. Requests that need it meanwhile wait
  for it and use its tokens. Instances on one PostgreSQL database share a claim
  for 90 seconds; an instance that waits for another's claim looks again every
  250 ms for up to 30 seconds. A fence that outlasts that wait is not waited for
  again: later requests go on to the next account at once. Before asking the issuer, the holder durably
  fences the exact stored sign-in. This fence does not expire: peers cannot
  select its tokens or take over an unresolved issuer exchange. Ordinary claims
  that have not reached this step still expire after 90 seconds.
- A refresh goes on when its caller leaves.
- A sign-in stored while a refresh is under way wins over it.
- The new tokens are stored and the fence removed in one step.
- When the database refuses the new tokens, the write is tried again every
  second for up to 30 seconds. After that, or when the master key has changed,
  they are dropped and the account must be signed in again.
- A stop waits up to 5 seconds, beside storing the last usage rows, for a
  refresh that has asked the issuer, until its fence is removed too; no refresh
  starts after a stop has begun.
- When the issuer refuses the refresh for good, the sign-in has ended: torii
  records that for every instance, disables the account and tries the next one.
  Every forwarding path also checks process-local refusal memory against the
  exact selected secret; this memory lasts only for this process. The shared
  pre-issuer fence protects peers even if recording the refusal and disabling
  both fail. Each write is tried for 30 seconds in the foreground, then any
  unfinished writes are retried every second in the background while this
  process lives. A replacement sign-in always wins over these writes.
  A crash before the issuer's answer is stored, or an unreleasable fence,
  leaves the sign-in unavailable, even after database recovery; a restart does
  not reconcile it. The account is then listed as `stuck`, and told of by the
  [alerts](#alerts). The fence or refusal
  record stays until a new sign-in replaces the secret; enabling the account
  does not clear it. Run `torii account login <provider> <name>` to recover.
  Requests that selected credentials before fencing may already be in flight.
- When a refresh fails for now (the issuer cannot be reached, answers with an
  error, or the database or another instance's claim is in the way), no other
  refresh of the same tokens is tried for 30 seconds. Tokens that have not yet
  expired are used as they are. Expired ones rest the account for a short
  while and the next account is tried; if none serves the request, the caller
  gets 502.

### Sticky sessions

A provider's prompt cache belongs to an account, so a conversation stays on the
account that last answered it. torii takes the session id from the first of
these request headers that is present and not empty:

`x-opencode-session`, `x-session-affinity`, `x-session-id`, `session_id`,
`x-claude-code-session-id`, `session-id`, `x-client-request-id`

A value longer than 256 bytes, or not visible ASCII, means no session. The
headers are forwarded unchanged, and the body is never read for this.

The account that gives a session a successful reply is tried first for its next
request, unless that account is resting or disabled; then the usual order
applies, and the account that answers takes the session over. A request without
a session follows the usual order.

Bindings are kept with a SHA-256 hash in place of the session id. One ends an
hour after its last successful reply. The `SESSIONS` column of `torii status`
counts those of each account.

On SQLite the bindings are kept in memory, and are lost at a restart. At most
10,000 are kept; the least recently used is dropped first.

On PostgreSQL they are kept in the database, in the table `sessions`, so that
every instance asks the same account first and a conversation keeps its account
across a restart. A binding is written by the instance that gave the reply,
after the reply has gone to the caller. An instance deletes the rows that have
expired, at most once a minute. `torii status` counts the live bindings of every
instance, and a stop waits a second for the last one to be written. Two
instances that open a new conversation at the same moment may use two accounts
once: the first binding stands.

An instance accepts up to 1,024 pending PostgreSQL binding writes, with at
most 64 waiting behind a conversation's current write. At either limit it
skips the new binding and logs a warning at most once a minute. The reply
still goes through, but the next request may use a different account.

Because a binding that has not changed is written again only once it is five
minutes old, one on PostgreSQL can end up to five minutes earlier than an hour
after its last use. On SQLite it ends an hour after it.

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
- A model without a configured price adds nothing toward cost limits, unless the
  reply says what was billed.
- Every forwarded request counts toward a requests limit, also one that no
  account could answer (502, 503). Requests refused before forwarding (see
  below) are not counted, nor is one answered 503 because the database could not
  be used before any account was tried.
- Cost limits round each charge to the nearest trillionth of a dollar before
  summing it. Charges below half that unit round to zero. Reports retain the
  original charges.
- A reached limit answers 429 with `retry-after`.

`key create`, `key limit`, `project create` and `project limit` print two
warnings when they apply:

- `a token or cost limit can under-count when a provider reports no usage; add a
  requests limit`
- `provider <id> has no prices configured, so its usage will not count toward a
  cost limit, except for replies that say what was billed`

Usage parsing accepts up to 8 MB per reply or per event in a stream. If an event
exceeds that size or cannot get memory, parsing resumes with the next event.
The caller still receives the entire stream. Each reply or event
over 64 KB also needs memory, of which all replies together may take half of
`load.body_memory_mb`, and those to one key a quarter of that, but at least 8 MB. Without
it the reply arrives all the same, but its usage is not known. The log says so at most once
a minute, and names one key whose reply found none. If that key has a token or cost
limit, its own or its project's, and other replies to it hold memory, it gets 429 with
`retry-after: 1` until half of its share is free. Two things can still go uncounted: what
it had under way by then, and large replies to a key that holds no memory itself while
other keys, four or more by default, take all of it.
[`uncounted refuse`](#stop-on-uncounted-use) stops a key at such a reply.

`torii usage` shows in `UNKNOWN_USAGE`, and the web UI under "No usage reported", how
many requests may cost money but reported no tokens, such as speech or a stream that
did not say. Token limits miss them, and so do cost limits unless the reply named its
cost. With [`uncounted refuse`](#stop-on-uncounted-use) a token limit stops at such a
request. A cost limit stops at any request that may cost money and has no cost, also
one that reported tokens but whose model had no price. Of requests from before torii
noted which may cost money, the number holds the successful ones of the formats that
report usage.

### Parallel requests

With `[load]` in the config, a key or a project may have only so many requests
under way:

```toml
[load]
parallel_per_key = 64
parallel_per_project = 128
```

A request is under way from when its key was accepted to the end of its reply,
however that comes. One more is answered 429 with `retry-after: 1` and is not
counted anywhere else. The place is taken before the limits above are checked, so
the cap also bounds how far requests at the same moment can overshoot them.

`torii key parallel <id> <n>` and `torii project parallel <name> <n>` set a cap for
that key or project, which holds in place of the config's, be it higher or lower;
`default` goes back. It holds from the next request on, without a reload.

`torii reload` applies a new cap to the requests that come next and ends none that
is under way. Each of several instances counts its own requests, so a key can have
as many times the cap as there are instances.

### Stop on uncounted use

By default, `uncounted` is `allow` on each key and project: missing usage or a
missing price does not stop requests. To stop after use that a token or cost
limit cannot count:

```sh
torii key uncounted 1 refuse
torii project uncounted app refuse
# Return to allowing uncounted use:
torii key uncounted 1 allow
torii project uncounted app allow
```

Each setting applies only to its own token and cost rules, not to those of the
other scope. Without such a rule, `refuse` stops nothing and warns. A project's
setting stops all the keys currently in it; a moved key takes its use along.

A POST sent to at least one account may be billed when it gets a 2xx reply or
when the caller leaves before a reply (recorded as 499). Such a
request is uncounted toward tokens if it has none of the four token counts,
and toward cost if it has no cost, whether because usage or a price is missing.
Listing models and counting tokens (`count_tokens`, `input_tokens` and
`:countTokens` endpoints) never stop a key this way. Other POSTs without usage,
such as speech, images, moderation or file uploads, can.

With `refuse`, a stream the caller cuts before its usage arrives stops the key,
as does an OpenAI chat stream that was not asked for usage. The first uncounted
request still goes through, as do requests already in flight. The next request
gets 429 with `retry-after`. Requests belong to their arrival time, not when
they finish. A stop holds across restarts; PostgreSQL instances see another
instance's use once stored. This is not a hard spending cap.

A stopped key goes on when the window of every stopping rule ends, or when the
operator sets `refuse` again to acknowledge the use and start counting from now.
Requests already in flight before that reset do not stop it when they finish.
Setting `allow` also lets it go on. These changes do not clear reached limits.
`torii key list` and `torii project list` show `allow`, `refuse`, or
`stopped until <time>` in `UNCOUNTED`. The homepage and project page show stops
and recovery commands; the setting is changed only by command, not in the UI.
If stopped-state usage cannot be read in time, those pages say so rather than
claiming nothing is stopped.

For keys used for calls that never report usage, such as speech, use a requests
limit instead of `refuse`. Before enabling `refuse`, replace every older instance
and read [Going back to an older version](#going-back-to-an-older-version): its
first use permanently raises the database's compatibility requirement.

## Web UI

Pages for projects, keys, accounts and usage, on a port of their own. It is off
unless `config.toml` says otherwise, so an upgrade leaves it off:

```toml
[ui]
enabled = true
listen = "127.0.0.1:8061"        # default; loopback only
# In a container, publish its loopback port and opt in to wildcard binding:
# listen = "0.0.0.0:8061"
# allow_non_loopback = true
```

A wildcard listener (`0.0.0.0` or `[::]`) serves pages only for a loopback
`Host`, and `torii ui` therefore prints a `127.0.0.1` link. The wildcard port
must only be reachable from trusted networks. Each opening logs a warning.
A port on which another program already answers at 127.0.0.1 is refused, because
the link would hand that program the code. **On macOS, do not use a wildcard
listener:** there a program that starts later can still take 127.0.0.1 on the same
port, and with it the code. Linux, and so a container, refuses that program.

When a reload changes the address, use a different port too: the new listener
opens before the old one closes, so the same port can be refused. Alternatively,
turn the UI off, then on again.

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
| All projects | the requests, refusals and cost of today, and the accounts that are ready; what needs attention, such as reached limits, uncounted stops, expired and unused keys, many unknown keys and accounts that cannot be used; each project with its keys, requests today and shared limits; makes a project |
| A project | its shared limits, keys, uncounted setting and stops with recovery commands, and usage by model; edits, disables, enables and deletes it; makes, edits, replaces, disables, enables and deletes keys |
| Accounts | each account's state and use today; orders, disables, enables and deletes them |
| Usage | a chart of requests, tokens or cost, and totals, for 24 hours, 7 or 30 days, by project, key, provider, account, model or tag. Of models and tags the 200 most used have a row each, and the others one together; `torii usage` lists all |

The `#5` beside a key or an account is the id that commands take. A limit reads
`unknown of $5` when requests were made and none of them could be counted toward
it.

Adding an account, and giving one a new secret, stay commands: a secret is never
typed into a page. A new or replaced gateway key is shown once. A number on a
page may be 5 seconds old. Everything works without JavaScript except **Copy**,
the question before a new key's page is left, times in your own zone, and the arrow
keys on the chart, whose figures are also in a table below it.

The times that usage is shown for are whole hours or days in UTC, as limits count,
and the last one is not over yet: 7 days are today and the 6 days before. The
`--since` of `torii usage` goes back from the present minute instead, so the two can
differ.

## Single requests

`torii requests` lists the last 50 requests of the last 24 hours, the newest first.
The page **Requests** of the web UI shows the latest 100, and each project links to
its own.

```sh
torii requests --failed --since 7d       # what went wrong this week
torii requests --key 3 --last 200        # or --project NAME, or --account ID
```

`--last` goes up to 1000 and `--since` back to 90 days. `--failed` keeps those with a
status of 400 or more and those whose reply did not end. Of these the column `END` says
`cut` when the status alone would look good: the provider broke off, or the caller left
before the end. A caller that leaves once it has the last event of a stream, as some tools
do, had the whole reply, and so it is not `cut`. A `-` stands for what is not known, such as the tokens of a reply that
did not report any. torii keeps no text of a request or a reply.

A request that torii refused itself is not in the list, as it never reached a provider:
see [Refused requests](#refused-requests).

### The id of a request

Every reply to `/p/<provider>/<rest>` has the header `x-torii-request-id`, also one that torii gives
itself. It finds the request, however old it is, unless `keep_days` has deleted it:

```sh
torii requests --id 3f0c9a4e5b7d41c28a6e0d9f1b2c3d4e
```

`PROVIDER_ID` is what the provider calls the same request, to give to its support. torii
reads it from the reply's `x-request-id` or `request-id`, or else Cloudflare's `cf-ray`,
which opencode's replies have. It keeps the first 128 characters,
and passes the header on as it came. A `-` means that there was no reply, or none of these
in it that torii could keep, or that the request is from before torii kept them. With
`--json` the two are `id` and `provider_request_id`, also in the list without `--id`.

A request is stored when its reply ends, so one under way is not found yet. One that torii
refused before sending it anywhere is not stored: look for its id, `request_id`, in the
[log](#what-is-logged).

Of one torii behind another, the caller gets the id of the outer one, which has the
inner one's as its `PROVIDER_ID`.

## Health of the accounts

When one account fails and the next one serves the request, the caller notices nothing,
and the usage reports name only the second. `torii health` shows both:

```sh
torii health                 # the last 24 hours
torii health --since 7d      # at most 90 days; also --json
```

It counts every request that was sent to an account, by what came of it:

| Column | What it was |
|---|---|
| `QUOTA` | 402 or 429: out of quota, or too many requests |
| `REFUSED` | 401: the account's secret was refused |
| `ERRORS` | a status of 500 or more |
| `NO_REPLY` | the provider was not reached, or did not answer within `idle_timeout_secs` |
| `REJECTED` | another status of 400 or more, which is about the request |
| `UNANSWERED` | before there was a reply, the caller left, its upload broke off or took too long, or torii was stopped |

`FAILED` is the share of the first four among all attempts. `USUAL_MS` and `SLOW_MS` are
the times until the status and headers of a good reply arrive, not until its end, so a
long answer is not a slow one: half of the replies start within the first, and 95 of 100
within the second. They are kept in steps, and right to about a tenth. For a body over
32 MB, which is passed on while it arrives, they include the caller's upload.

One request can be several attempts. A request that torii refused itself is none, and
neither is `torii account test`. An account that was deleted is not shown. The counts are
by the hour, so `--since` begins at a full hour. They are stored once a minute and at a
stop, as those of [refused requests](#refused-requests) are, and kept for 90 days. The
web UI has the same on its page Health.

## Metrics

For a collector such as Prometheus, torii can open one more port:

```toml
[metrics]
listen = "127.0.0.1:8062"
```

It has `GET /metrics`, in the Prometheus text format, and nothing else. It asks for no
key, so an address that other machines reach needs `allow_non_loopback = true` beside
it. If the port cannot be opened, torii says so in its log and serves without it. A
change of the table needs a restart: `torii reload` refuses it.

| Metric | Labels | What it is |
|---|---|---|
| `torii_requests_total` | `provider`, `status` | requests that have ended, as `2xx`, `4xx` and so on, or `left` when the caller left first; those that torii refused too |
| `torii_attempts_total` | `provider`, `account_id`, `came` | requests sent to an account, by what came of them, as in [Health of the accounts](#health-of-the-accounts) |
| `torii_reply_start_seconds` | `provider`, `account_id` | a histogram of the time until a good reply starts |
| `torii_refusals_total` | `reason` | as in [Refused requests](#refused-requests) |
| `torii_account_resting` | `provider`, `account_id` | 1 while an account rests after a failure, for accounts tried since the start |
| `torii_requests_under_way` | | accepted requests whose reply has not ended |
| `torii_body_memory_bytes` | | memory for request bodies, of `load.body_memory_mb` |
| `torii_usage_rows_waiting` | | usage rows that wait for the database |
| `torii_build_info` | `version` | always 1 |

All of it counts from the start of this torii and for this instance only, so give each
of several instances to the collector. A scrape does not ask the database, and still
answers while that is away. The labels are provider ids, account ids and words of
torii's own: no account name, key, project, model or tag.

On a loopback address, only a request whose `Host` names this machine is answered, so
that a page of another site cannot read it through your browser.

On Kubernetes the collector is another pod: set `listen = "0.0.0.0:8062"` with
`allow_non_loopback = true`, and add the port to the `ingress` of the NetworkPolicy in
`deploy/kubernetes/torii.yaml`, from the collector only.

## Testing an account

`torii account test <id>` sends one `GET` with the account's secret and says what came
of it: `works`, or that the secret was refused, the account is out of quota, the
provider was not reached, or gave an answer that means none of these. It exits with 1
unless the account works. Name the path for each provider, below its `base_url`:

```toml
[providers.my-provider]
base_url = "https://api.example.test/v1"
test_path = "models"
```

Choose one that costs nothing **and needs a good key**. A list of models often does, but
some providers give it to anybody, and then every secret seems to work. Try it with a
wrong key first. OpenRouter, for one, has `key` for this, below
`https://openrouter.ai/api/v1`.

A good answer also ends the account's rest. Any other changes nothing: no test that you
ask for disables an account or has it rest. A disabled account can be tested and stays disabled. The
request is not in the ledger, and counts toward no limit.

With `auth = "mirror"` there is no caller whose header the secret could follow: it goes
as `Authorization: Bearer`, or as `x-api-key` when `wire` is `anthropic-messages`. If the
provider reads another header, a good secret is refused, so set `auth`; the answer names
the header that was used. A ChatGPT sign-in cannot be tested, nor an account of a provider
with `auth = "none"`. A version from before this setting does not start
with it in the config.

## Listings for scripts

With `--json`, `key list`, `project list`, `account list`, `account test`, `status`,
`usage`, `refused`, `requests` and `health` print one JSON value and nothing else on stdout; an
empty listing is `[]`. Notes and errors go to stderr, and the exit code is the same as
without it. Times are in UTC, as in `2027-01-15T08:00:00Z`.

```sh
torii requests --failed --json | jq -r '.[] | "\(.at) \(.key) \(.status)"'
```

In `requests`, what is not known is `null`. In `usage`, `cost_usd` is a sum that may lack
some: of the `counted` requests, those that reported tokens, `unpriced` have no cost. So
a `cost_usd` of 0 means nothing was spent only when `unpriced` is 0 too. Fields may be
added later; ignore those you do not know.

## How long usage is kept

For good, unless the config says otherwise:

```toml
[ledger]
keep_days = 400
```

Then torii deletes the ledger rows that are older, when it starts, once an hour and
after a `torii reload` that changes the number, a thousand at a time. A line in the
log says how many. When that fails, as while another program has the database locked, it
is tried again a minute later. A reload that takes the number back ends a run under way. **What is deleted is gone**, but for a backup from before (see
[Backup and restore](#backup-and-restore)): reports no longer count it, and `torii usage` says so when `--since` goes back
further. The newest row of each key stays and is counted, however old it is, so that
the listing still tells when the key was last used.

Give all instances on one PostgreSQL server the same number. Each deletes by its own
from the usage they share, so the shortest one holds for all.

Limits are not touched: 35 days, the least, is more than the longest month. The
clock decides what is old, so see that it is right before you set this.

A row takes about 200 bytes. With SQLite the file does not get smaller; the room is
used for new rows. To make it smaller once, stop torii and run
`sqlite3 ~/.torii/gateway.db VACUUM`. A version from before this setting does not start
with it in the config.

## Refused requests

The gateway answers these itself, without calling a provider (but see the
database, last):

- methods other than GET, POST, PUT, PATCH, DELETE, HEAD and OPTIONS: 405;
- paths with `..` or `.` segments, also with a parameter as in `..;x`, encoded
  slashes or over-encoded characters, doubled slashes or backslashes: 400;
- a gateway key in the path, the query string, or a header that would be
  forwarded: 400;
- a missing, unknown, disabled, expired or deleted key, or one of a disabled
  project: 401. What does not have the form of a gateway key is refused without a look
  at the database, so also while that cannot be reached;
- a provider that the key or its project does not allow, or a path that the
  provider's `allow_paths` does not: 403; an unknown provider: 404;
- more requests at a time than `[load]`, or the key's or project's own cap,
  allows, or a key with a token or cost limit for whose large replies no memory is
  left (see [Limits](#limits)): 429, with `retry-after: 1`;
- a reached limit, or a key or project stopped by uncounted use with `refuse`:
  429, with `retry-after` until its window ends;
- a database that cannot be reached or used, so that a key, a limit or an
  account cannot be read: 503. This can also follow an account that gave no
  reply.

Such an answer is sent at once. When the key was a good one, torii goes on taking
the body and drops it, so that a caller that is still sending gets to read the
answer: for up to 10 seconds and 32 MB, and until it pauses for half a second.

None of these leaves a row in the usage reports. All but those of the gateway's
own database trouble are counted by the hour, and `torii refused` lists them:

| Reason | What it was |
|---|---|
| `unknown_key` | no key, or none that torii knows; all of them together, under `-` |
| `disabled` | the key or its project is disabled |
| `expired` | the key's expiry has passed |
| `forbidden` | a provider or a path that the key may not use |
| `limit` | a limit of the key or its project was reached |
| `uncounted` | the key or its project was stopped by uncounted use |
| `parallel` | too many requests at a time, or no memory left to count the use of large replies |
| `invalid` | a method, path or header that is never forwarded, or no such provider |

The counts are stored once a minute and at a stop, so a crash can lose the last
minute's, and are kept for 90 days. Of several instances, the list holds what the
others have stored.

After 5 bad keys from one address within 60 seconds, each further one from that
address waits 1 second for its 401, until 60 seconds pass without one. At most 8
wait at a time for one address, and any more are answered at once, so that they do
not hold the connections that others need. A valid key is never delayed.

That address is the one the connection comes from. When it is in
`trusted_proxies`, torii reads `X-Forwarded-For` from the right instead, over
all headers of that name, and takes the first address that is not in
`trusted_proxies`; when all are, it takes the leftmost. If the header is missing,
or torii reaches an entry that is not a bare IP address, it takes the address
the connection comes from.

`GET /healthz` and `GET /readyz` need no key; see
[Readiness and stopping](#readiness-and-stopping).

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

## Alerts

torii can run a program of yours when something needs you:

```toml
[alerts]
command = ["/opt/torii/alert"]
limit_percent = 80      # default
```

Run `torii reload`, and then `torii alerts test`, which runs it with a test alert.
`deploy/alerts/` has two to copy: `macos.sh` shows a notification on a Mac, and
`telegram.sh` sends a message to a chat.

torii looks once a minute, at limits every 5 minutes, and less often when reading the
usage takes long: up to once an hour. It tells of:

| `event` | When |
|---|---|
| `provider_not_ready` | a provider has had no working account for 2 minutes |
| `account_not_ready` | an account beside a working one has not worked for 10 minutes, or torii disabled it, as after a ChatGPT sign-in has ended |
| `provider_ready`, `account_ready` | one of those works again |
| `limit_near`, `limit_reached` | a key or project has used `limit_percent` of a limit, or all of it; each once in the limit's day, week or month |
| `quota_near` | an account has used `limit_percent` of a limit it has at the provider; once until that resets, or is raised if it never does (see [How full an account is](#how-full-an-account-is)) |
| `limits_unreadable` | the limits of a key or project cannot be read, so its requests fail |
| `stopped` | a key or project was stopped by uncounted use |
| `key_expires`, `key_expired` | a key expires within 7 days, or has expired |
| `unknown_keys` | 20 or more requests came with a key that torii does not know, in this hour and the one before |
| `held_back` | how many alerts were not told, as there were more than 20 in an hour |

An account does not work while it rests, is `stuck` or its secret cannot be opened, and when 3 or
more of its requests failed since its last good answer: with 401, 402, 429 or a status
from 500, or with no answer. So a revoked key is told of once it was used three times,
unless the provider refuses it with another status, such as 403. torii may still show
such an account as active, and goes on trying it. What you disabled yourself is not told.
An account that only stopped resting is not yet said to work again: it must have
answered a request. A new account, and one that you enabled or gave a new secret, counts
as working until it fails.

The program gets one JSON object on its stdin:

```json
{"event":"limit_near","text":"Key laptop in default has used 80% of its limit of 500 requests a day.","time":"2027-01-15T14:20:00Z","key":"laptop","project":"default","limit":"day:requests=500"}
```

`text` is a sentence to show as it is; `provider`, `account`, `key`, `project` and `limit`
are there when the alert is about one. No secret is in it, and nothing from a request.
There may be more events and fields later.

It is run without a shell, one alert at a time. If it takes longer than 10 seconds, it is
ended with all that it started. Of torii's environment it gets `PATH` and `HOME` only. What it
prints is not kept. When it cannot be run or ends with another code than 0, the log says
so, and the alert is tried again for as long as what it tells of lasts: after 1, 2, 4 and 8
minutes, and then every 15. What is over by then is not told. Another alert that comes
meanwhile, or another `command` in the config, is tried at the next look. torii refuses to run a program that other
users of the machine may change, or whose folder, or one above it, they may; this is not
checked for a script that is given as an argument.

Which alerts were told is not stored: after a restart those that still hold are told once
more. Of several instances, each tells what it sees, so give only one of them `[alerts]`.

#### When torii is down, or a backup is missing

torii cannot tell you that itself. `torii alerts check` can: it looks once from outside,
runs the same program under `[alerts]`, and ends. With the launchd service,
`deploy/install-service.sh` runs it every 5 minutes:

```sh
deploy/install-service.sh check-on ~/torii-backups   # or without a folder: only torii
deploy/install-service.sh check-off                  # no more of it
torii alerts check --backups ~/torii-backups         # one look now
```

| `event` | When |
|---|---|
| `torii_down` | `GET /readyz` on the address of the config did not answer with `ready` for 30 seconds |
| `backup_missing` | two checks in a row found no backup from the last 26 hours in the folder, or could not read it |
| `torii_up`, `backup_made` | that is over |

Each is told once, and again every 24 hours while it lasts. What was told is kept in
`alerts-check.json` in the torii home, which also holds the program and the address of the
last config that could be read: a broken config can be why torii is down. When the program
fails, the next check tries again. When the file cannot be written, as on a full disk, each
check tells what is wrong then. The job writes only what failed, to
`~/.torii/logs/check.log`.

- A torii that you stop yourself is told too, unless you run `check-off` first.
- A Mac that is switched off at 03:30 makes no backup that day, which is told. One that
  sleeps makes it on waking up.
- Nothing is told while the Mac is off, sleeps or nobody is signed in. Only another
  machine can notice that.
- `/readyz` does not look at the database, so a database that is away is not noticed.
- Before you go back to a version without this command, run `check-off`.

On Linux, run the command from cron or a systemd timer, as the user of torii.

A version from before alerts does not start with `[alerts]` in the config.

## What is logged

The log goes to stderr, or to the file named in `TORII_LOG_FILE`. The launchd
service uses `~/.torii/logs/torii.log`. When a line would make that file larger
than 10 MB it becomes `torii.log.1`, the one before it `torii.log.2`, and so on:
five are kept, so the log takes at most 60 MB. While the file cannot be written,
the log goes to stderr and torii serves on. While a full one cannot be moved, for
which torii must be allowed to write to its folder, it grows, and stderr says so
once. Give each torii a file of its own, and no link: that would be moved.
What ends a start, such as an error in the config, is on stderr in any case; for
the service that is `~/.torii/logs/torii.err.log`. A `torii.err.log` from before
`TORII_LOG_FILE` keeps its old lines; empty it if you do not need them.

One line for each request to `/p/<provider>/<rest>`, with these
fields and no others (a bare `/p/<provider>` or `/p/<provider>/` matches no
route: it gets an empty 404 and no line):

`request_id`, `key_id`, `provider`, `account_id`, `wire`, `status`, `latency_ms`, `attempts`

A field with no value is left out: a refused request has no `account_id`, one
with a bad key has no `key_id`, and `provider` appears only when it is a
configured one. `attempts` is how often the request was sent, to one account or several.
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
`callers` or `web UI` and the number. Neither `GET /healthz` nor `GET /readyz`
writes a line.

The line written when `serve` starts listening names the database, `sqlite` or
`postgresql`, never its address, and the version of torii.

The ledger holds one row for each forwarded request (see [Limits](#limits) for
what is not counted): time, key id, tag, provider, account id, wire, model (as
the reply names it), status, latency, whether the reply completed, input,
output, cache read and cache write tokens, cost, and the id of the request, torii's
and the provider's. Unknown counts and costs
are left empty, not zero. It never holds bodies, keys or secrets.

## Tests

```sh
cargo test                  # on SQLite
scripts/test-postgres.sh    # on PostgreSQL; needs Docker
scripts/test-systemd.sh     # the plain Linux example; needs Docker
scripts/test-compose.sh     # the Docker Compose example; needs Docker
scripts/test-kubernetes.sh  # the Kubernetes example; needs Docker, kind, kubectl
```

The first script starts a PostgreSQL server in a container of its own, runs
`cargo test` with any arguments you give it, and removes the container.
`scripts/test-systemd.sh` runs the systemd example in a privileged container
with systemd as its first process, and removes what it made.
`scripts/test-compose.sh` does the same for the Docker Compose example,
without systemd. `scripts/test-kubernetes.sh` runs the Kubernetes example in a
cluster of its own made with `kind`, and removes the cluster and what it made.

## Uninstall

```sh
deploy/install-service.sh uninstall
```

This stops the service, and the daily backup and the check if they are on, and removes their
plists and the installed binary. Backups stay. The home
directory is left in place. With SQLite, delete it to remove the keys, accounts
and ledger.

With PostgreSQL they are in the database on the server, but the home directory
still holds `master.key`, without which the account secrets in that database
cannot be opened (see [A lost key](#a-lost-key)). Copy the key somewhere safe
before you delete the directory:

```sh
(umask 077; cp ~/.torii/master.key ~/torii-master.key.copy)
```
