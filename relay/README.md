# Online result cache relay

The shared online cache of Motion CSR: a Cloudflare Worker with a D1 database, at
<https://motion-csr-cache.nitro4csr.workers.dev>. It stores full build-search results so a search
people computed is answered in a fraction of a second for everyone else. It never runs the
optimizer. The application works the same without it.

## How it stays trustworthy

Everyone can look results up and everyone's computed searches are submitted. Every check runs
automatically; the relay itself never runs the optimizer (a Worker has neither the game data nor
the time).

- **Validity: every client replays every result.** The optimizer replays a downloaded result
  exactly before it uses it. One that does not reproduce bit for bit is never used: the client
  reports it and computes the search itself. A result reported by as many senders as computed it
  is no longer served. A bad entry can therefore cost a search its speed-up, never give a wrong
  result (tested with a falsified entry).
- **Available at once.** A result is served as soon as `MIN_CONFIRMATIONS` (1, since 2026-12-21)
  different senders submitted exactly it: the first person to run a search computes it, everyone
  after them gets it at once. A wrong result is caught by the replay above. The engine is
  deterministic (the same search gives a byte-identical result on every computer, with any number
  of threads, checked with 16, 3 and 1), so senders who compute the same search add their votes to
  the same result; `MIN_CONFIRMATIONS` = 2 would wait for a second sender. Of several results for
  one search the best is served.
- **Automatic deletion.** A daily job (03:17 UTC) deletes results nobody asked for in
  `UNUSED_DAYS` (60) days and, with `MIN_CONFIRMATIONS` above 1, unconfirmed results after `PENDING_DAYS` (14) days, with their
  bookkeeping. Results of an old simulation version (another engine fingerprint) or of car data a
  game update changed are no longer asked for once people update, so they go by themselves.
- **Limits.** 200 submissions and reports per sender and day, 64 KiB per result. Senders are told
  apart by a salted hash of their address (Cloudflare supplies the address; it is not stored).
- **The administrator token** (your computer only) makes a result trusted at once and immune to
  reports; it is never in the application.
- **What it cannot rule out:** a replay proves a result correct, not optimal: someone could submit
  a correct but slower result for a search nobody else has run yet; it would be served until a
  better result for that search is submitted (with `MIN_CONFIRMATIONS` 2 they would need two
  internet addresses). The optional audit tool (`tools/online_cache/audit`) recomputes any
  untrusted result and withdraws one that differs.

What a client sends: the cache key (engine fingerprint, the car's performance fingerprint, the
request with the car name replaced) and the result. No Player ID, no settings, nothing about the
computer.

## Setting it up (once)

Needs a free Cloudflare account and Node.js (LTS, <https://nodejs.org>). No payment method is
needed for the free plan.

1. **Sign up** at <https://dash.cloudflare.com/sign-up> and confirm your e-mail. Turning on
   two-factor login (My Profile → Authentication) is a good idea: the account controls what
   everyone downloads.
2. In this folder (`relay`), install the deploy tool and log in (a browser window asks you to allow
   Wrangler):

   ```
   npm install
   npx wrangler login
   ```

3. Create the database and put its id into `wrangler.toml` (`database_id`):

   ```
   npx wrangler d1 create motion-csr-cache
   ```

4. Create the tables:

   ```
   npx wrangler d1 execute motion-csr-cache --remote --file schema.sql
   ```

5. Set the two secrets. Make each a long random string, for example from
   `node -e "console.log(require('crypto').randomBytes(32).toString('hex'))"`, and paste it when
   asked. Keep the administrator token private (a password manager is a good place):

   ```
   npx wrangler secret put ADMIN_TOKEN
   npx wrangler secret put CLIENT_SALT
   ```

6. Deploy. The first deploy asks you to choose a `workers.dev` subdomain and prints the relay's
   address, `https://motion-csr-cache.<your-subdomain>.workers.dev`:

   ```
   npx wrangler deploy
   ```

7. Check it: `https://motion-csr-cache.<your-subdomain>.workers.dev/v1/health` answers
   `{"ok":true,"protocol":2}`.
8. **Point Motion CSR at it.** For everyone: the relay URL goes into `ONLINE_CACHE_URL` in
   `engine/csr2-core/src/bin/motion_csr.rs` (then rebuild; set to
   `https://motion-csr-cache.nitro4csr.workers.dev` on 2026-12-19). For your own computer only: put the
   administrator token into `motion_csr.json` in the data folder (`%APPDATA%\.motion_csr`):

   ```json
   "online_cache": {"enabled": true, "url": "", "upload": true, "admin_token": "<ADMIN_TOKEN>"}
   ```

   Your searches are then served to everyone as soon as they finish. Never put the token into the
   application, a release or the repository.
9. Optional: seed the relay with the build searches already in your old cache (computed with the
   current simulation code), in a terminal in `# codebase`:

   ```
   set CSR2_ONLINE_TOKEN=<ADMIN_TOKEN>
   cargo run --release --manifest-path tools/result_cache/convert/Cargo.toml -- cache %TEMP%\scratch-cache --upload https://motion-csr-cache.<your-subdomain>.workers.dev
   ```

## Updating the deployed relay

After a change to `src/index.js`, `schema.sql` or `wrangler.toml`, in this folder:

```
npx wrangler d1 execute motion-csr-cache --remote --file schema.sql
npx wrangler deploy
```

(`schema.sql` only adds what is missing.) The relay of 2026-12-19 13:33 had the first, manually
audited version: its tables were empty and are dropped once with
`npx wrangler d1 execute motion-csr-cache --remote --command "DROP TABLE IF EXISTS results; DROP TABLE IF EXISTS submissions; DROP TABLE IF EXISTS meta"`.

## Looking after it

Nothing needs doing: the checks and the clean-up run by themselves. Optionally:

- **Audit** untrusted results (each one is recomputed on your computer, as long as the search took):

  ```
  set CSR2_ONLINE_TOKEN=<ADMIN_TOKEN>
  cargo run --release --manifest-path tools/online_cache/audit/Cargo.toml -- https://motion-csr-cache.nitro4csr.workers.dev
  ```

  `--limit N` audits at most N, `--dry-run` only reports, `--stats` shows the counts,
  `--purge-other-engines` removes every other engine's results at once (instead of waiting for
  the clean-up).
- **Withdraw results of one search**: `POST /v1/admin/revoke {"engine": "...", "key": "..."}` with
  `Authorization: Bearer <ADMIN_TOKEN>`.
- **Run the clean-up now**: `POST /v1/admin/cleanup` with the token.
- **Free plan limits** (checked 2026-12-19): 100 000 Worker requests per day, 5 million D1 rows read
  and 100 000 rows written per day, 500 MB per database, 5 GB per account, 5 Cron Triggers
  (<https://developers.cloudflare.com/workers/platform/limits/>,
  <https://developers.cloudflare.com/d1/platform/pricing/>). A search costs a client one or two
  requests. Over a limit the relay answers errors until 00:00 UTC; the applications then continue
  offline. A stored result with its key is about 3 KB, so 500 MB hold about 150 000.
- **Logs**: `npx wrangler tail` shows live requests; the Cloudflare dashboard shows usage.

## API (protocol 2)

| Method | Path | |
|---|---|---|
| GET | `/v1/health` | `{ok, protocol}` |
| GET | `/v1/results/<engine>/<key>` | `{value, id}` (the served result and its id) or 404 |
| POST | `/v1/results` | `{engine, key, kind: "search", payload, value}`: a result the sender computed (202 counted, 200 already counted, 201 with the token: trusted, 429 over the quota) |
| POST | `/v1/reports` | `{engine, key, id}`: the sender's exact replay of that served result failed (202, 200 already counted) |
| GET | `/v1/stats` | `{searches, engines}`: searches with a served result, and of how many engine versions (public, counts only, cached 10 minutes at the edge; the README badge) |
| GET | `/v1/admin/stats` | counts per engine (token) |
| GET | `/v1/admin/candidates?engine=&after=&limit=` | stored results with keys and counts (token) |
| POST | `/v1/admin/revoke` | `{engine, key, id?}` withdraw (token) |
| POST | `/v1/admin/purge` | `{keep: [engine]}` remove other engines (token) |
| POST | `/v1/admin/cleanup` | run the daily clean-up now (token) |

`engine` and `key` are 64 lowercase hex digits; `key` is the SHA-256 of the canonical cache key
`payload` (`engine/csr2-core/src/result_cache.rs`); `id` is the SHA-256 of the result's JSON.
`value.value` is the objective (lower is better: times, negated speeds).

## Testing

`npx wrangler dev --local` runs the relay on this computer (put `ADMIN_TOKEN=...` and
`CLIENT_SALT=...` into `.dev.vars`, create the tables with
`npx wrangler d1 execute motion-csr-cache --local --file schema.sql`); then
`ADMIN_TOKEN=... npm test` runs the protocol checks against it (on a fresh local database).
`npx wrangler dev --local --test-scheduled` also lets `/__scheduled` run the daily clean-up.
