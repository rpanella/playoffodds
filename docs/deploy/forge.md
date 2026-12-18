# Deploying PlayoffOdds on Forge

One AWS server managed by Forge runs everything: PHP, MySQL, Redis, Node (for the simulation), the standings
engine with its Python helper, the queue workers and the scheduler (D28). Snapshot inputs live on the server's disk
under `storage/app/private`.

## 1. Server

Create a server in Forge:

| Setting | Value |
|---|---|
| Provider, region | AWS, us-west-2 (where SportsCrunch is) |
| Size | t3.small (2 vCPU, 2 GB) before launch; t3.medium (4 GB) if memory runs short |
| OS | Ubuntu 24.04 |
| PHP | 8.5 |
| Database | MySQL 8, with a database named `podds` |
| Also | Redis and Node (Forge installs both; the simulation needs Node 20 or later), and Python 3 with `venv` |

After it's provisioned, SSH in and check:

```bash
node --version   # 20 or later
which node       # use this path for NODE_BINARY below, usually /usr/bin/node
python3 --version
```

The standings engine (standings, clinch statuses, scenarios) is a native binary built from `crates/`. Its solver,
OR-tools CP-SAT, runs in a helper under Python, and the engine accepts exactly one OR-tools version: the one in
`crates/standings-clinch/requirements.txt`. Give it a virtual environment of its own, outside the releases, once:

```bash
sudo apt-get install -y python3-venv        # if `python3 -m venv` isn't there
python3 -m venv /home/forge/standings-venv
```

The deploy script (section 4) installs the pinned version into it on every deploy, so a change of the pin arrives with
the binary that asks for it. Without the helper the engine still answers, by search alone: slower, with more lists
left incomplete and nothing wrong. `standings identity` says which it is (`"solver": "<version>"` or `null`).

The binary itself is never compiled on the server. GitHub Actions builds it whenever `crates/` changes
(`.github/workflows/standings-cli.yml`) and publishes it as the release `standings-<hash>`, named by a hash of the
sources it was built from; the deploy script downloads the release for the commit it deploys and checks it. The
workflow publishes nothing that hasn't passed the engine's tests and a part of its gate (`crates/standings-gate`: the
row test at a reduced sample, and the checker and the region test on the weeks the engine finishes quickly). The
gate's own tiers take longer than a hosted runner has: run `gate quick` (an hour and a half with two jobs) before
pushing a change to the engine, and `gate full` (all 39 weeks, hours) before a larger piece of work on it is closed.

The same workflow starts the deploy (section 2). It runs on every push to `main`; when the release for the pushed
`crates/` is already there it skips the build, which takes seconds, and otherwise it builds first, which takes about
ten minutes. Its last step asks Forge to deploy, so a deploy never starts before its release exists, and a push
whose engine fails the tests or the gate isn't deployed at all.

## 2. Site

- Domain: `playoffodds.com`, with `www` as an alias.
- Repository: `rpanella/playoffodds`, branch `main`, Laravel project type, web directory `/public`.
- Zero-downtime deployments on. Forge then shares `storage/` across releases, so snapshot inputs survive deploys.
- "Push to deploy" off (the site's settings, "Deployments" tab). Forge would start the deploy at the push, before
  the workflow of section 1 has published the engine's release, and the deploy script would fail at the download.
- The workflow asks for the deploy instead. Copy the "Deploy hook" URL from the same tab into a secret of the
  repository named `FORGE_DEPLOY_HOOK` (GitHub: Settings, "Secrets and variables", Actions). The URL holds a token:
  it belongs nowhere else. Without the secret the workflow asks for nothing. It asks only when the commit it ran
  for is still the head of `main`, because Forge deploys the head; a later push has its own run.
- DNS: A records for `playoffodds.com` and `www.playoffodds.com` pointing at the server's IP. Once they resolve,
  add a Let's Encrypt certificate in Forge.

## 3. Environment

Paste this into the site's environment in Forge, then fill in the blanks. Never commit the filled-in version.

```ini
APP_NAME=PlayoffOdds
APP_ENV=production
APP_KEY=                      # php artisan key:generate --show
APP_DEBUG=false
APP_URL=https://playoffodds.com

LOG_CHANNEL=stack
LOG_STACK=daily
LOG_LEVEL=info

DB_CONNECTION=mysql
DB_HOST=127.0.0.1
DB_PORT=3306
DB_DATABASE=podds
DB_USERNAME=forge
DB_PASSWORD=                  # from Forge

SESSION_DRIVER=redis
CACHE_STORE=redis             # also holds the per-season snapshot lock and the scheduler's locks
QUEUE_CONNECTION=redis
REDIS_CLIENT=phpredis
REDIS_HOST=127.0.0.1
REDIS_PASSWORD=null
REDIS_PORT=6379
# Laravel re-runs a queued job it thinks has died after this many seconds. The default (90) is shorter than
# the after-finals job's 10-minute limit, so a slow SportsCrunch call could start a duplicate run.
REDIS_QUEUE_RETRY_AFTER=660   # also above the clinch job's 6-minute limit
# The week's long scenarios run (D86) takes hours, so it has its own connection, `redis-long`, whose retry_after
# (REDIS_LONG_QUEUE_RETRY_AFTER, 14 hours by default) outlasts its 12-hour limit (SNAPSHOT_LONG_SCENARIOS_TOTAL_MS).
SNAPSHOT_LONG_SCENARIOS_CONNECTION=redis-long

FILESYSTEM_DISK=local
MAIL_MAILER=log

NODE_BINARY=/usr/bin/node     # from `which node`
STANDINGS_PYTHON=/home/forge/standings-venv/bin/python   # the Python of the standings engine's solver (section 1)
# A fine-grained GitHub token with read-only Contents access to rpanella/playoffodds: the deploy script downloads
# the standings engine's release with it.
GITHUB_TOKEN=
SNAPSHOT_SIMS=100000
SNAPSHOT_AFTER_FINALS=game    # or `window`: one run per slate of games (D53)

SPORTSCRUNCH_API_URL=https://sportscrunch.com
SPORTSCRUNCH_API_KEY=         # the PlayoffOdds account's read-only token
SPORTSCRUNCH_WEBHOOK_SECRET=  # that account's webhook signing secret

# Basic auth for the whole site until launch (D55). The webhook and /up stay open.
SITE_BASIC_AUTH_USER=
SITE_BASIC_AUTH_PASSWORD=
```

## 4. Deploy script

Forge's default zero-downtime Laravel script, with the SSR build, the engine's tools and the solver's Python added:

```bash
$CREATE_RELEASE()

cd $FORGE_RELEASE_DIRECTORY

$FORGE_COMPOSER install --no-dev --no-interaction --prefer-dist --optimize-autoloader

npm ci
npm run build:ssr      # the site's assets and the SSR bundle (Vite+); the Wayfinder plugin calls `php artisan`

# The standings engine: the release built from this commit's crates/ (section 1), checked against its own list of
# SHA-256 sums; then `build:cli` bundles the simulation and checks that the binary is the one for this tree.
GITHUB_TOKEN=$(grep -E '^GITHUB_TOKEN=' .env | cut -d= -f2- | tr -d '"' | tr -d "'")
CRATES_HASH=$(node packages/cli/build.mjs --print-hash)
ASSET_URL=$(curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" \
  "https://api.github.com/repos/rpanella/playoffodds/releases/tags/standings-${CRATES_HASH}" \
  | $FORGE_PHP -r '$r = json_decode(stream_get_contents(STDIN), true); foreach ($r["assets"] ?? [] as $a) { if ($a["name"] === "standings-linux-x86_64.tar.gz") { echo $a["url"]; exit(0); } } exit(1);')
mkdir -p packages/cli/dist
curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" -H "Accept: application/octet-stream" "$ASSET_URL" \
  | tar -xz -C packages/cli/dist
(cd packages/cli/dist && sha256sum -c SHA256SUMS)
chmod +x packages/cli/dist/standings
PODDS_SKIP_RUST_BUILD=1 npm run build:cli      # the tools into packages/cli/dist (gitignored)

# The solver's Python, with the OR-tools version this binary asks for; then the engine has to say that it has it.
/home/forge/standings-venv/bin/pip install --quiet -r crates/standings-clinch/requirements.txt
STANDINGS_PYTHON=/home/forge/standings-venv/bin/python ./packages/cli/dist/standings identity | grep -q '"solver":"'

$FORGE_PHP artisan optimize
$FORGE_PHP artisan storage:link
$FORGE_PHP artisan migrate --force

$ACTIVATE_RELEASE()

# After activation, so the SSR daemon (section 5) restarts in the new release with the new bundle.
# --graceful: not an error when the daemon isn't running, as on the first deploy.
$FORGE_PHP artisan inertia:stop-ssr --graceful

$RESTART_QUEUES()
```

`npm ci` alone, without Forge's `|| npm install` fallback, so a lockfile out of step with `package.json` fails the
deploy instead of installing different versions.

A deploy fails, before anything is activated, when the release for this commit's `crates/` isn't there yet (`curl`
reports a 404; it happens to a deploy started by hand, or by "Push to deploy", while the workflow is still building
after a push that changes `crates/`: deploy again when it has finished), when the download isn't the file its sums
name, when the binary isn't the one for this tree, and when the engine doesn't find its solver. The workflow only
starts a deploy: whether it worked is in Forge, not in the workflow's run.

## 5. Scheduler and queue worker

Set these up after the first deploy, once the site's `current` directory exists.

- **Scheduler:** turn on Forge's Laravel scheduler for the site (`php artisan schedule:run` every minute). It runs the
  daily snapshot at 9:00 ET, the `snapshot:watch` poll every 10 minutes and the `snapshot:clinch` check every 5
  minutes (`php artisan schedule:list` shows all three).
- **Queue workers:** add four workers (Forge daemons), each with sleep `3` and 1 process; all but the long scenarios
  run's with connection `redis`:
  - queue `default`, timeout `600`: the after-finals checks queued by webhooks and polls, which publish odds and standings.
  - queue `clinch`, timeout `420`: the clinch searches queued after a publish with new results (02 §3 step 8), and
    then that snapshot's clinching scenarios (step 9), then, when any of its claims rest on the engine's solver, a
    search of those again without it (D73). Such a claim is pending until that search has confirmed it: pages show
    nothing of it before, and a claim the search contradicts is never shown and is logged as an error; a list with
    such a way then shows none of its ways. A claim the search doesn't settle in its 30 seconds goes to the long
    worker (below). Each job takes
    up to about 4–5 minutes, so they have their own worker and never hold up an odds run. The engine works on
    `SNAPSHOT_ENGINE_WORKERS` lists at once (2 by default), each with a Python helper of its own for the solver; the
    clinch and scenario diagnostics record `solver: false` when it ran without one. On the t3.small the two workers
    can run at once; watch the CPU credit balance and the memory on game days. A job that failed twice shows in
    `php artisan queue:failed`; `php artisan queue:retry all` runs it again.
  - queue `clinch-weeks`, timeout `600`: when each team clinches (D89), queued after each publish that makes a snapshot
    current. It replays the snapshot's first 1,000 sims for up to 5 minutes (`SNAPSHOT_CLINCH_WEEKS_TOTAL_MS`, cut to fit `REDIS_QUEUE_RETRY_AFTER`) at the lowest
    priority (`nice -n 19`), on both vCPUs, so the odds runs and the clinch jobs come first. It peaks at about 260 MB
    (two threads, measured on a week 13 input), alongside the clinch worker's engine and its Python helpers on the
    2 GB server: watch the memory when both run after a game. Until this worker exists, the
    jobs wait in the queue and pages leave the section out; once it runs, the first job covers the current snapshot and
    the rest find it done. `SNAPSHOT_CLINCH_WEEKS=false` turns it off.
  - connection `redis-long`, queue `scenarios-long`, timeout `45600`: the week's long scenarios run (D86), queued
    when a snapshot's scenarios job leaves a list incomplete, one a week. It runs the engine for up to 12 hours at the
    lowest priority (`nice -n 19`), so the site and the other workers come first, then has the clinch worker compute
    the current snapshot's lists again from it. The engine has no memory limit of its own: its helpers and its lists
    of ways take what they need, which on the 2 GB server has not been measured yet.
    `SNAPSHOT_LONG_SCENARIOS=false` turns it off. Its outcome is in the snapshot's `long_scenarios_status` and
    diagnostics (`long_scenarios`). One left `running` after a restart is queued again once by `snapshot:clinch`
    (after its limit and two hours), then marked failed; a failed one isn't retried, and the next snapshot with an
    incomplete list takes another.

    The same worker runs the long search: each claim of the current snapshot that the clinch worker's search left
    undecided is searched once more, for up to 15 minutes (`SNAPSHOT_LONG_REPROOF_SEARCH_MS`), one claim at a time on
    one vCPU, at the lowest priority. A way of a list is shown as soon as its own search has confirmed it; the list
    says it isn't complete until every one of its ways is proved. A claim this search doesn't settle either stays
    pending. It has 6 hours for the claims on one set of results (`SNAPSHOT_LONG_REPROOF_TOTAL_MS`: no search starts
    without the time for one left), waits while a long scenarios run is queued or running, and stops when new results
    come in or a deploy restarts the workers; `snapshot:clinch` queues it again while it has a claim to search. Its
    counts are in the snapshot's diagnostics (`reproof.long`); a search that fails is reported, counted there
    (`failed`) and tried again last. `SNAPSHOT_LONG_REPROOF=false` turns it off. It needs nothing new on the server.
- **After a deploy that adds or changes the scenarios:** snapshots published before it have none, and pages say
  they're being worked out until the next run with a new engine build publishes. Start one with
  `php artisan snapshot:run nfl`; the clinch worker then computes the statuses and the scenarios.
- **SSR server (D56):** add a Forge daemon running `php artisan inertia:start-ssr` from the site's current
  directory. It renders the Vue pages to HTML on port 13714 (localhost only). If it's down, pages still work but
  arrive without server-rendered HTML, so check it after deploys: `curl -s https://playoffodds.com/nfl | grep -c data-server-rendered`
  (with the basic-auth credentials) should print 1.

## 6. SportsCrunch

PlayoffOdds gets its own SportsCrunch user, separate from PoolCrunch's. Create it on the SportsCrunch server with
`php artisan make:filament-user`. It can't log in itself (SportsCrunch's panels only admit the admin), so set it up
as the admin: in the API panel (`https://sportscrunch.com/admin/api`), open Users, then the PlayoffOdds user, and:

1. Set its webhook URL to `https://playoffodds.com/webhooks/sportscrunch`.
2. Generate a signing secret and put it in `SPORTSCRUNCH_WEBHOOK_SECRET`.
3. Create a read-only token and put it in `SPORTSCRUNCH_API_KEY`.
4. Make sure webhook sending is switched on in SportsCrunch's production environment.

## 7. First run

On the server, from the site's directory (`/home/forge/playoffodds.com/current` with zero-downtime deployments):

```bash
php artisan sportscrunch:sync nfl                 # 32 teams, 272 games
php artisan snapshot:backfill nfl 2026            # one snapshot per day from Sep 9; about 10 minutes
php artisan snapshot:run nfl                      # a live snapshot now; becomes current
php artisan sportscrunch:webhooks nfl --subscribe # subscribe to the season's game updates
php artisan snapshot:list                         # the newest runs, * marks the current one
```

Then send SportsCrunch's test webhook from its admin. The response should be `200 {"status":"ignored","resource":"test"}`,
which proves the URL, the signature and the firewall path. A bad secret gives `401 invalid signature`.

Checks:

- `https://playoffodds.com` asks for the basic-auth credentials; `https://playoffodds.com/up` doesn't.
- With the credentials, `/`, `/nfl`, `/nfl/seeds`, `/nfl/buffalo-bills` and `/methodology` load, and their HTML
  contains the tables (server-rendered).
- `php artisan schedule:list` shows `snapshot:run nfl --trigger=scheduled` daily at 14:00 UTC and `snapshot:watch` every 10 minutes.

## 8. Game day

- A final should produce a `game_final` snapshot within about 2 minutes by webhook (90-second debounce plus the run),
  or within 10 minutes by the poll.
- `php artisan snapshot:list` shows each run's trigger, status and error; `--failed` shows only failures.
- The queue worker's log (Forge, daemon logs) and `storage/logs/laravel-*.log` show webhook rejections and job errors.

## 9. Monthly patching

Forge applies Ubuntu's security updates automatically. Once a month, in a quiet window (a weekday morning, not a game
day), run this as a Forge recipe as `root`. It also updates PHP and nginx, which come from a package source the
automatic updates skip, and reboots if a kernel update needs it.

```bash
#!/bin/bash
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get -y -o Dpkg::Options::="--force-confdef" -o Dpkg::Options::="--force-confold" upgrade
apt-get -y autoremove
if [ -f /var/run/reboot-required ]; then
    echo "Reboot required; rebooting"
    reboot
fi
```

App dependencies are separate: run `composer audit` and `npm audit` locally and update through a normal deploy.
