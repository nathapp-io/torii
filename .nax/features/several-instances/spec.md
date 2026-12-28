# SPEC: Several instances and packaging

## Summary

Let two or more torii instances run on one PostgreSQL database behind a load balancer, and let each be replaced by a new version without refusing a request or cutting a stream. torii learns to say when it is ready and when it is about to stop, to take the caller's address from proxies the operator names, and to keep a conversation on one account across instances. A container image and tested examples for plain Linux, Docker Compose and Kubernetes show how to run it that way.

## Motivation

Keys, projects, limits and usage are already shared through PostgreSQL, but a second instance does not yet help an upgrade:

- A load balancer cannot tell that an instance is about to stop. A stop signal closes the port at once, so requests that were on their way are refused.
- Replies in flight get 3 seconds after a stop signal, which cuts longer streams.
- Each instance remembers for itself which account answered a conversation. Two instances can keep one conversation on two accounts, and the provider's prompt cache is lost on every switch.
- Behind a proxy every caller has the proxy's address, so five bad keys from one caller slow the refusals of all.
- There is no container image, and no example of a setup in which an upgrade is safe.

## Design

### Approach

Applies to: background.

Instances share nothing but the database. They are replaced one at a time: the instance says it is not ready, the load balancer stops sending to it, it finishes what it has, it exits, and the new version starts. Handing a port from one process to the next was rejected, because it does not work across machines or containers. Every new setting keeps today's behaviour until it is set.

### Integration: settings (US-001)

This story changes these shapes. A baseline is stated only to locate the code; it is never the interface to implement.

- **`Config`**, `src/config.rs`. Baseline: `listen`, `ui`, `providers`. Target: also `stop: StopConfig` and `trusted_proxies: TrustedProxies`.
- **`Changes`**, `src/live.rs`. Baseline: `added`, `changed`, `removed`, `ui`. Target: also `settings: Vec<String>`, with `#[serde(default)]`, holding the names of the changed settings that belong to no provider.
- **`Setup`**, `src/setup.rs`. Baseline: `home`, `database`, `master_key_file`. Target: also `config_file: Option<PathBuf>`.

`src/config.rs` is close to the limit of 400 lines, so the new types and their parsing go into `src/config/stop.rs` and `src/config/proxies.rs`.

`Pending::commit` in `src/live.rs` puts a config in use only when `Changes` is not empty or `ui` differs, so a changed setting must appear in `Changes::settings`.

### Settings (US-001)

```toml
# Proxies whose X-Forwarded-For is believed. Addresses or networks. Default: none.
trusted_proxies = ["192.0.2.10", "198.51.100.0/24", "2001:db8::/32"]

[stop]
wait_secs = 10      # default 0, at most 3600
finish_secs = 3600  # default 3, from 1 to 86400
```

```rust
pub struct StopConfig { pub wait: Duration, pub finish: Duration }
```

`TrustedProxies` offers `contains(&self, address: IpAddr) -> bool`. An IPv4 address written as an IPv4-mapped IPv6 address is the same address as the IPv4 one, on both sides of the comparison. A network whose host bits are set, such as `198.51.100.7/24`, is refused.

An error names the setting and what is allowed, and never repeats the value.

Both settings are taken over by `torii reload`. `torii reload` prints one line for them, after the lines for providers and before the line for the web UI: `settings: stop, trusted_proxies`, with only the names that changed, in this order.

`TORII_CONFIG_FILE` names the config file for `torii serve` and for later reloads. Without it, or when it is empty, the file is `config.toml` in the home directory, as today. A container can then mount its config read-only outside the home directory.

### Stopping (US-002)

`GET /readyz` on the port callers use needs no key and is not logged.

| Phase | Begins | `/readyz` | New connections | Requests |
|---|---|---|---|---|
| Serving | once torii listens | 200, body `ready` | taken | served |
| Leaving | first SIGTERM or SIGINT | 503, body `stopping` | taken | served, and every reply on this port carries `connection: close` |
| Finishing | `wait_secs` later | none is taken | refused | those in flight go on |
| Ended | all are done, or `finish_secs` after Finishing began | | | those left are dropped, queued usage is stored as today, exit 0 |

- `wait_secs = 0` goes from Serving to Finishing at once, which with `finish_secs = 3` is today's behaviour.
- Both values are taken from the config in use when the first signal arrives.
- A second signal in Leaving or in Finishing drops what is left at once, as a second signal does today.
- `/readyz` does not look at the database. While the database is away it stays 200, so that callers get torii's own 503 rather than none from a load balancer with no instance left.
- `/healthz` stays 200 in every phase in which a connection is served.
- The admin socket and the web UI go on serving during Leaving.

`serve_with` in `src/lib.rs` runs the phases; `server::run` in `src/server.rs` already ends connections gracefully when its `stopped` turns true and drops them when `expired` does. The new code goes into a module of its own, `src/stopping.rs`. The web UI's own time to end its connections stays 3 seconds: `src/ui/port.rs` goes on using `DRAIN_DEADLINE` from `src/lib.rs`, which no longer sets how long replies may take.

### The caller's address (US-003)

`handle` in `src/proxy/mod.rs` takes the peer's address from `ConnectInfo` and gives it to `Slowdown::failed`. It gives the caller's address instead, found in this order:

1. The peer is not in `trusted_proxies`: the peer's address. `X-Forwarded-For` is not read.
2. Otherwise all `X-Forwarded-For` values are joined in the order received and read from the right. Entries in `trusted_proxies` are skipped. The first other entry is the caller.
3. An entry that is not a bare IP address, reached before a caller was found, ends the search with the peer's address.
4. Every entry is trusted: the leftmost one. No header, or an empty one: the peer's address.

The slowdown is the only use of the caller's address. It is not logged, stored or sent anywhere.

These request headers are never sent to a provider, whether or not `trusted_proxies` is set: `forwarded`, `x-forwarded-for`, `x-forwarded-host`, `x-forwarded-port`, `x-forwarded-proto`, `x-real-ip`, `x-client-ip`, `x-cluster-client-ip`, `true-client-ip`, `cf-connecting-ip`. They are removed in `filter_request_headers` in `src/proxy/forward.rs`.

### Shared conversations (US-004)

On PostgreSQL the account that answered a conversation is kept in the database, so that every instance asks the same one first. On SQLite it stays in memory, as today.

PostgreSQL step 3, appended to `MIGRATIONS` in `src/store/postgres/schema.rs`. It only adds, so `oldest_compatible` stays 2 and the previous version goes on working beside the new one:

```sql
CREATE TABLE sessions (
    provider   TEXT   COLLATE "C" NOT NULL,
    session    BYTEA  NOT NULL,
    account_id BIGINT NOT NULL,
    used_at    BIGINT NOT NULL,
    PRIMARY KEY (provider, session)
);
CREATE INDEX sessions_by_use ON sessions (used_at);
```

`session` is the SHA-256 that `SessionKey` holds; the id itself is never stored. `used_at` is milliseconds since 1970 by the writing instance's `Clock`. A row whose `used_at` is an hour old or more counts as absent.

The methods of `Pool` in `src/pool.rs` that change:

- **`candidates`**. Baseline: `candidates(provider, session: Option<&SessionKey>)`. Target: `candidates(provider, bound: Option<i64>)`, still async and with the same result.
- **`bound`**, new: `bound(provider, session: &SessionKey) -> Option<i64>`, async. It gives the account the conversation is bound to. `attempt::run` in `src/proxy/attempt.rs` calls it once for each request that has a session, and hands the result to `candidates` and to `bind`.
- **`bind`**. Baseline: `bind(provider, session, account_id)`. Target: `bind(provider, session, read: Option<i64>, account_id)`, still not async. `read` is what `bound` gave this request. `bind` reads the `Clock` before it returns, and that time is the one used for `used_at`, for expiry and for the 5 minute rule, however late the write runs.
- **`session_counts`**. Baseline: `session_counts() -> HashMap<i64, u64>`. Target: async, and it can fail with a `StoreError`.
- **`settled`**, new: `settled(within: Duration) -> bool`, async. It waits until every write this instance has begun has ended, and says whether that happened in time.

**Reading.** `candidates` puts the bound account first, unless it is resting on this instance or disabled, as today.

**Writing.** After a successful reply, `bind` compares `read` with the row:

| The row now | What is written |
|---|---|
| absent or expired | the account that answered |
| still names the account that was read | the account that answered, if it differs; otherwise only `used_at`, and only when that is 5 minutes old or more |
| names another account | nothing: another request has moved the conversation since, and that move stands |

The check and the write are one SQL statement, so that two instances cannot both win.

**The reply does not wait for the write.** It runs in the background. Until it has ended, `bound` on this instance gives the account that is being written. Writes for one conversation run one after the other, in the order of the `bind` calls. `torii status` counts the live rows of every instance, and first calls `settled` with 1 second. `serve_with` calls it with 1 second before it returns, beside the storing of usage, so that the last binding before an upgrade is not lost.

Because an unchanged binding is written again only after 5 minutes, one on PostgreSQL can end up to 5 minutes earlier than an hour after its last use. On SQLite it ends an hour after it, as today. The README says so.

**Cleaning up.** An instance deletes expired rows with a write of its own, at most once a minute.

### Web UI on another address (US-005)

A container cannot be reached on its own loopback address. `[ui] allow_non_loopback = true` lets `ui.listen` be on every address, `0.0.0.0` or `[::]`, beside the loopback addresses. The default is `false`, and then such an address is refused as today, with today's message. One particular address that is not loopback is refused in both cases: the page is only served to a `Host` that names loopback, so nobody could use it there.

- **`UiConfig`**, `src/config.rs`. Baseline: `enabled`, `listen`. Target: also `allow_non_loopback: bool`. The type and the function `ui()` may move to `src/config/ui.rs` to keep `src/config.rs` under 400 lines.
- When the open port is on every address, torii logs one warning each time it opens it: `the web UI listens beyond this machine; only let trusted networks reach it`.
- The guard in `src/ui/guard.rs` stays as it is: only a `Host` that names loopback is served. The port is meant to be published on the loopback address of the container's host.
- `torii ui` prints a link to `127.0.0.1` with the port the web UI is open on when the port is on every address, because no other host is served. The `ssh` line names the same address.
- A reload opens the new port before it closes the old one. On Linux it is therefore refused, with today's message, when it changes only the address and not the port. The README says to change the port too, or to turn the UI off and on.

### The image (US-006)

`Dockerfile` at the root of the repository, with a `.dockerignore`:

- The build stage is `rust:1-bookworm` and runs `cargo build --release --locked`. The final stage is `gcr.io/distroless/cc-debian12:nonroot`, which has CA certificates, no shell, and user 65532.
- `ENTRYPOINT ["/usr/local/bin/torii"]` and `CMD ["serve"]`, so that `docker exec <container> torii status` works.
- `TORII_HOME=/var/lib/torii/home`. `/var/lib/torii` belongs to user 65532. torii makes the home directory itself, because it must own the directory to restrict it.
- Port 8060 is exposed. The image holds no config: one that listens on `0.0.0.0:8060` is mounted and named by `TORII_CONFIG_FILE`.

`scripts/test-image.sh` builds the image, checks it and removes what it made.

### Rules for the examples (US-007, US-008, US-009)

- `wait_secs = 10` and `finish_secs = 3600`. The time after which the platform kills a stopping instance is 3700 seconds, which is longer than both and the storing of usage together.
- The master key and the database address come from files, through `TORII_MASTER_KEY_FILE` and `TORII_DATABASE_URL_FILE`. No example holds a usable secret.
- The operator adds TLS in front, a PostgreSQL server and backups. The README says so.
- Each instance protects a new secret from being sent to a provider's old address only against its own reloads. The README therefore says: when a provider's `base_url` or `auth` changes, change the config of every instance and run `torii reload` on each, and only then `torii account replace`.
- Each example has a test script under `scripts/` that starts it, sends requests, replaces the instances while requests run, and removes all it made, also when it fails. A test script may shorten the waits and add a fake provider. It exits 0 when every check holds, and otherwise 1 after printing the check that failed on stderr. It calls no real provider.

### Rules for the proxy (US-007, US-008)

The proxy is HAProxy 3.2, because it asks each instance for `/readyz` itself. Its configuration:

- checks `GET /readyz` every second, takes an instance out after 1 failure and in after 2 successes;
- never retries a request and never sends it to a second instance, since a provider may have acted on it;
- passes replies on as they arrive, and allows a silent stream 1 hour;
- replaces any `X-Forwarded-For` the caller sent with the caller's address;
- closes idle connections to torii after 60 seconds, sooner than torii's 120.

torii's `trusted_proxies` in the example names the proxy.

### Replacing instances (US-007, US-008)

`replace.sh` replaces both instances, the second only after the first:

1. The other instance must answer `/readyz` with 200. If not, nothing is changed and the script fails.
2. The instance gets the new version and is restarted, which waits until the old one has finished.
3. Its `/readyz` must answer 200 within `READY_SECS`, by default 60. If not, the instance is put back on the version it had, is restarted, and the script fails without touching the other instance. A restart command that itself fails counts as not ready. After going back, the script waits until the restored instance is ready, `READY_SECS` at most, and then `SETTLE_SECS`, before it ends.
4. The script then waits `SETTLE_SECS`, by default 5, before it goes on to the other instance. The proxy takes an instance in only after 2 successes one second apart, so without this wait it could be left with none.

An instance that crashes during the upgrade is restarted by its platform with the version it was on.

### CLI Behavior: replace.sh (US-007, US-008)

- Exit 0: both instances run the new version. Exit 1: they do not. Exit 2: wrong usage.
- stdout: one line for each step, such as `a: ready on 0.2.0`. stderr: why it failed, and the usage text.
- The scripts work with bash 3.2 and the BSD tools of macOS as well as with Linux, because their tests run on both.

### Plain Linux (US-007)

`deploy/systemd/` holds `torii@.service`, `torii.toml`, `haproxy.cfg` and `replace.sh`.

- `torii@a` and `torii@b` have a home directory each, `/var/lib/torii-a` and `/var/lib/torii-b`, a config each, `/etc/torii/a.toml` and `/etc/torii/b.toml`, and listen on `127.0.0.1:8071` and `127.0.0.1:8072`. The unit names the config in `TORII_CONFIG_FILE`. They run as a user without rights of its own. They restart when they crash, without a limit on how often (`StartLimitIntervalSec=0`), so that a version that does not start cannot block the way back.
- Versions are kept as `/opt/torii/versions/<version>/torii`. `/opt/torii/a` and `/opt/torii/b` are links to a version's directory, and the unit starts `/opt/torii/%i/torii`.
- `replace.sh <version>` moves the links. `TORII_ROOT` replaces `/opt/torii`, so that a test can run the script on a directory of its own.

`scripts/test-systemd.sh` runs the example in one privileged container with systemd as its first process, so that it needs Docker and not a Linux machine.

`scripts/examples/provider.py` is the fake provider of all example tests, and `scripts/examples/steady.py` sends steady requests and one long stream, and exits 1 when any was refused or cut. Both use only Python's standard library, version 3.9 or later.

### Docker Compose (US-008)

`deploy/compose/` holds `compose.yaml`, `example.env`, `torii.toml`, `haproxy.cfg` and `replace.sh`.

- Services: `torii-a`, `torii-b`, `proxy` and `db`. Only the proxy's port is published, on `127.0.0.1:8060`, and the web UI's port of `torii-a`, on `127.0.0.1:8061`.
- Both torii services name the mounted config in `TORII_CONFIG_FILE`. It listens on `0.0.0.0:8060`, and turns the web UI on with `listen = "0.0.0.0:8061"` and `allow_non_loopback = true`.
- Each service has a fixed address in the network of the example. The proxy looks names up only when it starts, and a service that was made anew could otherwise get another address. `trusted_proxies` holds the proxy's address.
- `db` speaks no TLS inside this network, so the torii services set `TORII_DATABASE_ALLOW_PLAINTEXT=true`. The README says to use TLS for a database elsewhere.
- The master key and the database address are files of the host, mounted read-only. User 65532 must own the master key, with mode 0400: torii refuses one that others can read. The README shows the commands, and `scripts/test-compose.sh` sets the owner from a short-lived container, so that it needs no root on the host.
- `.env` holds `TORII_A_IMAGE` and `TORII_B_IMAGE`. `replace.sh <image>` changes one at a time and recreates that service only.
- The script asks for `/readyz` from inside the proxy's container.

### Kubernetes (US-009)

`deploy/kubernetes/torii.yaml` holds a ConfigMap, a Deployment, a Service and a PodDisruptionBudget.

- 2 replicas; a rolling update takes none away before a new one is ready (`maxUnavailable: 0`, `maxSurge: 1`). The PodDisruptionBudget keeps 1.
- Readiness asks `/readyz`, liveness `/healthz`. The ConfigMap is mounted read-only and named by `TORII_CONFIG_FILE`.
- An `emptyDir` is mounted on `/var/lib/torii`, not on the home directory itself, which torii must make and own. The pod has `fsGroup: 65532`, and the Secret is mounted with `defaultMode: 0440`, because torii refuses a master key that others can read. The root file system is read-only, no privilege can be gained, and all capabilities are dropped.
- The Secret `torii` with the keys `master-key` and `database-url` is made by the operator. The README shows the command.

`scripts/test-kubernetes.sh` runs the example in a cluster of its own, made with `kind`, with PostgreSQL and the fake provider in it. The script keeps the cluster's access file in a temporary directory of its own and never reads or changes the operator's `~/.kube/config`.

### Failure Handling (US-001, US-002, US-003, US-004)

Each row belongs to the story it names; the others only need to know it.

| Story | What goes wrong | What happens |
|---|---|---|
| US-001 | `TORII_CONFIG_FILE` names a file that cannot be read | `torii serve` exits 1 and names the path, as for the file in the home directory |
| US-001 | A reload finds an invalid `[stop]` or `trusted_proxies` | nothing is applied, as for any invalid config |
| US-002 | The database is away while torii is Serving | `/readyz` stays 200, requests get torii's 503 |
| US-003 | `X-Forwarded-For` holds something that is not an address | the peer's address is used |
| US-004 | The conversation's row cannot be read | the request goes on as if there were none, and the failure is logged as other store failures are |
| US-004 | The conversation's row cannot be written | the reply is not affected, and the failure is logged as other store failures are |
| US-004 | `torii status` cannot read the table `sessions` | the command fails with torii's message about its database, as when any other table cannot be read |

## Out of Scope

- TLS in torii: it speaks plain HTTP, and the operator puts TLS in front.
- Publishing the container image to a registry, and releasing binaries.
- Making PostgreSQL or the load balancer survive a failure.
- Handing the listening port from one process to another on one machine.
- Sharing which accounts rest between instances: each instance learns it by itself.
- Protecting a replaced secret from another instance that has not reloaded yet; the README tells the operator the order.
- Sharing web UI sign-in codes and sessions between instances.
- Limiting a key exactly across instances: requests in flight at the same moment can pass a limit, as they can on one instance.
- A cap on the number of rows in the PostgreSQL table `sessions`; rows end an hour after their last use.
- Adding a load balancer or an autoscaler to the Kubernetes example.
- US-003 only: reading the `Forwarded` header, and proxies that add a port to an address in `X-Forwarded-For`.
- US-004 only: moving the bindings held in memory by a SQLite gateway to PostgreSQL.
- US-004 only: two requests that open a new conversation on two instances at the same moment may use two accounts once; the first write stands.

## Stories

1. **US-001: Settings for stopping, proxies and the config file** — no dependencies. The new settings are read, checked, reloaded and reported. The README's config reference and `config.example.toml` describe them.
2. **US-002: Ready and leaving** — depends on US-001. `/readyz` and the phases of a stop. The README describes them, and says that the launchd service's `ExitTimeOut` of 10 seconds must be raised before the waits are.
3. **US-003: The caller's address behind a proxy** — depends on US-001. The README's section on refused requests describes it.
4. **US-004: Conversations keep their account across instances** — no dependencies. The README's section on sticky sessions describes it. Comments that say several instances are not supported, such as the one in `src/pool/written.rs`, are brought up to date.
5. **US-005: Web UI beyond loopback** — no dependencies. The README's section on the web UI describes the setting and its risk.
6. **US-006: Container image** — depends on US-001 and US-005. The README says how to build and run it.
7. **US-007: Example for plain Linux** — depends on US-002, US-003 and US-004. The README has a section on several instances with this example, and its section on databases no longer says that several instances are not supported.
8. **US-008: Example for Docker Compose** — depends on US-004, US-006 and US-007. The README's section on several instances gains this example.
9. **US-009: Example for Kubernetes** — depends on US-006 and US-007. The README's section on several instances gains this example.
10. **US-010: The examples are tested on GitHub** — depends on US-006, US-007, US-008 and US-009. It only changes CI configuration, which no test loads, so it has no tests of its own.

### Context Files

**US-001**

- `src/config.rs` — how settings are parsed and refused without repeating a value
- `src/live.rs` — `Changes`, `Pending::commit` and `changes()`, which names every field
- `src/cli/reload.rs` — the lines `torii reload` prints
- `src/setup.rs` — how variables are read
- `tests/reload.rs` — tests of a reload from end to end

**US-002**

- `src/lib.rs` — `serve_with`: the signals, the listeners and the end
- `src/server.rs` — `run`: graceful end and dropped connections
- `src/main.rs` — which signal does what
- `tests/shutdown.rs` — tests of a stop with a reply in flight
- `tests/common/listening.rs` — `Served`, a real `torii serve` process

**US-003**

- `src/proxy/mod.rs` — `handle` and `slow_down`
- `src/proxy/forward.rs` — `filter_request_headers`
- `src/proxy/slowdown.rs` — what the address is used for
- `src/config/proxies.rs` — created by US-001, used here
- `tests/hygiene.rs` — `repeated_bad_keys_are_slowed`

**US-004**

- `src/pool.rs` — `candidates`, `bind` and `session_counts`
- `src/proxy/attempt.rs` — `run`, which asks the pool and binds
- `src/store/postgres/schema.rs` — the rules for a new step
- `src/store/postgres/accounts.rs` — how a call to PostgreSQL is written
- `tests/switching/sticky.rs` — the behaviour that must hold on both databases

**US-005**

- `src/config.rs` — `ui()`, which refuses other addresses
- `src/ui/port.rs` — where the port is opened, at start and by a reload
- `src/cli/ui.rs` — the link that is printed
- `src/ui/guard.rs` — which `Host` is served
- `tests/ui_port.rs` — tests of the port from end to end

**US-006**

- `scripts/test-postgres.sh` — the style of a script that starts a container and removes it
- `config.example.toml` — the settings a config can hold
- `src/paths.rs` — what torii does to its home directory

**US-007**

- `src/config/stop.rs` — created by US-001; the settings the example uses
- `scripts/test-postgres.sh` — the style of a script that starts a container and removes it
- `deploy/install-service.sh` — the style of an install script here
- `README.md` — where the example is described
- `tests/admin_cli.rs` — running the `torii` binary from a test

**US-008**

- `deploy/systemd/replace.sh` — created by US-007; the steps to keep the same
- `deploy/systemd/haproxy.cfg` — created by US-007; the proxy's rules
- `scripts/examples/provider.py` — created by US-007
- `scripts/examples/steady.py` — created by US-007
- `tests/examples.rs` — created by US-007; the tests of an example's config and script

**US-009**

- `Dockerfile` — created by US-006
- `scripts/test-image.sh` — created by US-006
- `scripts/examples/provider.py` — created by US-007
- `scripts/examples/steady.py` — created by US-007

**US-010**

- `.github/workflows/ci.yml` — the jobs there are

### Creates

**US-001**

- `src/config/stop.rs` — `StopConfig` and its limits
- `src/config/proxies.rs` — `TrustedProxies`

**US-002**

- `src/stopping.rs` — the phases of a stop and `/readyz`
- `tests/leaving.rs` — a stop seen from outside

**US-003**

- `src/proxy/caller.rs` — finds the caller's address

**US-004**

- `src/store/sessions.rs` — the store's side of the bindings
- `src/store/postgres/sessions.rs` — their SQL
- `src/pool/shared.rs` — the bindings on PostgreSQL and the writes under way
- `tests/two_instances.rs` — two gateways on one database

**US-006**

- `Dockerfile` — the image
- `.dockerignore` — what the build does not need
- `scripts/test-image.sh` — builds and checks it

**US-007**

- `deploy/systemd/torii@.service` — the unit of one instance
- `deploy/systemd/torii.toml` — the config of one instance
- `deploy/systemd/haproxy.cfg` — the proxy
- `deploy/systemd/replace.sh` — replaces both instances
- `scripts/test-systemd.sh` — runs the example
- `scripts/examples/provider.py` — the fake provider
- `scripts/examples/steady.py` — steady requests and one stream
- `tests/examples.rs` — the example configs and `replace.sh`

**US-008**

- `deploy/compose/compose.yaml` — the services
- `deploy/compose/example.env` — the images and nothing secret
- `deploy/compose/torii.toml` — the config of both instances
- `deploy/compose/haproxy.cfg` — the proxy
- `deploy/compose/replace.sh` — replaces both instances
- `scripts/test-compose.sh` — runs the example

**US-009**

- `deploy/kubernetes/torii.yaml` — the example
- `scripts/test-kubernetes.sh` — runs the example

### Modifies

**US-001**

- `src/live/tests.rs` — the test that compares a reload with a whole `Changes { added, changed, removed, ui }` no longer compiles once `Changes` has the field `settings`. New invariant: the same literal with `settings` empty, since that reload changes providers only.
- `tests/common/command.rs` — `VARIABLES` lists what `torii()` removes from a child's environment. New invariant: it also lists `TORII_CONFIG_FILE`, so that the tests' own environment cannot name a config.

**US-004**

- `src/pool/tests.rs` — `a_bound_account_goes_first_unless_it_is_resting_or_disabled` gives a session to `candidates` and calls `bind` with three arguments. New invariant: it asks `bound` first and hands the result to `candidates` and to `bind`; the order of accounts it asserts stays the same, on both databases. Other calls pass `None` and compile unchanged.
- `tests/postgres.rs` — `a_newer_database_opens_while_marked_compatible` marks the schema as version 3 to stand for a newer torii, and 3 is now this version. New invariant: it sets `schema_version` to 4, then `oldest_compatible` to 4, and expects `StoreError::NewerSchema(4)`.

**US-005**

- `src/ui/port/tests.rs` — it builds a `UiConfig { enabled, listen }`, which no longer compiles once the struct has `allow_non_loopback`. New invariant: the same literal with `allow_non_loopback: false`.

### Seams

- US-001 to US-002: a `[stop]` table in the config file changes how long a running `torii serve` waits after a signal (US-002, criterion 1).
- US-001 to US-003: `trusted_proxies` in the config file changes whose refusals a running gateway slows (US-003, criterion 1).
- US-004: two gateways on one database, with requests sent through both, use one account for one conversation (US-004, criterion 1).

## Acceptance Criteria

### US-001: Settings for stopping, proxies and the config file

- [unit] `Config::parse` of an empty file gives `stop.wait` of 0 seconds, `stop.finish` of 3 seconds and a `trusted_proxies` that contains no address.
- [unit] `Config::parse` refuses `wait_secs = 3601`, with an error that names `stop.wait_secs` and does not repeat `3601`.
- [unit] `Config::parse` refuses `finish_secs` of 0 and of 86401, with an error that names `stop.finish_secs`.
- [unit] `TrustedProxies::contains` is true for `198.51.100.7` and false for `198.51.101.7` when the list holds `198.51.100.0/24`.
- [unit] `TrustedProxies::contains` is true for the IPv4-mapped address `::ffff:192.0.2.10` when the list holds `192.0.2.10`.
- [unit] `TrustedProxies::contains` is true for `2001:db8::1` when the list holds `2001:db8::/32`.
- [unit] `Config::parse` refuses a `trusted_proxies` entry that is a host name, one with a prefix length of 33 for IPv4, and `198.51.100.7/24`, each with an error that names `trusted_proxies` and does not repeat the entry.
- [integration] `torii reload` after both `[stop]` and `trusted_proxies` changed prints exactly `settings: stop, trusted_proxies` and a line end.
- [integration] After a reload that changed only `[stop]`, `Live::current()` returns the new `stop` values.
- [integration] A reload of a file with `finish_secs = 0` is refused, and `Live::current()` still returns the old `stop` values.
- [integration] `torii serve` with `TORII_CONFIG_FILE` set to a file outside the home directory listens on the address that file names, while the home directory holds no `config.toml`.
- [integration] `torii reload` of that gateway takes over a provider that was added to the file `TORII_CONFIG_FILE` names.
- [integration] `torii serve` with `TORII_CONFIG_FILE` naming a file that does not exist exits 1, and stderr holds that path.
- [unit] `Setup` read with an empty `TORII_CONFIG_FILE` has a `config_file` of `None`.

### US-002: Ready and leaving

- [integration] With `wait_secs = 2`, a `torii serve` process that got SIGTERM answers `GET /readyz` with 503 and the body `stopping` on a new connection.
- [integration] Before any signal, `GET /readyz` without a key answers 200 with the body `ready`.
- [integration] With `wait_secs = 2`, a request with a valid gateway key sent on a new connection after SIGTERM is forwarded and gets the provider's status.
- [integration] A forwarded reply sent after SIGTERM and before the port closes carries the header `connection: close`.
- [integration] With `wait_secs = 2`, a new connection 3 seconds after SIGTERM is refused, while a reply that began before the signal is still open.
- [integration] With `finish_secs = 6`, a streamed reply that ends 4 seconds after SIGTERM reaches the caller whole.
- [integration] With `finish_secs = 1`, a reply that never ends is dropped and the process exits 0 within 4 seconds of SIGTERM.
- [integration] With `wait_secs = 30`, a second SIGTERM ends the process with exit code 0 within 2 seconds.
- [integration] A `[stop]` table that `torii reload` took over sets the wait of a stop that follows it.
- [integration] `GET /readyz` answers 200 while the PostgreSQL server cannot be reached.
- [integration] `torii status` succeeds while the gateway is in its `wait_secs`.
- [integration] `GET /healthz` answers 200 while the gateway is in its `wait_secs`.
- [integration] A request to `/readyz` that is answered with 200 adds no line to the log of `torii serve`.

### US-003: The caller's address behind a proxy

- [integration] With the peer in `trusted_proxies`, five bad keys with `X-Forwarded-For: 192.0.2.1` do not delay the 401 for a sixth bad key with `X-Forwarded-For: 192.0.2.2`.
- [integration] With the peer in `trusted_proxies`, the sixth bad key with `X-Forwarded-For: 192.0.2.1` waits at least 1 second for its 401.
- [integration] With an empty `trusted_proxies`, the sixth bad key from one peer waits at least 1 second although each request names another address in `X-Forwarded-For`.
- [unit] For a trusted peer and `X-Forwarded-For: 203.0.113.9, 192.0.2.1, 198.51.100.7` with `198.51.100.0/24` trusted, the caller's address is `192.0.2.1`.
- [unit] Two `X-Forwarded-For` headers, `203.0.113.9` and then `192.0.2.1`, from a trusted peer give the caller's address `192.0.2.1`.
- [unit] For a trusted peer and `X-Forwarded-For: 192.0.2.1, unknown`, the caller's address is the peer's.
- [unit] For a trusted peer and an `X-Forwarded-For` in which every entry is trusted, the caller's address is the leftmost entry.
- [unit] For a trusted peer and no `X-Forwarded-For`, the caller's address is the peer's.
- [integration] With an empty `trusted_proxies`, a request with each of the ten headers that the design lists as never sent reaches the provider with none of them.
- [integration] A forwarded request keeps its `x-request-id` header, which is not among those removed.

### US-004: Conversations keep their account across instances

- [integration] On PostgreSQL, a conversation that gateway A moved to the second account is sent to the second account by gateway B on the same database.
- [integration] On PostgreSQL, a conversation keeps its account after the only gateway is restarted.
- [integration] On PostgreSQL, the bound account that rests on gateway B is skipped by B, and after B's successful reply gateway A sends the conversation to the account B used.
- [unit] On PostgreSQL, `Pool::bind` that read account 1, while the row now names account 2, leaves account 2 in the row.
- [unit] On PostgreSQL, `Pool::bind` over a row whose `used_at` is an hour old writes the account that answered, whatever the row named.
- [unit] On PostgreSQL, two uses of an unchanged binding 1 minute apart leave `used_at` as the first one wrote it.
- [unit] On PostgreSQL, a use of an unchanged binding 5 minutes after the last write sets `used_at` to the time of that use.
- [integration] On PostgreSQL, while another connection holds a lock on the table `sessions` that blocks writes, a request that opens a conversation gets its reply within 2 seconds.
- [integration] On PostgreSQL, with the table `sessions` renamed so that it cannot be read, a request with a session header is still forwarded and gets the provider's status.
- [integration] On PostgreSQL, `torii status` on gateway A counts a conversation that only gateway B has served.
- [unit] On PostgreSQL, a write by an instance that has not cleaned up for a minute deletes a row whose `used_at` is an hour old.
- [integration] On PostgreSQL, a binding made by the last reply before `torii serve` is stopped is in the table `sessions` after the process has ended, also when a lock on that table holds the write back until 500 ms after the signal.
- [unit] On PostgreSQL, two `bind` calls for one conversation, the second reading the account that the first is still writing, leave the second's account in the row.
- [unit] On PostgreSQL, the stored `session` equals the SHA-256 of the session header's value.
- [integration] A database that this version has brought to schema version 3 still has `oldest_compatible` 2.

### US-005: Web UI beyond loopback

- [unit] `Config::parse` takes `ui.listen = "0.0.0.0:8061"` when `allow_non_loopback = true`.
- [unit] `Config::parse` refuses `ui.listen = "0.0.0.0:8061"` when `allow_non_loopback = false`, with today's message.
- [unit] `Config::parse` refuses `ui.listen = "192.0.2.10:8061"` when `allow_non_loopback = true`.
- [integration] A gateway whose web UI listens on `0.0.0.0` logs `the web UI listens beyond this machine; only let trusted networks reach it` once at its start.
- [integration] A `torii reload` that moves the web UI from `127.0.0.1` to `0.0.0.0`, each with port 0, logs that warning.
- [integration] A gateway with `allow_non_loopback = true` whose web UI listens on `127.0.0.1` does not log that warning.
- [unit] The link `torii ui` prints for a web UI on `0.0.0.0:8061` begins with `http://127.0.0.1:8061/login?code=`.
- [integration] A web UI that listens on `0.0.0.0` answers 403 to a request whose `Host` is `192.0.2.1:8061`.

### US-006: Container image

- [cli] `scripts/test-image.sh` exits 0 after a container of the image, with a mounted config named by `TORII_CONFIG_FILE`, answers `GET /healthz` on its published port with 200.
- [cli] `scripts/test-image.sh` fails unless the `torii` process in the container runs as user 65532.
- [cli] `scripts/test-image.sh` fails unless `docker exec` of `torii status` in the container exits 0.
- [cli] `scripts/test-image.sh` fails unless the container starts with a read-only root file system and a writable volume on `/var/lib/torii`.
- [cli] `scripts/test-image.sh` fails unless `docker stop` ends the container with exit code 0.
- [cli] `scripts/test-image.sh` fails unless a request to an `https` provider whose certificate comes from an authority the test made is answered with 502.
- [cli] `scripts/test-image.sh` fails unless the same request is answered with 200 once `SSL_CERT_FILE` names that authority's certificate.

### US-007: Example for plain Linux

- [unit] `Config::parse` of `deploy/systemd/torii.toml` gives `stop.wait` of 10 seconds and `stop.finish` of 3600 seconds.
- [integration] `replace.sh 0.2.0`, run on a `TORII_ROOT` with stand-ins for `systemctl` and `curl`, exits 0 and leaves the links `a` and `b` on `versions/0.2.0`.
- [integration] `replace.sh`, when the stand-in says that instance `b` is not ready, exits 1 and leaves both links as they were.
- [integration] `replace.sh`, when instance `a` is not ready within `READY_SECS` on the new version, exits 1 with the link `a` back on the old version.
- [integration] `replace.sh`, when instance `a` is not ready on the new version, does not restart `torii@b`.
- [integration] `replace.sh` lets at least `SETTLE_SECS` pass between the moment `a` is ready and the restart of `b`.
- [integration] `replace.sh` with a version that has no directory under `versions` exits 1 and restarts nothing.
- [integration] `replace.sh` without an argument exits 2 and prints its usage on stderr.
- [cli] `scripts/test-systemd.sh` exits 0 after `replace.sh` replaced both instances while `steady.py` saw every request answered with 200.
- [cli] `scripts/test-systemd.sh` fails unless a stream that began before the replacement, and is longer than the replacement of one instance, arrives whole.
- [cli] `scripts/test-systemd.sh` fails unless, after `replace.sh` with a version that never becomes ready, every request is still answered with 200.
- [cli] `scripts/test-systemd.sh` fails unless an instance whose process is killed is started again on the version it was on.
- [cli] `scripts/test-systemd.sh` fails unless, after 11 bad keys from address A through the proxy, the refusal of a twelfth from A takes at least 1 second.
- [cli] `scripts/test-systemd.sh` fails unless, right after that, the refusal of a bad key from address B through the proxy takes less than 1 second.

### US-008: Example for Docker Compose

- [unit] `Config::parse` of `deploy/compose/torii.toml` gives `stop.wait` of 10 seconds and `stop.finish` of 3600 seconds.
- [cli] `scripts/test-compose.sh` exits 0 after a key made with `docker compose exec torii-a torii key create` was accepted by both instances.
- [cli] `scripts/test-compose.sh` fails unless `replace.sh` replaces both instances while `steady.py` sees every request answered with 200.
- [cli] `scripts/test-compose.sh` fails unless a stream that began before the replacement arrives whole.
- [cli] `scripts/test-compose.sh` fails unless `replace.sh` with an image that never becomes ready exits 1 with `TORII_A_IMAGE` in `.env` back on the old image.
- [cli] `scripts/test-compose.sh` fails unless a key limited to 2 requests a day is refused with 429 by one instance once 2 requests through the other have been stored.
- [cli] `scripts/test-compose.sh` fails unless a conversation that a 429 of the fake provider moved to the second account through one instance is then sent to the second account by the other instance.
- [cli] `scripts/test-compose.sh` fails unless `GET /login` on the published port of the web UI answers 200 from the host.
- [integration] `deploy/compose/replace.sh` without an argument exits 2 and prints its usage on stderr.

### US-009: Example for Kubernetes

- [cli] `scripts/test-kubernetes.sh` exits 0 after both pods of the example were ready and a request through the Service was answered with 200.
- [cli] `scripts/test-kubernetes.sh` fails unless a rolling update to a second image tag completes while `steady.py` sees every request answered with 200.
- [cli] `scripts/test-kubernetes.sh` fails unless a stream that began before the rolling update arrives whole.
- [cli] `scripts/test-kubernetes.sh` fails unless, after an update to an image that never becomes ready, both old pods still answer.
- [cli] `scripts/test-kubernetes.sh` fails unless a change of the ConfigMap is taken over by `torii reload` in a pod, without a restart.
- [cli] `scripts/test-kubernetes.sh` exits 1 and names `kind` on stderr when `kind` is not installed.

### US-010: The examples are tested on GitHub

**No-test:** it only changes CI configuration, which no test loads.

- [review] `.github/workflows/ci.yml` has a job `image` that runs `scripts/test-image.sh`.
- [review] `.github/workflows/ci.yml` has a job `systemd` that runs `scripts/test-systemd.sh`.
- [review] `.github/workflows/ci.yml` has a job `compose` that runs `scripts/test-compose.sh`.
- [review] `.github/workflows/ci.yml` has a job `kubernetes` that installs `kind` in a pinned version and runs `scripts/test-kubernetes.sh`.
- [review] Each of the four jobs has a `timeout-minutes` of at most 30.
