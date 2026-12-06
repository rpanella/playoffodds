# Features 13 — Leverage, Tonight, and Rooting Guides

**Status: built (D87, D88, 2026-12-05).** All values are simulation estimates. Built: counts in the main run for every game still to play, paired runs forcing each of this week's games both ways (§2), a league "this week" page (`/nfl/week`) and, on team pages, a rooting guide for the week, what each of the team's games left is worth and the biggest other games after this week, all as wireframe sections.

## 1. What it shows

For a team **T** and an upcoming game **G**, the key numbers are T's playoff odds if each side of G wins:

> "Bills playoff odds: 61.3% if the Jets win vs 55.1% if the Dolphins win."

- **Swing** is the difference between those two numbers.
- **Leverage** for ranking combines the swing with how uncertain the game is, for example `swing × 2·p·(1−p)` for a two-outcome game. The index is used only to rank; pages show the conditional numbers.

## 2. How to compute it

There's no need for extra simulation runs. During the normal snapshot run, the engine can accumulate conditional counts for games in the next few days: for each game × outcome × team, count playoff appearances (and other headline outcomes) in the worlds where that outcome happened. This gives every game's split for every team in one pass, without storing per-sim results.

Store the results in a `game_conditionals` table per snapshot with the counts, so pages can show sample sizes and hide noisy rows.

**As built (D87):** for every game still to play, by result (home win, away win, tie), the sims with that result and, for each team, how many of them it made the playoffs, won its division and took the No. 1 seed in. A team that reaches no target under any result has no row. They're written when a snapshot becomes current and kept while it is one of the season's three latest published snapshots (the current one always): pages read the current one's, and history keeps only the team odds. A game SportsCrunch drops takes its rows with it. On the 2026 week-13 input (94 games left, 100k sims) the counting adds about 7% to a run and 230 KB to its output, about 2,600 rows.

**Noise.** A swing comes from two sets of sims, so it carries their sampling error: about 0.3 points for a team near 50% in an even game at 100k sims. A swing under a point, or within two standard errors, is shown as "barely matters" rather than ranked; a result with fewer than 200 sims gives no odds and no swing, shown as too few simulations to say (ties never show). Each game is ranked by the target it moves most beyond the noise.

**Counted, not forced.** These are the odds in the worlds where the game went that way. A team that wins was on average a little stronger in that world (the drift walk), so its other games went a little better too; forcing the result, as the picker will, leaves everything else alone. The difference should be small (D60: tripling the drift barely widens win totals).

**Paired runs for this week's games (D88).** Each of this week's games (the scenarios' window) is played twice on each of 20,000 sims, with the same drift and every other game's result, once with each side winning; the bracket isn't played. Per team and target: the sims it reached the target in with the home win forced, with the away win forced, and in exactly one of the two. The swing is (home − away) / sims, with standard error √((disagreements / sims − swing²) / sims), which shrinks with how rarely the game changes the outcome rather than with how many sims had each result. A job on the clinch queue runs them once a snapshot is current (`game_paired_odds`, kept like the counts); pages use them for this week's games once written and the counts until then. On the 2026 week-13 input (15 games): 11 s on 2 threads here (about 19 s on the server), a median standard error of 0.01 points against 0.18 counted; the counted swing for a team's own game ran on average 0.6 points larger than the forced one (at most 1.8), the strength a win implies in the counted worlds.

## 3. Surfaces

- **`/nfl/tonight`, or "this week" for the NFL:** upcoming games ranked by league-wide leverage. Each card shows the most affected teams and their conditional odds.
- **Team rooting guide:** the team's own game first, then other games by how much they matter to this team, with "root for X".
- **Schedule badges:** high, medium or low stakes on the team's upcoming games.
- **"Best case this week" link:** opens the picker with the favorable outcomes as one joint scenario.

## 4. Rules

- **Swings are not additive.** "Everything goes right" is a joint scenario computed by the picker, never a sum of individual swings.
- **Hide noisy rows.** Rows where one outcome has too few matching sims are hidden.
- **No clinch claims.** A conditional 100% is not "clinches"; that needs a proof ([features/14](14-clinch-magic-elimination.md)).
- **Multi-outcome games.** For NHL (and NFL ties), outcomes have more than two classes. Keep them separate, for example "needs a regulation loss", or pool them with a stated rule.
- **Live in-game odds** are deferred until a live win-probability feed exists. The approach would be interpolating between the two pregame branches.
