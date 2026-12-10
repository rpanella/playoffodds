# 02 — Data Model, Snapshots, and Publishing

**Status: DRAFT v3 (2026-10-21).** Simplified per D46. Column lists are a starting point for migrations, not a frozen schema.

Laravel keeps a local mirror of the SportsCrunch data it needs, runs simulations into immutable snapshots, and serves every page from local tables. Page requests never call SportsCrunch or run a simulation (D40).

## 1. Terms

| Term | Meaning |
|---|---|
| `as_of` | The instant a snapshot represents: games final before it count as played. Not the time the job ran. |
| snapshot | One simulation run for a league-season at an `as_of`. Immutable once published. |
| current | The snapshot the site shows now, via a per-league-season pointer. |
| daily point | For history charts: the last published snapshot of each league-local day. |
| `live` / `reconstructed` | Whether a snapshot was computed at the time, or backfilled later from SportsCrunch's historical data (D46). |
| if season ended | Standings and seeds from applying the tiebreak procedures to games played so far. This is what the site shows as current standings. |
| clinch status | Clinched / eliminated / alive per team and target, computed by PlayoffOdds's clinch check (D50, [features/14](features/14-clinch-magic-elimination.md)). Never inferred from a probability. |
| official | A league-recognized clinch/elimination marker crawled by SportsCrunch; used as a cross-check and to fill gaps when the league announces first. |

## 2. Tables (MySQL database `podds`, D19)

### Mirror of SportsCrunch data

| Table | Key columns |
|---|---|
| `leagues` | `id`, `code` (`nfl`), `name`, `timezone`, `daily_snapshot_time` |
| `seasons` | `id`, `league_id`, `year`, `sc_season_id`, `status`, regular and postseason start and end dates, `synced_at` |
| `teams` | `id`, `league_id`, `sc_team_id`, `slug` (`buffalo-bills`), `name` (`Buffalo Bills`), `location`, `short_name` (`Bills`), `abbreviation` (`BUF`; the engine's team ID is `nfl-buf`), `primary_color`, `secondary_color` |
| `season_teams` | `id`, `season_id`, `team_id`, `conference` (`AFC`, mapped from SportsCrunch's full name in `config/leagues.php`), `division` (`AFC East`) (alignment is per season) |
| `games` | `id`, `season_id`, `sc_game_id`, `home_season_team_id`, `away_season_team_id`, `start_at`, `week`, `season_type`, `neutral`, `status`, `home_score`, `away_score`, `end_type` (null until NHL), `p_home`, `p_source`, `odds_snapshot_id`. `status` is SportsCrunch's as sent (`scheduled`, `scheduled-tbd`, `live`, `final`, `postponed`, …); only regular and postseason games are copied |
| `official_statuses` | `season_team_id`, `target`, `status`, `source`, `observed_at` (from the SportsCrunch crawl, when it exists) |

### Snapshots and results

| Table | Key columns |
|---|---|
| `snapshots` | `id` (ULID), `league_id`, `season_id`, `as_of`, `trigger` (`scheduled`, `game_final`, `backfill`, `manual`), `origin` (`live`, `reconstructed`), `status` (`pending`, `running`, `published`, `failed`), `clinch_status` (`pending`, `done`, `skipped`, `failed`; step 8), `clinch_fallback_id` (step 8), `input_path`, `input_sha256`, `content_sha256` (the input without `as_of`, the seed and the probabilities; step 4), `results_sha256` (the final games and scores, for the after-finals check), `standings_sha256` (what the standings tool reads, with its build; step 6), `engine_build` (hash of the two CLI bundles), `seed`, `sims`, `engine_version`, `standings_version`, `rules_id`, `runtime_ms`, `diagnostics` (json), `error`, `superseded_by_id`, `created_at`, `published_at` |
| `current_snapshots` | `season_id` (primary key; the season implies the league), `snapshot_id`, `created_at`, `updated_at` |
| `snapshot_standings` | `snapshot_id`, `season_team_id`, `wins`, `losses`, `ties`, `win_pct`, `division_rank`, `conference_rank`, `seed` (if season ended, nullable), `extras` (json: division/conference records etc. for display) |
| `team_odds` | `snapshot_id`, `season_team_id`, `p_playoffs`, `p_division`, `p_top_seed`, `p_seed` (json array), `p_round` (json), `p_champion`, `wins_mean`, `wins_p10`, `wins_p50`, `wins_p90`, `wins_hist` (json) |
| `clinch_statuses` | `snapshot_id`, `season_team_id`, `target` (`playoffs`, `division`, `top_seed`), `status` (`clinched`, `eliminated`, `alive`), `controls_destiny` (bool for alive teams: winning out clinches; null once clinched or eliminated), `timed_out` (bool: a search hit its limit, so `alive` claims nothing), `method_version` (`exact-tiebreaks@1`; `conservative-bnb@1` before 2026-11-22), `details` (json, for a witness summary later). The clinch run's time and timeout count go in `snapshots.diagnostics.clinch`, with `copied_from` when copied (step 6) |

**Game probabilities on `games` are the current snapshot's**, not a synced copy. The sync never writes `p_home` or `p_source`. The publish step writes them from the input of the snapshot that becomes current, with `odds_snapshot_id`, so a page's game probabilities always match the odds shown beside them. Only current values are kept. Pages that show game probabilities (the team page's remaining schedule, the API's team endpoint) need only those, and the picker reads the current input file. Each snapshot's stored input already holds the probabilities it used, so history is there if a feature ever needs it.

Store probabilities as decimals in [0, 1], for example `DECIMAL(7,6)`. Later features add their own tables, such as `game_conditionals` for leverage, a scenario cache for the picker, and push subscriptions.

## 3. Snapshot job

1. **Trigger.** Runs daily at the league's snapshot time and after game finals. A run follows every final by default; set `snapshots.after_finals.mode` to `window` to wait until no game is in progress (D53). Triggers come from SportsCrunch's webhook, with a 10-minute poll while games are in progress as the fallback (D54, [03](03-sportscrunch-integration.md) §5). Triggers within 90 seconds share one run. Backfill and manual runs come from artisan commands.
2. **Sync.** Refresh the mirror for the league-season from SportsCrunch: teams, alignment, games and scores (`sportscrunch:sync`). Probabilities and matchup odds are not mirrored; step 3 fetches them.
3. **Build input.** Build `SimInput` ([01](01-simulation-engine.md) §2) from local tables with the cutoff at `as_of`, plus `historical-odds?at=` and `matchup-odds?at=` fetched at that instant. A game counts as final only if SportsCrunch has it final (or forfeit) and it started before `as_of`; canceled stays canceled; everything else is scheduled with its probability. A game that kicked off before `as_of` without a result (being played, or not yet marked final) isn't in `historical-odds` at `as_of`, which lists only games yet to start, so it takes its odds from a call one second before its kickoff. So a backfilled day simulates games that hadn't been played yet. Postseason games are left out until postseason resume (M4).
4. **Skip if nothing changed.** Skip, creating nothing, when the latest published snapshot up to this `as_of` has the same `content_sha256` and `engine_build`, and no game or matchup probability has moved by more than 0.002 (`snapshots.skip_tolerance`). An exact hash of the whole input would never match: SportsCrunch's projections drift by about 0.0001 a minute on their own, because its predictor weights games by elapsed time.
5. **Store input.** Gzip the input and write it to `snapshots/{league}/{season}/{snapshot_id}.json.gz` on the artifact disk (S3 in production), then record the sha256.
6. **Run.** Spawn the engine CLI (`node packages/cli/dist/simulate.mjs`) with Laravel's `Process` facade, with a timeout, and parse the output JSON. Standings and clinch statuses depend only on results and schedule, so the run splits by what changed (D61):
   - **Results unchanged** (an earlier published snapshot has the same `standings_sha256`: alignment, schedule, results and the standings tool's build, but not `as_of`, dates or probabilities): copy its standings, and its clinch statuses if they're written. Most runs are like this, because the daily run and every run whose odds moved without a new result only change probabilities.
   - **Results changed:** run the standings CLI (`standings.mjs standings`, for "if the season ended") on the same input. The clinch statuses come from step 8.
7. **Publish.** In one database transaction, insert `team_odds` and `snapshot_standings` (and copied `clinch_statuses`), mark the snapshot `published`, and upsert `current_snapshots`. If the snapshot becomes current, also write each remaining game's `p_home`, `p_source` and `odds_snapshot_id` from its input. A backfilled snapshot older than the current one doesn't.
8. **Clinch statuses** ([features/14](features/14-clinch-magic-elimination.md)). When they weren't copied, a snapshot that becomes current is marked `clinch_status = pending` and, after the publish commits, queues `ComputeClinch` on its own queue (`snapshots.clinch_queue`, default `clinch`) with its own worker. A search can take minutes (up to 3), so it never holds up the next odds run. The job runs the clinch CLI (`standings.mjs clinch`) on the stored input and writes `clinch_statuses` in one transaction. Shortcuts and safeguards:
   - If another snapshot with the same results has its statuses by then, the job copies them.
   - If a newer published snapshot with other results exists, the job skips the search (`skipped`): it would never be current again.
   - If a deploy installed another standings tool since the publish, the job skips the search: its statuses wouldn't match the standings shown or the hash others copy by. The next run computes them under the new tool.
   - A backfilled snapshot that doesn't become current skips it at publish, since history pages don't show clinch statuses.
   - Every job outcome (`done`, `skipped`, `failed`) is set under a row lock and only from `pending`, so a late or repeated job can't undo another's result.

   **Until the statuses are written**, pages show those of `clinch_fallback_id` (`LeagueOdds::clinchSnapshot`). At publish, the run sets it to the latest earlier snapshot with statuses, but only when the new input only adds results to that one's (`InputBuilder::extendsResults`): the same engine build, alignment and games, every earlier result unchanged and every newly decided game played. Then everything that snapshot proved still holds, since a clinch holds for every way the open games end. So at worst a new claim shows up a few minutes late. The check is made once, at publish, against the latest snapshot with statuses then; if its stored input can't be read, there's simply no fallback, and the odds still publish. After a corrected score, a cancellation or any other schedule change there's no fallback, and pages show no claims until the search finishes. "Controls its own destiny" can stop being true after a loss, so it's hidden while the statuses come from a snapshot with other results.

   **Recovery.** A job that fails twice marks the snapshot `failed` (error in `diagnostics.clinch`) and leaves it published; `php artisan queue:retry` runs the search again, and so does the next run with new results. The scheduler runs `snapshot:clinch` every 5 minutes. It queues the search for any current snapshot still `pending` (its job never reached the queue, for example with Redis down at publish), which job uniqueness makes safe to repeat, and marks a pending snapshot that is no longer current `skipped`. It also marks snapshots published by the pre-split code during a deploy as `done`.
9. **Clinching scenarios** ([features/14](features/14-clinch-magic-elimination.md) §5, D62). They depend on the results, schedule and which week is next, so a snapshot carries `scenarios_sha256`: the standings hash's inputs plus the week of every game still to play. At publish, the run copies the scenarios of an earlier snapshot with the same hash (`scenarios_status = done`); otherwise a snapshot that becomes current is `pending`, and one that doesn't is `skipped`. The scenarios skip what the clinch statuses settle, so `ComputeScenarios` is queued once the statuses are written: at once when they were copied, otherwise by the clinch job when it finishes. It runs on the clinch queue and worker, with the same safeguards as step 8: it copies from a snapshot with the same hash that got its scenarios first; it is skipped when a newer snapshot with another hash is out, when the statuses were skipped, or when a deploy changed the standings tool; and outcomes are set under a row lock, only from `pending`. The job runs `standings.mjs scenarios` on the stored input with the statuses and writes `clinch_scenarios`, with game and team IDs mapped to local ones. Pages show only the current snapshot's own scenarios: unlike a clinch, a list from before a result came in is out of date. While the job runs, they say the scenarios are being worked out. `snapshot:clinch` queues pending scenarios whose statuses are settled and skips those no longer current. Each run starts from the season's latest lists whose results it only adds to, kept beside each snapshot's input with the standings build that made them (D86). When the job leaves a list incomplete, the week gets one long run on its own queue and worker (`long_scenarios_status`), and once it's done the current snapshot's lists are computed again from it (`RefreshScenarios`).
10. **On failure** at steps 3–7: mark the snapshot `failed` with the error, leave `current_snapshots` untouched, and alert after repeated failures.

Runs hold a cache lock per season, so two runs can't race on the current pointer. The clinch and scenario jobs don't take it: they write only their own snapshot's rows. The seed is the snapshot ID. As built in M1: `snapshot:run` (live, or `--at=` to reconstruct), `snapshot:backfill` (one per day at the league's snapshot time) and `snapshot:list`; the scheduler runs `snapshot:run` daily at each league's time. The after-finals trigger and the queue (Horizon/Redis in production) come with the webhook step.

## 4. Reproducibility and corrections

- To reproduce a snapshot, re-run the CLI on its stored input with its seed and the same engine and standings versions (both are in the CLI's output). Tag engine versions so old builds can be checked out. Input files are small (an NFL season is well under 1 MB), so keep them all.
- If SportsCrunch later corrects a score or a probability was wrong, re-run for the same `as_of`. The new snapshot sets `superseded_by_id` on the old one; charts use the newest non-superseded snapshot; the old one remains in the database.

## 5. History and movement

- A chart series is, for each league-local day, the team's value from the last published, non-superseded snapshot of that day. The NFL chart may label points by week.
- Movement is the change between current and the daily point 1 day or 7 days earlier, shown with both endpoints ("62% → 34%").
- **Backfill (M1).** For each day of the 2026 NFL season before the pipeline went live, build the input with `as_of` at that day's snapshot time:
  - games final before `as_of` count as played;
  - remaining-game probabilities come from `GET /historical-odds?at=` and matchup odds from `GET /matchup-odds?at=` at the same instant;
  - these snapshots are `origin = reconstructed`.
  - Note that SportsCrunch fixed stale NFL look-ahead lines on 2026-09-22 ([03](03-sportscrunch-integration.md) §6), so reconstructions of earlier dates may differ from what was served then. The label covers this.
- Days with no games still get a daily point, but only if inputs changed (for example, lines moved).

## 6. Serving

- Pages read `current_snapshots` and then that snapshot's rows. Odds and standings never change once published, but clinch statuses can arrive minutes later (§3 step 8), so a response cache must key on the snapshot ID and its `clinch_status`.
- Show `as_of` on every page.
- Show a stale banner when the current snapshot is older than a league threshold, or when a game went final more than about 2 hours ago and isn't reflected.
- If a league-season has no current snapshot, show a plain "not available yet" state.

## 7. Later

- `game_conditionals` for "if X wins" splits, accumulated by the engine during the normal run and written for a snapshot that becomes current and kept while it is one of the season's three latest published snapshots (D87, [features/13](features/13-leverage-rooting.md) §2); `game_paired_odds` for this week's games forced each way, from a job on the clinch queue once a snapshot is current (D88); `clinch_week_odds` for when each team clinches, from a job on its own queue once a snapshot is current, kept for the season's two latest runs (D89, [features/14](features/14-clinch-magic-elimination.md) §9).
- Per-sim outcome storage (compact binary), only if server-side picker refinement needs it ([features/12](features/12-interactive-picker.md) §6).
- Separate intraday and daily history if charts need it.
- Retention/pruning if artifact storage grows (it won't for inputs alone).
