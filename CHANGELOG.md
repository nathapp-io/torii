# Changelog

## Unreleased

- A stream whose caller leaves after its last event counts as complete. `torii requests`
  listed it as `cut`, and so among the failed ones. Requests stored before stay as they are.
- Every reply to `/p/<provider>/<rest>` has the header `x-torii-request-id`, also one that torii gives itself.
  `torii requests --id` finds the request by it, as long as the ledger has it, and shows what
  the provider calls it. The id is in the log line of the request as well, as `request_id`.
- An account with a limit of its own at 100% is tried after all others until that limit resets,
  where torii knows how full it is. It is listed as `full`, with the reset and the limit, and a
  conversation on it moves to another account. No request is refused for it.
- `prefer = "emptiest"` for a provider has new conversations go to the account whose limits are
  the least used, so that the accounts fill evenly; torii changes account only for a difference
  of 10 points. The default, `order`, is the first account as before. An older version does not
  start with `prefer` in the config.
- `torii usage` counts only what you ask for, with `--key`, `--project`, `--account`,
  `--provider` and `--model`, and leaves out deleted keys with `--hide-deleted`. `--then`
  adds a second grouping, such as each key's models, and `--csv` prints comma-separated
  values.
- Tokens that OpenAI's formats report as written to the cache (`cache_write_tokens`) are
  counted as such and cost the model's `cache_write` price. They were counted as plain
  input, which is cheaper for models that bill cache writes, such as GPT-5.6 and later.
- A model without a `cache_write` price now has them cost what its input does, in every
  format. They cost nothing before, so a cost limit may be reached sooner where a provider
  reports cache writes. `cache_write = 0.0` keeps them free.
- A conversation of Claude Code stays on one account, by its header
  `x-claude-code-session-id`. Codex CLI's `session-id` is read as well, so its subagents
  keep to the account of the session they belong to.
- `torii config check` says whether the config file is good, or another one that you name, and
  changes nothing. It also warns of what is easily missed: an alerts
  program that cannot run and, while torii runs, accounts whose provider the file does not
  have and models in use without a price.
- `torii status` and the page Accounts show how full the limits of a subscription are and
  when they reset: of ChatGPT from its replies, and of opencode Go and the spending
  limits of an OpenRouter key with the new setting `quota_path`, where torii then asks every
  5 minutes. The alert `quota_near` tells when
  `alerts.limit_percent` of one is used. An older version does not start with `quota_path`
  in the config.

## 0.3.0 - 2027-01-02

Before you upgrade: copy the database and the config. Version 0.2.0 does not start with
any of the new settings in the config: `[alerts]`, `[load]`, `[ledger]`, `[metrics]`,
`allow_paths`, `test_path` and `disable_revoked`. Nor does it start on the database once a key
or project has had an expiry, a cap of its own or `uncounted refuse`, or after
`torii master-key rotate`.

- `torii master-key rotate` gives the database a new master key and keeps every account
  with its secret. From then on each secret is tied to its account: one that is copied into
  the row of another does not open. An older version does not start on the database after it.
- `torii health`, and the page Health of the web UI, show how often each account fails and
  how soon it replies, by the hour and for up to 90 days.
- `[metrics]` in the config opens a port with `GET /metrics` in the Prometheus text format.
  It is off without it, and asks for no key. An older version does not start with it in
  the config.
- `torii alerts check` looks from outside whether torii answers and, with `--backups <dir>`,
  whether there is a backup from the last 26 hours, and runs the program under `[alerts]`
  when not. `deploy/install-service.sh check-on` has launchd run it every 5 minutes; run
  `check-off` before you go back to an older version.
- `UNKNOWN_USAGE` in `torii usage` counts the requests that may cost money and reported no
  tokens, as `uncounted` does; the web UI has it under "No usage reported". A key or
  project that `uncounted refuse` stopped says whether the usage or the price was missing.
- The last event of a stream is read for its usage also when the provider leaves out the
  blank line after it.
- A limit that could not count every request is marked as partial wherever it is shown.
- At most 8 refusals of a wrong key wait for one address; any more are answered at once.
- The master key, opened secrets and sign-in tokens are wiped from memory after use, and
  core dumps are off.
- The systemd unit lets torii reach the network and its own home, and little else. The
  Kubernetes example has limits, a network policy and no token for the cluster's API: fit the
  ports in the policy to your providers and database. An installed unit stays as it is
  until you copy the new one.
- The receipts of stored counts of refused requests and of attempts are deleted after a
  week. They were kept for 90 days, one or two for every minute with traffic.
- A check of a project's limit copies only the waiting usage rows it asks about, where it
  copied all of them for every request.
- A provider's `x-should-retry: false` no longer keeps a request from the next account when
  the reply is a 401, 402 or 429: the account did no work. Anthropic sends the header with
  the 401 of a key it refuses, which left a provider unusable although another account
  worked. A reply that torii itself marks as maybe done now also has
  `x-torii-maybe-done: true`, and only that keeps such a reply from another account.
  Where one torii stands behind another, update the inner one first: an older inner one
  does not set the mark.
- `torii health`, `torii refused` and their pages work again while the database can be read
  and takes no writes, such as a full disk or a SQLite file that another program holds. A
  PostgreSQL server that has become a standby is still refused as a whole. Counts that
  the database refuses for good are dropped with a line in the log, and no longer hold up
  all later ones.
- A cost limit counts each charge rounded to a millionth of a millionth of a dollar. Sums
  of unrounded charges could stay a hair under a limit that was spent, which let one more
  request through. The database gets a new step for it (13 on SQLite, 11 on PostgreSQL);
  an older version goes on using the database, and the sums stay right.
- A key that is moved to another project takes its usage that is not stored yet along at
  once. It counted for the old project until it was stored.
- The web UI saves the form of a key, and of a project, in one step that checks what the
  page showed: a form that is out of date changes nothing, and a save that fails leaves
  nothing half done. Enabling, disabling and deleting a project, and making a key in it,
  go by the project the page showed, also when its name has gone to another since.
- Usage is read from a stream whose lines end with a carriage return alone, and from a
  reply that reports its cached tokens after its total. A large event of a stream gives
  its memory back once it is read, and takes it from what replies may use.
- A request is not sent again, nor to another account, when the provider's reply has
  `x-should-retry: false`; see above for a 401, 402 or 429.
- The counts of refused requests and of attempts are stored 256 at a time, and a batch
  that is sent again after a lost reply is not added twice.
- On PostgreSQL at most 1,024 bindings of conversations wait to be written, 64 of one
  conversation; further ones are skipped with a warning.
- Deleting old usage lets go of the sums of old days in a pass of its own, and no longer
  keeps every row of a key that shares its newest millisecond.
- A 499 that a provider sends is recorded as its reply, not as a caller that left.
- `deploy/compose/replace.sh` checks the image that runs, by name and id, before it
  changes anything and when it puts the old one back, and never pulls during that. The
  Kubernetes example allows 1280 Mi of memory.
- Alerts: `command` under `[alerts]` in the config names a program that torii runs when
  something needs you, such as a provider without a working account, an ended sign-in, a
  limit that is nearly full or a key that expires. It gets the alert as JSON on its
  stdin. `torii alerts test` tries it, and `deploy/alerts/` has examples for macOS and
  Telegram. An older version does not start with `[alerts]` in the config.
- `torii requests` lists single requests, the newest first, with their status, tokens,
  cost and time taken: of one key, project or account, and with `--failed` only those
  that failed or were cut off. The web UI has a page for them.
- `torii account test <id>` sends one request with an account's secret and says whether
  it works. It asks for the provider's new `test_path`, and sends nothing without one.
  An older version does not start with `test_path` in the config.
- `--json` on `torii key list`, `project list`, `account list`, `account test`, `status`,
  `usage`, `refused` and `requests` prints JSON for scripts.
- `[ledger] keep_days` in the config deletes usage older than that many days, from
  35 to 3650. Without it usage is kept for good, as before. An older version does not
  start with it in the config.
- `torii backup <dir>` copies the SQLite database and the config into a new folder,
  torii running or not. `--keep N` deletes older backups, and `--with-master-key`
  adds the key that opens the accounts. `deploy/install-service.sh backup-daily
  <dir>` makes one every day, and `deploy/systemd/` has a timer for it.
- `TORII_LOG_FILE` names a file for the log of `serve`, which is put aside at 10 MB;
  five old ones are kept. The launchd service uses it once
  `deploy/install-service.sh` is run again: its log is then in `logs/torii.log`, no
  longer in `logs/torii.err.log`.
- A key can expire: `--expires 30d` or `--expires 2027-03-01` on `torii key create`
  and `torii key edit`, `--no-expiry` to take it away, and a date in the web UI's
  forms. `torii key list` and the web UI show it, and when a key was last used.
- Refused requests are counted by the hour, key and reason. `torii refused` lists
  them, and the web UI shows those of today.
- The first page of the web UI starts with the requests, refusals and cost of
  today and the accounts that are ready, and names keys that expired, soon will,
  or were not used for 30 days.
- `torii key parallel` and `torii project parallel` give a key or a project a cap
  of its own on requests at a time, in place of the one in `[load]`.
- `torii key list` has the new columns `PARALLEL`, `EXPIRES` and `LAST_USED`, and
  `torii project list` has `PARALLEL`. Replace every older instance before the
  first expiry or cap of its own is set; from then on an older version does not
  start on the database.
- `allow_paths` holds the gateway keys to some paths of a provider, such as
  `["inference", "POST v1/audio"]`. Without it a key reaches every path, as
  before, and torii says so at start and at `torii reload`.
- `[load]` caps the requests that a key or a project may have under way, with
  `parallel_per_key` and `parallel_per_project`. There is no cap by default.
- The request bodies kept for another attempt take at most 512 MB together
  (`load.body_memory_mb`). A body that finds no room is sent to one account, with
  no retry.
- A caller that is still sending its body when it is refused, by a limit for
  example, gets the answer and not a broken connection.
- A path with a segment such as `..;` is refused with 400, as `..` is.
- The tokens of `responses/compact` are counted, as those of `responses` are.
- An older version does not start with `allow_paths` or `[load]` in its config.
- What does not have the form of a gateway key is refused with 401 without a
  read of the database.
- At a terminal, `torii key replace`, `torii key delete` and
  `torii account delete` name the key or account and ask first. `--yes` skips
  the question, which a script started from a terminal needs. When stdin is
  not a terminal they go on as before.
- The web UI shows the use of a token or cost limit as `unknown`, not as
  nothing, when none of the requests made could be counted toward it. It shows
  the id that commands take beside each key and account, and a key's label no
  longer breaks in the middle next to a long state. The commands that let a
  stopped key or project go on are explained and can be copied.
- Keys and projects have an `uncounted` setting, `allow` by default. With
  `torii key uncounted <id> refuse` or `torii project uncounted <name> refuse`,
  a request that cannot count toward a token or cost limit stops further
  requests until the window ends or the operator resets the setting. Listings
  and the web UI show stops and recovery commands. Replace every older instance
  before enabling `refuse`; after its first use an older version cannot start
  on the database, even if the setting is later changed to `allow`.
- An account can be deleted, with `torii account delete <id>` on the command
  line and on the Accounts page of the web UI. Its name can be used again, and its usage
  stays in the reports as `prov/one#1 (deleted)`. The key or sign-in stays valid
  at the provider until it is revoked there. A version from before this one
  shows a deleted account as a disabled one under its name with `#` and its id;
  the README says what to do before you go back to one.
- A rest for a spent quota lasts as long as the provider asks: a later `retry-after`
  prolongs it, a 429 during the short rest after an error is no longer lost, and a
  success of a request that was sent before the 429 does not end it.
- `disable_revoked = true` on a provider with a `test_path` takes an account out of use
  once its key is refused. torii checks the key with requests of its own, as a caller's
  request may be at fault. Three in a row with 401 disable the account if another one
  works, three with 403 have it rest, and the alerts tell of both. With `auth = "mirror"`
  it finds the header that the provider reads with a made-up key. An older version does
  not start with the setting in the config.
- A refresh of a ChatGPT sign-in no longer leaves the account unusable when torii ends
  just after the new tokens were stored, and a stop waits for that step. An account that
  a crash did leave so is listed as `stuck`, with the command that mends it, in the web UI
  and the alerts too, where it was shown as active; and only the first request waits 30
  seconds for it.
- Deleting old usage no longer holds up requests on SQLite while another program has the
  database locked. It is tried again a minute later.
- A gateway key in the path of a request is refused with 400, as one in the query is, and
  both also when the key is written in percent code.
- The headers of a request may take about 64 KB, on all ports. It was 400 KB, which a caller
  without a key could have torii keep on every connection.
- Replies kept while their usage is read take at most half of `load.body_memory_mb`
  together, beside the request bodies, and those to one key a quarter of that, but at
  least 8 MB. The usage of one over 64 KB that finds no room is not known, and a key with
  a token or cost limit then gets 429 until half of its share is free.
  The Kubernetes example allows a pod 1280 MiB for it.
- The usage of models and tags in the web UI has a row for each of the 200 most used, and
  one for the others together. A caller that sends many tags could make a page of 100 MB.
  `torii usage` still lists all.
- The check of a limit takes no longer the more requests a key or project has made. It
  reads sums for each key and day, which the database keeps, in place of every request
  since the start of the window; on SQLite all other requests waited meanwhile. Where
  `uncounted refuse` is set, the later requests of the day it was set on are still
  read. The first start adds up the usage there is, which takes a second or two for a million
  requests. An older version goes on using the database, and keeps the sums right.
- An alert whose program fails is tried again until it is told, for as long as what it tells
  of lasts. It was given up after the second time, and not told again. Only what was told
  counts toward the 20 in an hour.
- A background job that ends unexpectedly, such as the one that looks for alerts, is logged
  as an error and begins anew a minute later. It was gone until the next restart.
- A request that got no answer in time, or whose connection was lost, is not sent to the
  next account any more: the provider may have done the work, and both would bill for it.
  It fails with 502, which says so. Requests that are not billed still go on. That 502, or
  the reply of an earlier try if there was one, has the header `x-should-retry: false`, so
  that the SDKs of OpenAI and Anthropic do not send the request again either.
- After a 5xx, or when there is no connection, the same account is tried twice more, after
  1 and 2 seconds, before the next one. So a provider with a single account gets over a
  short trouble too.

## 0.2.0 - 2026-12-30

- The cost of a request is what OpenRouter says it billed, where the reply has
  it, and the configured price only otherwise. For a request made with your own
  provider key there, it includes what that provider bills.
- A model's price may have `tiers`: other prices for requests with a long prompt.
  Version 0.1.0 does not start with `tiers` in its config.

## 0.1.0 - 2026-12-30

The first release.

### Forwarding

- One gateway key in front of several providers. The bodies of requests
  and replies pass through unchanged, streams included.
- Several accounts of one provider used as one: a request moves to the next
  account on a refused key, a used-up quota or a failure, before the reply starts.
- Requests that carry a session header stay on one account while it is available.
- Sign in to ChatGPT with `torii account login openai-codex`, for the Codex
  API. Such accounts are switched between like the others.

### Control

- Gateway keys limited to chosen providers, and projects whose keys share limits.
- Limits on requests, tokens and cost, and a ledger of what was used.
- A web UI on its own port, off unless the config turns it on.
- `torii reload` applies the config file without a restart, except a changed
  `listen`.
- `torii --version` names the release, and the commit of the build where it is
  known.

### Running it

- SQLite, or PostgreSQL for several instances behind a load balancer.
- A launchd service for macOS; examples for systemd, Docker Compose and
  Kubernetes.
- Account secrets are sealed with a master key. A lost one can be reset;
  the accounts then need their secrets again.

### Known limits

- Limits are advisory: requests at the same moment can overshoot one, a reply
  that reports no usage does not count toward token and cost limits, and a model
  without a price in the config does not count toward cost limits.
- Bodies are not converted between API formats, and there is no fallback from
  one provider to another.
- There is no command to delete an account; disable it instead.
- On macOS, do not open the web UI on every address: a program started later can
  take the loopback address in front of it.
