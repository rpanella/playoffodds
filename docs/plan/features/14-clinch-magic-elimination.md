# Features 14 — Clinch, Elimination, Scenarios, and Magic Numbers

**Status: DRAFT v3 (2026-10-21).** Per D50, PlayoffOdds computes these itself. NFL clinch/elimination statuses ship at launch (M2/M3); this week's clinching scenarios are the first M4 item; MLB magic numbers ship with MLB (M6); NBA and NHL with their onboarding (M5).

## 1. Why this is separate from the simulation

A simulation estimates. 100k simulated seasons can miss the one rare path where a team falls out, so a simulated 100% never means clinched. A clinch is a statement about **every** way the remaining games could go, under the real tiebreakers. That needs a search, not sampling.

The code lives in `@playoffodds/standings` (`computeClinch`, [04](../04-standings-tiebreakers.md) §10). It reuses the same rules modules and is available to SportsCrunch through the same CLI.

## 2. Targets and statuses

**Targets** come from each league's rules module. NFL: playoff spot, division title, top seed (the only bye). Later, other seeds, for example "clinched at least the 4 seed".

**Statuses:**

| Status | Meaning |
|---|---|
| `clinched` | No legal completion of the season keeps the team out of the target |
| `eliminated` | No legal completion puts the team in the target |
| `alive` | Neither proven (yet) |

Plus **controls its own destiny**: if the team wins every remaining game, it clinches regardless of other results. This uses the same check with the team's games fixed as wins (ties count as not winning).

## 3. Method

For team **T** and target **X**:

- **Clinched?** Search for any assignment of remaining results (NFL: home win, away win or tie for every game) in which T misses X. If none exists, T has clinched X.
- **Eliminated?** Search for any assignment in which T reaches X. If none exists, T is eliminated from X.

### Tiebreakers in the search (D58, built 2026-11-22)

Each assignment is judged with the full NFL procedure, the same rules module the standings use (`packages/standings/src/clinch/exact.ts`). A `clinched` or `eliminated` result holds under the real tiebreakers.

- **What can't be known yet counts against the claim.** Points scored and allowed in games not yet played, net touchdowns and coin tosses: wherever a tie reaches one of those steps, the search tries every club as the winner. Once every game is final, real points are used.
- **Bounds.** At every node the points-only search (below) runs twice: with ties in percentage given to the search, and with ties given against it. No witness in the first means none exists under any tiebreakers, so that branch is pruned. A witness in the second holds whatever the tiebreakers say, so the search stops. Only in between, where the answer depends on tiebreakers, does it branch.
- **What it branches on.**
  - T's own remaining games are fixed first: lost when looking for a miss, won when looking for a make. A better result for T can only help it, because percentage comes before every tiebreaker.
  - After that, only games of clubs that can still finish level with T. Clubs sure to finish above or below T can't change T's outcome by who wins among them, so their games stay open.
- **Strength of victory and schedule** use final-season percentages.
  - While games that move them are still open, the exact range of the difference between two clubs is computed game by game.
  - If that leaves the step undecided, the club that comes out best is first treated as the search's own choice. A witness that depends on that choice must then be checked.
  - *Conditions on the open games* (D71). Each such choice is a set of linear conditions on the open games' results: the chosen club at least level with each other club in the tie (the difference is linear in each game's result). For a witness that rests on choices, the search looks for results that meet all their conditions with a short primal-dual search (`clinch/linear.ts`). If none can, with an exact proof in whole numbers (multipliers that add the conditions into one no results can meet, a Farkas certificate), that way the steps go can't happen and is dropped. If results are found, they are played and the procedure runs again; a witness that no longer needs a choice is real. Only when neither settles it does the search branch on the open games that decide it, up to three deep. Those games are between clubs that can't finish level with T, so no bound changes and each branch judges the completion again.
- **Tiebreaks known in advance tighten the bounds.** Some ties with T already have a known winner, and the bounds count such a club for or against T without branching on it.
  - *T's own division* (D64, D66, D68). Clubs level with T are ranked by the division order, and a wild-card tie only considers each division's highest-ranked club, so that order decides between T and a rival. It picks one club at a time from a shrinking set of level clubs. A rival ranks ahead of T if T can't be picked first from any set holding both. The order's first four steps are checked in turn (head-to-head among the set, division record, common games, conference record). T is out of the set at a step where some club is surely ahead of it there. The check moves on to the next step when a club that must stay ahead of T (the rival, here) is surely at least as good as T there (D68): then if T survives the step so does that club, and either nobody drops out and the next step decides, or the procedure restarts with a smaller set holding both, which is checked too. The division procedure restarts whenever a club drops out (two clubs left restart at the two-club steps, three at the three-club steps, and a division has four clubs). Otherwise T might come out first. Before D68 the check moved on only when every club was decided and equal at the step. The reverse settles a rival behind T. Common games are those against the opponents every club in the set is scheduled to play: in a tie the search judges, every level club's games are decided, so those are the games the step counts. The steps are read from the rules, in their order, up to the first step not among these four; and the settlements that depend on the wild-card order (rivals for a playoff spot, other divisions' clubs) are made only when it is the NFL's (each division's highest-ranked club, head-to-head or sweep, then conference record). Example: the 2026 Seahawks swept the Cardinals, and the Cardinals only split with the Rams, so in a tie of the two or of all three the Seahawks are ahead of the Cardinals at head-to-head; at the same record they rank ahead of the Cardinals. (A sweep alone isn't always enough: in a three-way tie the swept club can still have the best head-to-head among the three.) Common games and conference record came with D66: with a Seahawks–49ers tie in the Cardinals' first playoffstatus case, the search ran 20 s without deciding it; settling ties at either of those steps proves the elimination in 0.06 s. Moving on when a club that must stay ahead is surely as good (D68) proves the 2026 Colts out of the top seed after week 11 in 0.4 s, which before ran out of its 60 s; it took `computeClinch` for that week from 61 s to 0.4 s.
  - *Another division.* A club that T never beat and that is sure of a better conference record ranks ahead of T in any wild-card or seeding tie where it is its division's highest-ranked club. T can't win a head-to-head step or sweep against it, it can't be swept, and it is ahead at conference record. The bounds take the clubs that count against T as including each division's winner, so the division's other level clubs must surely rank below such clubs in its order (D64). Before D64, every level club of the division had to qualify. Example: after the Lions–Bears tie in the Cardinals' first playoffstatus case, the Lions and Bears finish above the Cardinals, and of the North's other clubs only the Vikings and Packers can finish level with them. The Vikings are sure to beat the Cardinals at conference record, and they swept the Packers, so at the same record they rank ahead of the Packers and count against the Cardinals.
  - *The reverse holds too:* T never beaten by the club and sure of the better conference record. Then the club can't come out first while T is in the tie. That needs T to be its division's highest-ranked club in every tie, so every rival that can finish level must be settled behind T. The club's other level division rivals must rank above it, so the bounds still take a counting club as the winner. The first version of D64 lacked this second condition; the scenario oracle tests caught it.
  - Conference record applies only if every club in the tie has conference games, so any club that could be level with T needs some. Real NFL schedules always have them; a review found a false elimination on a short test schedule without this check (2026-11-22).
  - *The search branches first on the clubs blocking a settlement* (D64): a level club whose tie with T isn't settled yet, and every level club of a division where the order condition fails. Deciding those games first settles ties that prune whole subtrees.
- **The targets nest.** The top seed is a division winner, and every division winner makes the playoffs. So the division title, the cheapest search, answers the others where it can: clinching it clinches a playoff spot, and a completion in which T wins it is one in which T makes the playoffs. Likewise a playoff elimination eliminates T from the division and the top seed. Without this, the 2024 Bills' playoff spot came two weeks after their division title: the division search proved it in 17 steps after week 13, while the playoff search ran 10 minutes without finishing.
- **Result order.** A proof tries every result, so the order only changes how soon a witness turns up, but a fixed order can wander for minutes (2025 Titans after week 12: 6 minutes to find they could still make the playoffs). For a game between two clubs that could finish either side of T, the first try is chosen by the target:
  - Making the playoffs: the club ahead wins, piling wins on clubs that are above T anyway.
  - Missing the division or the top seed: also the club ahead, because one club above T is enough.
  - The other questions: the club behind wins.

  Against a club that can't finish level with T, the one that can loses in a make search and wins in a miss search. Over every 2020–2025 search from week 9 on, measured before the flow check below, this took about 20% less time than trying the home team first. No answer changed.

  For a game of a club blocking a settled tie (D64), the results that settle the fewest ties against a witness come first. In a make search those are clubs settled ahead of T; in a miss search, clubs settled behind it. A witness often needs the one result that keeps a tie open, and ruling out the others can take minutes. Example: the 2026 Cardinals can still make it after a week 12 with the Lions beating the Bears and the 49ers beating the Seahawks, but only if the Packers beat the Bears again, so that the Packers lead the North's level clubs. With the Bears tried first, the search ran 30 s without an answer. Now it finds the witness in 3 s.
- **Restarts** (D67). Even with that order, a search can spend minutes in a subtree without a witness that another order leaves at once. So each search runs 200 nodes in its own order, then up to 16 attempts in perturbed orders, then its own order to the end. A perturbed order adds repeatable noise to which game comes next, flips the first result for some clubs, and in every fourth attempt tries a tie first between two clubs that can be level. The attempts get node limits in the Luby pattern (100, 100, 200, 100, 100, 200, 400, …), 4,000 nodes in all and at most a third of a test's node budget. An attempt that ends within its limit is the answer, witness or proof, since every order tries every result of every game it branches on. Example: after a 2026 week 12 with the Bears beating the Lions, the Cardinals can still make it, but the search ran 20 s without finding how. A perturbed attempt finds it in 0.2 s.
- **Forced losses** (D67). When looking for a way T wins the division or the top seed, every rival must finish below T, or level without being settled ahead of it. A rival one point from that, with games left, must lose all of them, so the search plays them as losses at once, and their opponents may then run out of room in turn. A rival already past it, or two with no room meeting, ends the branch.
- **Budgets.** Searches run in two passes.
  - First pass: every search gets 1 s, and controls-own-destiny 50 ms.
  - Second pass: for teams with a status still undecided, unfinished searches get 60 s each, playoff and division searches first. Top-seed elimination for weak teams (can they still be the #1 seed?) is the slowest question and the least useful, so it only gets the time left over.
  - A whole run starts no search after 3 minutes. Searches check the clock every few dozen steps, so a run or search can end slightly past its limit.
  - A search that runs out, or never runs, returns `alive` with `timed_out`, never a claim.

  Tests use a node budget instead, and one pass, so every machine checks the same claims.
- **Checks** (`packages/standings/test/exact.test.ts`, `clinch.test.ts`):
  - On random seasons, an unreduced oracle covers every completion of every open game and every way the unknowable steps could break. The search must match it exactly. Breaking either the own-games rule or the "can't finish level" rule makes these tests fail. With no refinement or the default (3), and in the statuses `computeClinch` reports (including those taken from another target), every claim must hold.
  - Ten of those seasons are scheduled like the NFL's, with division rivals playing twice and the open games mostly division games, for the ties settled in advance (D64). They were picked from a sweep of 3,000 such seasons (576,000 questions, no mismatch with the oracle). Each catches some wrong version of the settling: only pairs of rivals checked, division record used before head-to-head is decided, or another division's clubs settled without the order its winner needs, on either side. Four more have 40% of division games taken out, so some rivals meet once or never, and one has none, so no club has a division record (sweeps of 1,000 and 300 such found no mismatch). A division of 33 level clubs checks that past eight, nothing is settled: a review found that 32 level rivals overflowed the count of sets to check, settling every tie. Forced losses (D67) are checked by the same seasons: forcing them for a playoff spot or in a miss search fails on all of them, forcing them a point early on two. A sweep of 3,000 seasons (and 1,300 with division games dropped) found no mismatch with restarts and forced losses, and a review case checks that the restarts keep within their share of a node budget. Three more seasons come from a second sweep of 3,000 (and 1,300 with division games dropped), with common games and conference record settled too (D66, no mismatch): each catches common games skipped or compared after conference record, and two catch common opponents taken from games already played. With D68, moving on whenever no club surely beats the one checked fails on most of the seasons, and moving on for any club as good, not one that must stay ahead, on two more added for it (no mismatch in another sweep of 3,000 and 1,300). A league whose division order puts conference record before common games checks that the steps come from the rules (a review found the NFL's order hard-coded).
  - Once a season is over, every 2020–2025 team and target is decided, and matches the final standings.
  - Replaying 2020–2025 week by week, every claim holds in the final standings.
  - Replaying week by week (each week's last kickoff slot), no claim comes in an earlier week than the league's.

The official marker crawled by SportsCrunch remains a cross-check, and still fills the gap when the league announces first.

### Points-only search (D57)

The search space is far too large to enumerate: about 80 remaining NFL games in Week 14 means 3^80 combinations. Two candidate approaches, to be chosen in the spike:

- **Integer program.** Binary variables per game outcome, team win totals as sums, and constraints expressing "T finishes outside the target" (including division-winner rules). Solve with a mature solver compiled to WebAssembly (for example HiGHS) so it runs inside the Node CLI. Elimination problems of this kind are known to solve quickly in practice.
- **Custom branch-and-bound** over games involving teams in contention, with win-total bounds for pruning.

Either way, cap each problem's time. A timeout returns `alive` (no claim) and is logged.

**Decided by the spike (2026-11-21, D57): branch-and-bound.** It was the whole check at first. Since D58 it provides the bounds above.
- **Dominance first.** Both questions are monotone in the other teams' points. A clinch search therefore has the team lose all its remaining games and every contender beat every non-contender. An elimination search does the reverse. Only games between two contenders branch.
- **Contenders** are conference teams (division rivals, for the division title) that can still finish level with the team or better (clinch search), or strictly better (elimination search).
- **The goal** counts the teams that rank against the team, division by division. A clinch fails if a rival is level or better and at least three non-division-winners are; the division title and top seed are simpler. Code: `packages/standings/src/clinch/`. Benchmark: `scripts/clinch-spike.ts`.
- **Division and top-seed eliminations by flow (2026-11-22).** For these, every contender must stay below the team. That is the baseball-elimination problem, which a max flow answers exactly: each game hands out 2 points (2-0, 1-1 or 0-2, so ties are covered), and each club can take points until it would count. Searching game by game could take minutes when the answer is no (2024 Giants' top seed after week 10: 48 million nodes for one bound). The flow takes microseconds. A test checks it against brute force on 2,000 random problems.
- **Dominance inside the search (D69).** Once a contender's flag is settled, the same at its fewest and most points, its games can't change it. A game between it and an unsettled contender then goes the way that helps the search (the unsettled club takes both points in a clinch search, none in an elimination search), and a game between two settled ones can't matter. Both are set at once, which can settle more contenders, so it repeats; the search branches only on games between two unsettled contenders. Each rule-out on the 2026 Cardinals list (§5) went from 5.9 ms to 0.08 ms. A test checks the search against brute force on 3,000 random problems of every question and target, and fails when the set result is the one that hurts the search.
- **Spike results:** 6,912 real problems with no disagreements against the HiGHS integer program. The median problem had 2 branching games and the largest 34. Branch-and-bound took at most 8 ms per problem.
- **Correctness checks** (`packages/standings/test/clinch.test.ts`):
  - On random seasons, all three searches match an unreduced brute force.
  - Random completions run through the full NFL procedure never contradict a claim.
  - Replaying 2020–2025 week by week, every claim holds in the final standings.

### Screen with the simulation

Only teams the simulation puts at or very near 0% or 100% for a target need a search. If simulated worlds already show both outcomes, the team is `alive`. This keeps a snapshot to a handful of solver calls. **Not needed at launch (2026-11-21):** with the points-only search, all 32 teams × 3 targets took under 20 ms, so every snapshot with new results checks everything (one without copies the last statuses, D61). With exact tiebreaks (2026-11-22) runs take longer, but the slow searches are for teams the simulation puts at or near 0% or 100% (weak teams' top seed, the 2023 49ers' playoff spot), which a screen would still search.

## 4. Validation

- **Exhaustive cross-check:** on small synthetic leagues and on the last week or two of real seasons (where full enumeration is feasible), compare against brute force over every outcome combination. There must be zero cases where we claim clinched or eliminated and brute force disagrees.
- **History:** replay NFL 2020–2025 week by week from SportsCrunch results.
  - Every computed clinch must hold in the actual final standings.
  - Where we have official announcement dates, every computed status must fall on or after them. Record our lag in days.
  - Reproducing a known official clinch weeks early would mean a bug.
- **Measured 2026-11-21** against official clinch dates for 2020–2025 from NFL.com's standings API, checked against 31 of the NFL's weekly Playoff Scenarios releases. The dates are in `packages/standings/fixtures/nfl/clinch-official/2020-2025.json`; the comparison is `scripts/clinch-lag.ts`.
  - We are never ahead of the league, and never claim what it doesn't.
  - Of 252 official clinches and eliminations, 178 fall in the same week, 40 a week later and 7 two weeks later. 27 are never proven, because they were decided by tiebreakers, mostly on the last weekend.
  - By type, the count in the same week: playoff spot 59 of 84, division title 34 of 48, top seed 7 of 12, eliminated 78 of 108.
  - The late and never-proven ones were what exact tiebreaks in the search would recover.
- **Remeasured 2026-11-22 with exact tiebreaks** (D58), first version: 1 s per search, kickoff slot by kickoff slot.
  - Of 252: 244 in the same week, 7 a week later, 1 two weeks later, none never proven. Still never ahead of the league.
  - Checked at the end of each week with the same 1 s limit, 9 were late:
    - Seven were the time limit. Alone on a dev machine those proofs take 0.7–6 s, and 21 s for the 2023 49ers' playoff spot after week 14. The 2023 Panthers' elimination takes 0.7 s alone but 1.5 s on a busy machine: near a 1 s limit, server load decided the week.
    - The 2024 Bills' playoff spot needed the link from their division title (§3, the targets nest).
    - The 2022 Bengals' division title came from the cancellation of BUF–CIN, announced on Thursday, Jan 5. The league dates it to week 17. The replay only saw the cancellation at the first week-18 kickoff; it now counts a canceled game from its scheduled kickoff.
  - One of the 27 never proven before exact tiebreaks was a replay bug: the 2022 BUF–CIN game, canceled after kickoff, had been treated as still to play, so the Chiefs' top seed was never proven.
- **Then with the nested targets, result order, flow and two-pass budgets** (§3), at the last kickoff slot of every week. The claims come from `scripts/clinch-lag.ts --weekly`, which uses production's per-search limits but no run cap and no controls-own-destiny; the run times from `computeClinch` with every production default, controls-own-destiny included. The run cap never came into play (slowest run 122 s).
  - All 252 in the same week as the league. None early, none late, and no claim the league doesn't make.
  - Run time per week-end snapshot, with controls-own-destiny: median 0.2 s, 90th percentile 29 s, maximum 122 s.
  - Every status was decided except 12, all top-seed eliminations of weak teams in weeks 10–13, such as the 2021 Lions at 0-8-1 and the 2024 Giants. Each spends its whole 60 s without settling, which is what makes the 10 runs that take over a minute. Without them the slowest run is 29 s, mostly the 2023 49ers proof.
  - Giving top-seed elimination alone a 10 s limit left every 2020–2025 status the same and brought those runs down to 11–36 s. It wasn't adopted, because accuracy comes first. A 10 s limit for everything would lose the 49ers' week.
  - The test (`clinch.test.ts`) replays week by week with a fixed node budget (30,000 per search, the same on any machine). It keeps "never ahead", "every official entry proven by season's end" and a baseline of 245 in the same week.
- **Live:** compare with the official markers each snapshot. If we show clinched and the official source never does, investigate as a bug. Official-only clinches are expected (lag).

## 5. Clinching scenarios (built 2026-11-23, D62, D63)

The text fans look for each week: "Bills clinch a playoff spot with: a win; or a tie plus a Jaguars loss; or a Jaguars loss plus a Colts loss."

**What's computed.** For every team and target not yet clinched or eliminated (playoff spot, division title, No. 1 seed), both ways: the results of this week's games under which the team clinches the target, and those under which it's eliminated, whatever happens afterwards. "This week" is the earliest week with a game still to play, so after Thursday night the lists cover the rest of the week. Once that week is down to its last two games (in practice Sunday and Monday night), it's the next week instead, with those games among its conditions (D63): from Sunday evening through Monday, the next week's scenarios are what fans look for. The week with games carried is stored as the scenarios' week, and pages name the carried games ("week 12, with week 11's CIN at WSH"). Later weeks stay open: a clinch that needs results beyond these isn't listed until then.

**What's stored** (`clinch_scenarios`, one row per team, target and outcome). A list of alternatives, each a set of conditions that together decide it, whatever the week's other games and every later game do.
- **A condition** is a game and the results that meet it: one or two of home win, away win and tie. It is also worded from one side for display (win, loss, tie, win or tie, loss or tie, win or loss): the team's own game from its side, otherwise from the club racing it (the nearer one in the standings if both are), otherwise from the club it goes against.
- **The alternatives are prime implicants, none covered by the others** (D70, the owner's choice: a minimal list, as playoffstatus.com shows). Each is minimal: widening or dropping any of its conditions would no longer decide it. Together they cover every way, and each holds some combination no other one does, so none can go. They can still overlap: "DEN win or tie" and "CIN loss or tie + MIA loss or tie" both hold if all three happen. Before D70 every prime implicant was listed, so a way that only combines two others showed too: the 2026 Cardinals had a third, "Seahawks win, Lions–Bears tie, Rams win or tie", inside the first two.
- How to show them is left to the pages, for example grouping two alternatives into "D or E loses", or the NFL's "plus clinching the strength-of-victory tiebreaker".
- An empty complete list means it can't happen this week; pages leave that unsaid.

**Method** (`packages/standings/src/clinch/scenarios.ts`). The week's results are split into cubes: some games set, the rest open.
- **Kept** when the exact search (§3) finds no completion of everything still open in which the team misses the target (makes it, for elimination). Every combination in the cube then decides it.
- **Dropped** when no combination in it can decide it. Three checks:
  - On points alone, with the team's own game at its best and every other open game this week at its worst for it, the later games can still leave it short whatever the tiebreakers say. Mid-season this settles nearly every list at once (week 11 of 2026: 180 lists in 0.1 s).
  - A witness (a completion of the later games in which the team misses) beats every combination of the cube's open games: the opposite search, now requiring the result however the unknowable steps go (`allTies`), finds none in which the team is sure to make it.
  - Witnesses found in one cube are tried first in the next, and a witness's later games can show that a cube holds a combination that doesn't decide it (no search of its own needed). A witness that rests on an unrefined strength-of-victory choice is refined all the way first, since it may not be real.
- **A team's lists share what they find**, because the targets nest (§3): a top-seed clinch is a division clinch, which is a playoff clinch, and a playoff elimination is a division elimination, which is a top-seed elimination. A cube a stronger list kept is kept by the weaker one without a search, and a witness found by the weaker one (the team misses the playoffs, so it misses the division) is tried by the stronger. Stronger lists run first.
- **Otherwise it splits** on one open game: the team's own first, then games of clubs that can still finish level with it.
- **Regions learned** (D70, from a research round's prototype by Gemini). Every cube dropped, and every witness found, is widened into a region of this week's results where nothing decides it (each game a set of results, or any), checked by the same searches: a dropped cube loses each condition it can do without, and a witness's results lose each game they can do without (games outside the conference, then other games of clubs that can't be level, then one at a time), with up to two games widened to a second result. A cube inside a region is dropped without a search. One that a region covers but for one open game, with a single result outside it, is narrowed to that result. One that meets a region splits on one of its games, the results outside it first. A team's lists share regions as they share witnesses.
- Cubes are taken depth first (D70), so what one cube teaches prunes the cubes next to it before they're split. Before D70 they were taken fewest games first, breadth first, so that a list cut short had found the simplest alternatives; widening each kept cube (below) now does that.
- **A kept cube is widened at once** (D65). The split order sets games that matter less before those that matter more, so a kept cube often carries conditions it doesn't need. Merging removes one only once every result of that game is kept too, which can take longer than the run. So each condition is dropped in turn, the games that matter least first, and the wider cube checked by a short exact search (a fifth of the cube's search time). A condition that's hard to prove dropping stays. A combination already known not to decide it rules a drop out without a search. A cube inside one kept needs no search, and a cube borrowed from a stronger list is widened for this one. Example: the 2026 Cardinals' first playoffstatus elimination came out as nine conditions, four of them games that don't matter. With widening it reads as playoffstatus has it, from 10 short searches (4 s). Until D66 it said "Seahawks win" where playoffstatus has "win or tie", because with a Seahawks–49ers tie the exact search didn't decide it in a minute.
- The kept cubes are merged into all their prime implicants by iterated consensus (`implicants.ts`), and each one the others cover between them is left out (`irredundant`), those with the most conditions first, then those holding the fewest combinations. No way left can go, though a different choice could occasionally leave one fewer.

**Strength of victory makes lists long.** When it decides a race with a week left, every combination of the results that move it can count. The league's 2024 NFC West condition before week 17 was "LAR win + 4 wins among these 6 teams". Exactly, it is three lines: the Rams win or tie and the Seahawks lose; the Rams win and the Seahawks lose or tie; or the Rams win and Denver, the Jets, Miami, Green Bay, Atlanta and Detroit lose at least 3½ games between them, a tie counting half. The last line can't be written as a few lines of results: it takes 126, so the Rams' division list has 128 alternatives, every one needed (checked over all 6,561 combinations). With D70 it is complete in under 2 s. Showing such a race in a line or two needs a counting condition, which the lists don't have yet. Such lists are kept as far as they got and marked incomplete (`complete: false`); every alternative listed still decides it, and pages say the list isn't complete.

**Budgets.** Like the statuses (§3): a first pass of 2 s per list (1 s per search), then turns of 30 s (10 s per search) for lists still incomplete, until 4 minutes in all. Clinches come first, then eliminations from a playoff spot or division, then from the top seed, which for a weak team is the slowest list and the least read. Measured on 2023–2025 at the start of each week (every game of the week still to play), on a dev machine (`scripts/clinch-scenarios.ts`):
- **Weeks 12–15:** every run uses its 4 minutes, and 3–15 of 98–190 lists stay incomplete. Most are top-seed eliminations of weak teams and eliminations of teams barely alive, but some are contenders' playoff clinches (2023 Ravens, Cowboys and 49ers; 2024 Eagles, Lions and Packers; 2025 Rams), where finding the completions that keep a team out takes seconds per cube, as in the status search.
- **Weeks 16–17:** 0–7 incomplete, in 42 s to 4 minutes. The 2024 NFC West race (strength of victory, above) is four of them.
- **Week 18:** every list complete, in under 0.3 s, and the same as the league's.
- **Mid-season:** after Sunday of 2026 week 11, with one game left and before carrying (D63), 180 lists (all "can't happen this week") in 0.1 s.
- Once some of the week's games are played (Thursday night, each Sunday slot) there are fewer games to combine, so later runs in the week are faster.

**Where the time goes.** Not in the status search's own questions: each list's first cube is that question, and it takes milliseconds (2024 week 13: 1–7 ms for each of the 15 lists left incomplete). The time goes to a few cubes per list whose exact search runs out, five or six weeks from the end: whether a weak team is out once some of this week's results go against it, or whether a contender is in. Sharing between a team's lists (above) settles some of these (2024 week 13: 15 lists incomplete before, 12 after) and none in the other weeks measured (2023–2025 weeks 13–14). The ties settled in advance and the new branching order (D64, §3) settle more: 2024 week 13 went from 12 incomplete to 8, and week 14 from 5 to 4. Settling division ties through common games and conference record (D66) took them to 5 and 3, and restarts (D67) week 13 to 4. With D68 and D69, 2026 week 12 went from 11 incomplete to 9 (the Colts' top-seed elimination is now a status, not a list, and the Jets' finishes); 2024 week 17 (4 at a 1-minute limit) didn't change. With regions learned and depth first (D70), 2026 week 12 has 7 incomplete, all weak teams' top-seed eliminations; 2024 weeks 13 and 14 have 3 each (the Lions' and Eagles' playoff clinches, and weak teams' top-seed eliminations); and 2024 week 17 is complete in 6 s. What's left is the exact search on single cubes of those lists: whether a contender is in, or a weak team out of the top seed, once some of this week's results are set. The 2020–2025 clinch replay is unchanged (all 252 official entries in the same week, 5 minutes for the weekly replay). A second research round is planned for those (90-build-order).

**Compared with playoffstatus.com** (the only site we know that lists every team's scenarios; it lists them by seed, and its elimination from the 7th seed is ours from a playoff spot). The owner treats it as the reference to match, ties included. For 2026 week 12 with week 11's Monday game, it gives two ways the Cardinals are eliminated, each needing a tie (Lions–Bears or Rams–Packers). Before D64 the exact search couldn't decide either one in 10 minutes, even with all 17 games set. Now each takes about 0.1 s with the rest of the week open, so both are real eliminations under the full tiebreakers. With kept cubes widened (D65), division ties settled through common games and conference record (D66) and restarts (D67), the list alone shows both cases in 3 minutes exactly as playoffstatus has them, ties included, plus the third prime implicant where they overlap (Seahawks win, Lions–Bears tie, Rams win or tie). It didn't finish: before D69, 145 of the 180 s went to the points-only check that rules cubes out, and with dominance inside that search (D69) the list stopped after 43 s with more than 50,000 cubes waiting, the most it queues. With regions learned and depth first (D70) it is complete in 8 s, from 1,627 cubes, and the minimal list is exactly playoffstatus's two ways. Before D66 the second case didn't show in 10 minutes; before D67 it showed as "Lions win" where playoffstatus has "win or tie".

**Checks** (`packages/standings/test/clinch-scenarios.test.ts`):
- On random seasons, an unreduced oracle judges every combination of this week's results over every completion of the later games and every way the unknowable steps could go. Every alternative must decide what it claims, every list must be complete and cover every combination that does, and no alternative may be widened or shortened and still decide it. Breaking the points-only rule-out makes these fail.
- The oracle seasons include weeks down to one or two games, carried into the next week; a separate check covers which week's games are taken (a week with three left stays alone, and the last week has nothing to carry into). Breaking the carrying, or sharing in the wrong direction between a team's lists, makes these fail.
- 2024 week 18 gives the league's lists (Denver's playoff spot, Baltimore's division).
- Prime implicants match brute force on random functions. Leaving out those the others cover keeps every combination covered and leaves none that can go, on random functions and on the Cardinals' three ways (D70).
- The oracle test also checks that no alternative is covered by the others (D70). A sweep of 4,000 such seasons (111,452 lists) found no list incomplete, no alternative that doesn't decide it, isn't prime or is covered by the others, and no deciding combination left out.

**Built for more targets.** Nothing in the scenario search depends on what the targets are, beyond the exact search answering them. Adding seed targets (§8, "clinches at least the 4 seed") to the search gives them scenarios with no change here, and the table's `target` column has room for them.

Show scenarios on the team page and on a league "clinching scenarios" page (`/nfl/scenarios`, wireframe built). Picker links can encode a scenario later.

## 6. Magic numbers (MLB, M6)

**Per-rival magic number** for team T against rival R: `M = G + 1 − W_T − L_R`, where G is the season length. The `+1` drops to `0` once T holds the tiebreaker over R regardless of remaining games (MLB has broken ties by formula since 2022).

- **Division:** the magic number is the one against the strongest remaining rival.
- **Wild card:** per-rival numbers against the teams that can still pass T. Show a single number only when it is provably sufficient; otherwise show the per-rival list.
- **Elimination (tragic) numbers:** the mirror image.

Cross-check against the general clinch check: magic number 0 must coincide with `clinched`. NFL per-rival magic numbers can reuse this later, but the NFL audience mostly uses scenarios.

## 7. Labels

| Label | Source |
|---|---|
| **Clinched playoff spot** / **Eliminated** | Our check (`clinch_statuses`), with a details link |
| **Clinched (official)** | Official marker where our check hasn't proven it yet |
| **Controls own destiny** | Our check |
| `>99.9%` | Probability only; never shown as clinched |

The API returns probability and clinch status as separate fields.

## 8. Later

- **NBA:** including the play-in tier, for example "clinched at least a play-in spot".
- **NHL:** points with the loser point; needs regulation/OT end types.
- **NFL seed-level clinches**, for example "clinched at least the 5 seed". Their scenarios come with them (§5).
