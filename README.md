# torii

## What it is

A small pass-through gateway between your tools and LLM providers. A tool sends a
request in the provider's own API format with a gateway key (`torii_...`). torii
checks the key and its limits, picks one of the provider's accounts, swaps in
that account's secret, forwards the request and streams the reply back.

- One internal address in front of several providers.
- One kind of key for every tool; provider secrets stay in the gateway.
- Several accounts of one provider used as one.
- A usage ledger and per-key limits.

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

The home directory is `~/.torii`, or `$TORII_HOME`, which must be an absolute
path. Set it to the same value for the install script, the service and the CLI.
Keep the path short: a Unix socket path has a length limit of about 100 bytes.

| File | Holds |
|---|---|
| `config.toml` | providers and prices, no secrets |
| `gateway.db` | keys (hashed), accounts (secrets sealed), ledger |
| `master.key` | the key that seals account secrets; if it is lost, add the accounts again |
| `admin.sock` | the socket the CLI talks to, owner only |
| `logs/` | service output; not rotated |

`serve` keeps the directory open to its owner only.

The CLI talks to the running gateway, so every command except `serve` needs it to
be running. If the service does not stay up, read `~/.torii/logs/torii.err.log`;
a bad config or a port in use makes launchd restart it over and over.

## Config reference

At a stop, requests in flight get 3 seconds to finish. Those still running are
cut and recorded in the ledger as not completed. A second SIGINT or SIGTERM ends
the wait at once.

The config is read at start. After changing it, restart the service:

```sh
launchctl kickstart -k gui/$(id -u)/io.torii
```

```toml
listen = "127.0.0.1:8060"        # default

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

# The key is printed once. Only a hash of it is stored.
torii key create nax --providers my-provider --limit day:requests=500
torii key list
torii key limit 1 day:requests=500 month:cost=20
torii key limit 1             # no rules: clears the limits
torii key disable 1

torii status                  # each account, today's requests and tokens (UTC), live sessions
torii usage --by key --since 24h   # key, provider, account, model or tag; <n>h or <n>d
```

Account names and key labels are 1 to 64 of `a-z 0-9 . _ -`. Changes take effect
at once. There is no command to delete an account or a key, or to replace an
account's secret: add a new account and disable the old one.

A reorder does not move conversations already bound to an account by a session
header: each stays where it is until that account rests, is disabled, or the
binding has been idle for an hour.

An account whose stored secret the master key does not open is listed as
`unreadable`, and `serve` logs how many there are. If `master.key` is missing
while there are accounts, `serve` refuses to start instead of making a new key.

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
  be used);
- 502, when no account produced any reply: the provider was unreachable or timed
  out;
- 400, when the request body could not be read, and 500, when torii's own store
  failed.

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

## Limits

A key may have one rule for each window and metric, written
`<window>:<metric>=<ceiling>`: `day`, `week` or `month`, and `requests`,
`tokens` or `cost` (USD). Windows are UTC calendar periods: from midnight, from
Monday, from the first of the month.

- Limits are checked before forwarding. Requests already in flight can overshoot.
- A reply that reports no usage adds nothing toward token and cost limits. An
  OpenAI chat stream reports usage only when the caller asks for it.
- A model without a configured price adds nothing toward cost limits.
- Every forwarded request counts toward a requests limit, also one that no
  account could answer (502, 503). Requests refused before forwarding (see
  below) are not counted.
- A reached limit answers 429 with `retry-after`.

`key create` and `key limit` print two warnings when they apply:

- `a token or cost limit can under-count when a provider reports no usage; add a
  requests limit`
- `provider <id> has no prices configured, so its usage will not count toward a
  cost limit`

`torii usage` shows how many successful requests had unknown usage.

## Refused requests

The gateway answers these itself, without calling a provider:

- methods other than GET, POST, PUT, PATCH, DELETE, HEAD and OPTIONS: 405;
- paths with `..` or `.` segments, encoded slashes or over-encoded characters,
  doubled slashes or backslashes: 400;
- a gateway key in the query string, or in a header that would be forwarded:
  400;
- a missing, unknown or disabled key: 401;
- a provider the key may not use: 403; an unknown provider: 404;
- a reached limit: 429.

After 5 bad keys from one address within 60 seconds, each further one from that
address waits 1 second for its 401, until 60 seconds pass without one. A valid
key is never delayed. `GET /healthz` needs no key.

## What is logged

One line for each request to `/p/<provider>/<rest>`, on stderr, with these
fields and no others (a bare `/p/<provider>` or `/p/<provider>/` matches no
route: it gets an empty 404 and no line):

`key_id`, `provider`, `account_id`, `wire`, `status`, `latency_ms`, `attempts`

A field with no value is left out: a refused request has no `account_id`, one
with a bad key has no `key_id`, and `provider` appears only when it is a
configured one. `attempts` is the number of accounts the request was sent to.
Status 499 means the caller left before there was a reply.

Other lines report account failures and errors, by provider id and account id.
No path, query string, header, tag, body, gateway key or account secret is
logged.

The ledger holds one row for each forwarded request: time, key id, tag, provider,
account id, wire, model (as the reply names it), status, latency, whether the
reply completed, input, output, cache read and cache write tokens, and cost.
Unknown counts and costs are left empty, not zero. It never holds bodies, keys or
secrets.

## Uninstall

```sh
deploy/install-service.sh uninstall
```

This stops the service and removes the plist and the installed binary. The home
directory is left in place. Delete it to remove the keys, accounts and ledger.
