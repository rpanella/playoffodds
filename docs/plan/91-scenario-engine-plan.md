# 91 — Scenario Engine Plan (record of the rebuild)

**Status: RECORD (2026-12-18).** This is the plan the Rust engine was rebuilt from (D90), with the results of each phase as it closed: "Plan for review: one simple scenario engine that finishes every list". It is a copy of the working text and is kept as written. Sections 1 to 17 are the plan and its two review rounds, of 2026-12-05 and 06: "today" and "current" in them mean the engine before the rebuild. Sections 18 to 23 are the results of phases 0 to 4. Phase 5 has not started. The decisions are indexed in [99](99-decisions-open-questions.md) as D90–D98. The appendix and some sections name scratch folders, Solo scratchpads and review notes on the owner's machine, which are not in the repo and may be gone.

Status: revision 10, 2026-12-06 (evening). Gemini and Codex have reviewed revisions 8 and 9: section 16 covers round 1, section 17 round 2. The owner has settled four decisions: the work lands on `main` (8); a scenario that rests on the solver is not shown until it is proven (9; 6.7); a list holds every way that cannot be widened (10; section 5); a solver-backed scenario that the search cannot confirm stays pending (11). Phases 0 and 1 are done (2026-12-07): sections 18 and 19 have the results, and the top of section 8 the progress. Phase 2 is done (2026-12-08): sections 20 and 21 have the results. The owner decided that the one-shot model stays deleted and is measured in phase 5. Phase 3 is done (2026-12-09): section 22 has the results, the site's side of the switch is committed with it, and decision 12 is settled and built. The owner pushed that state on 2026-12-09 and 10 and the site runs it. The four steps of phase 4 are done (2026-12-12): section 23 has the results. The full tier of its gate then failed on a wrong correction row; that row and two older ones are corrected (2026-12-13, section 23.5), and the full tier passed on the corrected engine the same day (23.8), which closes phase 4. The owner pushed the re-proof unit and phase 4 on 2026-12-18 (UTC), and the site runs them (23.9).

## 1. What I need from reviewers

Two rounds are done (sections 16 and 17). Whether the whole plan gets a third round is the owner's call. I would not: phase 0 changes no behaviour, and from phase 1 on each unit is reviewed as it is built (build, review by Codex, fix or discuss, tests, commit). What a reviewer should hold a unit against is the table in 6.6 (what each claim rests on) and the tests of section 9. File and line references, please.

## 2. Goal

For every team, target (playoffs, division, top seed) and outcome (clinch, eliminate), compute the complete list of ways, correctly, in the least total time. "Solve everything as fast as possible", not "solve as much as possible inside a time budget".

Secondary goals, in this order: as little code as possible, easy to maintain, and a shape that can take other leagues later.

## 3. Why the current Rust engine does not get there

Measured on the current tree (round 3), same machine:

- Three review rounds moved one number at the cost of another: unfinished lists at 240 s went 22, 13, 20; false lists went 0, 5, 0. The round-2 speedups were the false lists.
- 20 lists unfinished at 240 s. Run alone with no per-list cap for 60 minutes: 10 finish, 10 do not. Four of those ten take the TypeScript engine under 15 minutes.
- The engine has 138 hard-coded time limits. A question that is cut off is split into smaller questions that start from zero. Of 328 slow solver calls captured, 144 were cut off, and every one of them is answerable within 10 s.
- On the three lists no engine had finished, 87–89% of the time was inside HiGHS.
- About a dozen routines can each declare a way impossible, chosen by clock time. Nothing re-proves a way before output unless the solver was used.
- Results are not repeatable: the same list can finish in one run and not in the next.
- My own reviews scored each round by "unfinished at 240 s". That score pushed the engine toward time-budget tuning. It was the wrong score for the goal above.

## 4. What the prototype showed

I built the design in section 6 as about 820 lines of changes on a copy of the crates outside the repo. Results, one core per list, no limits:

| | Current engine | Prototype |
|---|---|---|
| The 20 unfinished lists | 10 finish within 60 min | all 20 finish; longest 71 min |
| Lists no engine had finished (WSH and NO 2025 wk 12, LV 2023 wk 15) | not finished | 23, 71 and 49 min |
| CLE 2023 wk 16 clinch | not in 60 min | 13 s |
| LAC 2023 wk 14 (995 ways) | not in 60 min | 31 min (TS: 2 h 48) |

Whole weeks, two workers, 45-minute cap per week:

- 19 benchmark weeks, 2,506 lists: 2,501 complete. The other five are three long lists that finish alone (49–71 min) and two short lists queued behind them. 2,484 lists are identical to the TS lists; the rest are identical to TS long runs or contain every way TS had found. No conflict.
- 20 weeks from 2020–2022 never used for tuning, 2,394 lists: 17 weeks fully complete; 2,264 lists identical to the current engine's lists; no conflict. The five long lists of the other three weeks were then run alone. Two of them exposed three weaknesses of this first prototype, which changed sections 6.2 and 6.3; section 15 has the story and the numbers.
- A separate checker (it looks for a real completion inside each listed way and replays it through the seeding code) found no false way and no missing way in any output it has finished. It samples, and it did not see what the row test later found: two rows of the rule model exclude real counterexamples, and one of them gives wrong answers on real questions when the solver is the method that answers (16.2).

The prototype is not yet the full design. It differs from section 6 in these ways:

- The tables above come from the first prototype: solver alone after the cheap searches, two-result widening, merged ways asked again. Turns, drop-only widening and confirmation of kept ways (6.2, 6.3) were added afterwards. They have been run on the 20 lists and on the five long lists of the unseen weeks (section 15), not yet on whole weeks. All 25 lists are identical. The list that did not finish now takes about 15 minutes and the two largest are two to three times faster; five long elimination lists are 1.1 to 1.5 times slower under the best widening rule measured.
- Lists run as one chain per team, and a weaker target waits for the stronger one. A long list therefore holds up its own team's later lists.
- The week runs above still used the existing region shortcuts. With the two large ones switched off (the witness and portfolio tests, about 2,000 lines) and the two small points-only ones kept (the strict-points test and the out-of-reach widener), ten lists were tried. Nine gave the same lists as fast or faster (JAX 2023 wk 16: 304 s against 388 s). NO 2023 wk 14 was clearly slower; the extra time went into the search step of the questions (0.55 s per answer against 0.21 s), not into the region checks. All 19 weeks were then run in that mode (15.5). Regions accepted by exact search alone, with the points-only shortcuts off as well, have not been measured; revision 8 said they had.
- A few shortcut steps still carry millisecond limits. They decide whether a shortcut is tried, not the answer, so the wording of a list can vary between runs while its results do not.
- Fair turns (6.4) were added after the week runs, to fix two long lists starving every other team in one week (111 lists unrun; 5 after the fix).
- CP-SAT runs through a Python helper process, which is sent the whole model for every solve.
- Solver-backed ways are proven a second time in one pass at the end of the list, on the same model with its learned rows. Section 6.3 now proves each way when it is kept, by search or on a separate model.
- Questions have no modes: a wins-out question skips the searches and the turns.
- The wrong rows of 16.2 and 17.2 and the repeating-candidate fault are in the prototype as they are in the repo; the prototype did not change the rule model.
- The prototype prints the trimmed list, as the repo and the site do. The full set of section 5 is computed inside the merge and then cut down.

Most of the gain came from removing limits and give-ups, not from the solver swap. Where the solver matters, OR-tools CP-SAT answers the same models about 8 times faster than HiGHS, but only with `linearization_level: 2`; with the default, some strength-of-victory models took 15 s to 3 min instead of 0.2 s.

## 5. Definitions

- **Week games**: the open games of the week being listed (up to 16). A **result** is home, away or tie.
- **Completion**: a result for every remaining game of the season.
- **Counterexample**: for a clinch list, a completion in which the team misses the target; for an elimination list, one in which it gets it.
- **Way** (a cube): for each week game, a set of allowed results.
- **Question**: is there a counterexample whose week results lie inside this way? The answer is **possible**, with the completion as proof, or **impossible**. A question also has a **mode**: plain; or wins-out, in which only completions where the team wins every remaining game count (used for "controls its own destiny"). In both modes a completion counts as a counterexample when some resolution of a tie the rules cannot break makes it one. The stricter reading (every resolution) is used only inside the region check of 6.3 step 5, by the exact search, and is never part of a question (17.3 row 4).
- **List**: every way that is impossible and cannot be widened. Together they cover every impossible combination of week results. This is the owner's decision 10. Until revision 9 a list was a trimmed set, with no way that the others already cover, which is what the TypeScript engine on the site prints. The reason for the full set is the planned tracking of ways while the week's games finish: once the results so far settle the matter, one way of the full set is satisfied; in a trimmed set two ways can each still be waiting for a game whose result no longer matters. 871 of 894 lists are the same either way, and the largest grows from 8,709 to 47,243 ways (17.2). The ways are written in a fixed order, so the same input always gives the same list.
- A list is **complete** when every combination of week results outside it is possible.

## 6. Design

### 6.1 Layers

1. **Rules** (per league, trusted): `standings-core`. Given a completion, seed the league. Unchanged.
2. **One question, one answer** (`ask`): section 6.2.
3. **Listing** (league-independent): section 6.3.
4. **Scheduling**: section 6.4.
5. **Checks that stand apart from the engine**: the checker and the row test (section 9), and the search-only re-proof that a solver-backed scenario waits for (section 6.7).

### 6.2 Answering one question

A question is a way plus a mode (section 5). Every method, and the replay of every "possible" answer, takes the mode. A way that contradicts the mode has no completion and is answered "impossible" at once: under wins-out, a way that fixes the team's own game to a loss or a tie. (Today the searches apply the way's conditions first and check wins-out only on games still open, so `reprove` answers "contradicted" with the team losing that game; 16.3.) There are two modes and no others. The all-ties reading that the searches also have is not a mode of a question: no caller uses it, the status-first search is wrong under it, and the correction rows of the model assume the plain reading (17.3 row 4). The model refuses to be built with it, and the parameter leaves the status-first search.

Two exact methods exist today and both stay: the searches (points bound, witness searches, status-first search, exact search) and the solver loop (the rule model, solved by CP-SAT; each candidate is replayed through the seeding code; a rejected candidate adds a correction row; repeat until a candidate is confirmed or the model is infeasible).

Neither is the faster one on every list. On NE 2021 wk 15 the solver needs 20–100 s for proofs the status-first search finishes in about 1 s. On LV 2026 wk 12 the search needs over a minute for proofs the solver finishes in 0.4 s. So:

1. Cheap searches first, under small fixed step limits (2,000 steps). A search stage that stops answering on a list is skipped for that list (it must answer at least 2, or 5 for the exact search, of its last 16 tries, and is retried every 16th time). Counts only.
2. Then the status-first search and the solver loop take turns until one of them answers. Each turn has one effort allowance: search nodes for the search; for the solver, CP-SAT's deterministic effort counter summed over every solve in the turn, rejected candidates included. (The prototype limits each solve and, separately, the number of rejected candidates, so a turn can cost the product of the two.) Allowances grow fourfold per round. A turn that runs out is dropped and starts afresh in the next round, so the total stays within a small factor of the faster method. Correction rows learned in a solver turn are kept. The end of a turn is also where a task can give up its worker or be stopped (6.4).

Rules that hold for every answer:

- Every "possible" answer, whatever produced it, is replayed through the seeding code, in the question's mode, before it is used.
- A question the list needs (is this unsettled way impossible?) always gets an answer; there is no "unknown" except when the whole run is stopped from outside. A widening is optional: a widening probe may be declined when its step budget runs out, and the way then stays as it is.
- No answer depends on a clock. Budgets are counted in steps.
- **The solver loop must make progress.** Every candidate that the replay rejects adds, beside its correction row, a row that excludes exactly that assignment of the open games, so no candidate can come back, at once or after others. (Revision 9 added the row only when the same candidate came straight back, which misses A, B, A.) Today a correction row can fail to rule out the candidate it was built from, and the loop then repeats the same candidate without end: 3,000 repeats in 40 s on one question (16.2). The cause of that case is known: fixing a column overwrites the bounds it already has instead of narrowing them, so a column the model had already forced to 1 was set to 0 and the contradiction was lost (17.2). In the new backend, fixing a column can only narrow its domain, and an empty domain makes the model infeasible when it is built.
- **A disagreement inside the engine is a fault, not an answer.** If the solver loop confirms a candidate and the final replay rejects it, that is a fault. The prototype returns "unknown" there, which the listing then treats as an unfinished list or a dropped way. The same holds when a search returns a completion that the replay rejects: today that is logged and the search's "impossible" answers are trusted as before. A fault stops its own list only: the list is not written, the run finishes the others and reports the fault in a block of its output, the site logs an error and publishes the rest, and the gate fails on any fault.

Both methods are finite procedures once the progress rule is in. Neither has a useful worst-case bound, and the status-first search declines any way with more than 14 two-result conditions whatever its allowance, leaving those to the solver. Every question reports its round count, so slow ones are visible.

Balance of the two allowances (was "not settled"; both reviewers answered question 8): no measured time, not even to size a turn, because which method wins a turn changes the correction rows and regions learned afterwards and so the work of every later question. The rule to build first is Gemini's: per list, keep the cumulative effort each method has used (solver effort and search nodes, on one scale through a fixed constant), give the next turn to the method that has used less, and count a method's effort fourfold while it has answered none of the last 8 questions. It is to be measured against the present fixed ratio on the 25 long lists before it is adopted. The numbers that show why a fixed ratio is too coarse: a search node costs 15–40 µs depending on the list, and one unit of the solver's effort counter is about 2.5 s; LV 2026 wk 12 took 73 s before turns existed, 542 s with the ratio tuned on NE, and 94 s after one adjustment. A method that declines a question without doing any work (the status-first search does so above 14 two-result conditions) is out of the turns for that question, and the other method's allowance keeps growing; otherwise the method that has used no effort would be chosen every time (17.3 row 12).

### 6.3 Listing

1. Keep a map of the week-result space that is settled: the ways found so far, and regions known to be possible.
2. Take an unsettled way from the map and ask.
3. **Impossible**: widen it by dropping one condition at a time, least relevant game first, keeping a wider way only if that exact way is answered impossible. Widening a condition to two of the three results is optional, and when to try it is still open (15.3 and question 12 in section 16.4). The merge in step 6 produces two-result conditions either way, so it is never required.
4. **Keeping a way.** The way that results from step 3 is recorded as a kept way only once it is proven as it stands:
   - if a search answered it impossible exactly as it stands, that is its proof;
   - if it rests on the solver, it gets a second proof now, before it is recorded, lent to another list or written out. The second proof is of the way that is kept, which can be wider than the question that was asked (the solver may return a wider way, and widening may accept a way because known impossible ways cover it). It is done by the search if the search finishes within its turns. Otherwise by a second solver loop, started fresh for this way on a separate, lean model: the rows the rules need, none of the optional clause families and none of the correction rows learned on this list. The loop learns its own correction rows from the candidates it has replayed, and its final "infeasible" is found with presolve off. (A single solve on the base rows cannot do this: any way whose proof needs a correction row would come out feasible; 17.3 row 3.) If that loop ends with a completion that the replay confirms, the list's own model was wrong about the way. That is a fault (6.2), not a way to drop quietly, which is what the prototype does. A borrowed way that is widened for the weaker target is a new claim and goes through this step before it is kept or lent on. While a way is widened, "already covered" is judged against kept ways only.
   
   Proof at the moment of keeping replaces the end-of-list pass of revision 8. The number of second proofs is about the same; what changes is that no unproven way ever exists in a list's kept set, so a stop at a deadline, a borrowing list and the carry into the next run can only ever see proven ways.
5. **Possible**: grow a region around the result. A region is accepted only if an exact search over the week's games, with the later games fixed to the confirmed completion, finds no exception. Record the region.
6. Stop when the map is full. Merge the kept ways into every way that cannot be widened (section 5), in a fixed order. This is a pure set operation, checked by a separate test (section 9). Merged ways are not asked again. (Asking them again was the single largest cost on NE 2021 wk 15: 51 presolve-off solves took 5.2 hours.) The merge runs without step or time limits on a complete list. The trimming that followed it (drop the ways the others cover; it stopped after 200,000 steps) is no longer part of listing. The engine already computes the full set before it trims, so this adds no work: at most 1.4 s on any list of the 39 weeks and 86 s on the largest list (17.2). A written way counts as resting on the solver unless the kept ways proven by search cover it on their own, and the list carries its solver-backed kept ways, which are what the re-proof of 6.7 checks.
7. A list that is stopped before its map is full is written as its kept ways, unmerged and marked incomplete. Each is proven, and writing them takes milliseconds; the merge does not belong on the stopping path (it took 141 s on TEN 2021 wk 16).

Today's top-down order for mid-season weeks and point order for late weeks both stay; they differ only in which unsettled way is taken next.

What the second proof does and does not cover. A second proof by the search shares no code with the model, so it covers everything. A second proof by the solver, on the lean model, covers a solver fault, a bad correction row learned on this list and a wrong optional row, since the lean model has none: a wrong optional row can then cause a fault but not a kept way. It does not cover a wrong row among those the rules need, because both models contain it, and it does not cover a fault in the code that writes correction rows, because the second loop would write the same row from the same candidate. Those two are covered by the row test, the agreement test and the checker (section 9), which sample and cannot prove, and by the rule that nothing resting on the solver is shown before a search has confirmed it (6.7). Sections 16.2 and 17.2 show that this is not a formality: four rows in three optional families were wrong, and one of them makes the solver answer "impossible" on real questions that have a counterexample. Codex proposes a stricter second loop that excludes only the exact assignments it has seen rejected, with no general correction rows; that would take the correction-row code out of what a kept way rests on. I expect it to finish on few ways. Phase 1 measures it, and where it finishes it is the proof to use.

### 6.4 Scheduling and stopping

- Every list is a task. `workers` tasks compute at once, on exactly `workers` threads (the prototype starts a thread, with its own solver model, for every team). A task gives up its worker every 32 questions and at the end of any turn inside a long question, so short lists finish first and one hard question cannot hold a worker.
- A list for a weaker target may borrow kept ways from a stronger one for the same team and the same week games (eliminated from the playoffs implies eliminated from the division title and the top seed; clinched top seed implies clinched division implies clinched playoffs; both reviewers confirm the implications for the NFL). It never waits for the stronger list. Kept ways are proven when they are kept (6.3), so there is nothing unproven to borrow.
- The run can be stopped at a deadline for operational reasons. Finished lists are final; an unfinished list is written as in 6.3 step 7 and continued by the next run from its kept ways (the existing carry of earlier runs). A stop loses the regions found possible and the order of work; they are computed again. If repeated stops turn out to redo too much, the regions are written as well; that is a measurement for phase 3, not a first-day feature.
- A way is carried or borrowed only from a run that proved it under these rules. The carried file names the engine, helper and solver versions that made it (6.7), and outputs made before this change are not carried. An output also records a digest of the exact input it was proved on and is used only together with that input. Today the engine checks that the earlier input it is handed fits the current one, but not that the earlier output was made from it; a mismatched pair gave lists in which a team clinches with a win and is eliminated whatever happens (17.2). Whether a way rests on the solver, and whether a search has confirmed it since, travels with the way through carrying, borrowing and merging.

### 6.5 Output

Plain ways only. The "at least k of n" condition form goes away. It exists only in the uncommitted working tree; production has never stored such a condition, so there is nothing to migrate and the site code written for it is simply not committed.

What "the same output" means: the list part of the output, that is each list's ways in a fixed order and its complete flag. For complete lists it is the same bytes on every run, whatever the order of work and the number of workers. Run time, question counts and correction counts move to a separate diagnostics block that the comparison leaves out. An incomplete list written at a deadline depends on how far the run got and is not covered by that promise.

How a way was proven is recorded per way. The output keeps its present shape, with one flag beside each way (rests on the solver or not) and, per list, the solver-backed kept ways. The wording of a condition ("NE win") is derived from its result set and the scheduled sides in one place. Today the engine writes both and the site stores both; the carry reads the result set and the page prints the wording, so the two can disagree without any check seeing it (17.3 row 9). A list of tens of thousands of ways (17.2) is stored whole; what a page does with it is decision 12.

### 6.6 What each claim rests on

| Claim | Rests on | Tested by |
|---|---|---|
| A "possible" answer is right | the seeding code only | golden seasons (exist) |
| An "impossible" answer by search is right | the status-first, points and exact searches | equality with TS lists; agreement test in both directions; checker |
| An "impossible" answer by solver is right | every row the rules need and every correction row allows every real counterexample; CP-SAT | row test (weeks and small seasons; learned rows); second proof of every kept way on the lean model; agreement test; checker; the search-only re-proof before anything is shown |
| A way in the output is right | it follows from the kept ways by the merge, and each kept way was proven as it stands when it was kept | full-set test on the merge; checker |
| "Complete" is right | map bookkeeping; regions accepted by exact search | brute force on small weeks; region test; outside-probe sampling; equality with TS |
| A status (clinched, eliminated, controls destiny) is right | the same `ask`, in its mode | every status of the 39 weeks against the TS statuses; second proof of solver-backed statuses; search-only re-proof |
| What a page shows is right | proofs by search only, at the moment of keeping or in the re-proof (6.7); what the search cannot settle stays pending (decision 11) | site tests (section 9) |

### 6.7 Publishing: pending until proven

Today a list goes on the site as soon as its job finishes. A background job then proves the solver-backed claims again by search alone, and when it finds a completion that contradicts a claim it only logs an error: the list stays on the site, is copied to later snapshots and is carried into later runs (`SolverReproof.php:86–98`, `LeagueOdds.php:136–144`, `ScenarioRunner.php:215–237, 343–352`). Revision 9 answered this with withdrawal after the fact. Round 2 then found six more places a withdrawal would have to reach: copies between snapshots with the same content, the refresh after a long run, earlier long-run outputs, the fallback status, reruns, and lists that borrowed (17.3 row 6). The owner's decision 9 removes the problem instead: **a scenario or status that rests on the solver is not shown until it is proven. Until then it is pending.** Nothing unproven is ever on a page, so nothing has to be taken back.

1. **Shown at once:** every status and every way proven by search. That is most of them: in the 39 weeks, 84 of the 900 lists that have any way rest on the solver anywhere (17.2).
2. **Pending:** a status that rests on the solver, and every way of a list that its search-proven ways do not cover on their own (6.3 step 6). A pending way is stored and not shown. A list with pending ways shows its proven ways with the note the page already has for an unfinished list ("not a complete list: there may be other ways"), whatever the engine says about completeness. A pending "clinched" or "eliminated" shows as still alive. A pending "controls its own destiny" is not shown.
3. **The re-proof** is the existing search-only command with step budgets. It is not rebuilt on the solver side of `ask`. It checks each solver-backed status; each solver-backed "controls destiny", with its own question (today that status is not marked as resting on the solver at all, and the job would ask "eliminated" about a team that is alive; 17.3 row 5); and each solver-backed kept way of a list. It checks kept ways, not written ways: the written ways follow from the kept ones by the merge, and the largest list has 47,243 written ways.
4. **Confirmed:** the claim is shown. When every solver-backed kept way of a list is confirmed, the list shows in full, with the engine's complete flag.
5. **Contradicted** (a completion, replayed through the seeding code): an engine fault. The claim is never shown, the error is reported, the output is not carried, and the whole completion is stored. Today the command returns only the games named in the claim, which for a status is none (both reviewers ran it; `reprove.rs:259–272`). A contradicted "clinched" or "eliminated" stays alive and that team's lists for the target are computed. A contradicted "controls destiny" becomes "does not".
6. **Undecided** (the search ran out of budget): the claim stays pending and its list keeps the "not a complete list" note (owner's decision 11). How much budget a pending claim gets, and whether the weekly long run keeps working on it, is settled by measurement in phase 3. Measured: on the 84 solver-backed lists of the 39 weeks, I put up to 20 ways of each to the search-only re-proof of the repo's engine, with the 30 s a way the site uses: 901 ways on 84 lists, 738 confirmed, 163 undecided (18%), none contradicted; 51 lists had every sampled way confirmed and 33 had at least one undecided. With 5 minutes a way instead of 30 s, 53 of those 163 were confirmed (in 38 to 293 s) and 110 stayed undecided, none contradicted: 12% of the sample, on 27 lists. The prototype marks whole lists, not ways, as resting on the solver, so the sample includes ways a search had proven anyway; among the ways that truly rest on the solver the undecided share is higher.
7. **The pending state travels with the row.** A snapshot that copies another's rows copies their state; the refresh after a long run writes new rows, which start pending again where they rest on the solver; a carried or borrowed way keeps its flag (6.4). The site tests of section 9 cover each of these.
8. The engine identity that decides whether an earlier output may be carried covers the helper script and the OR-tools version as well as the binary. Today it hashes the binary and the HiGHS library only (`EngineCli.php:138–159`).
9. The checker and the row test run in the gate before a release of the engine, not before each publish: a large list takes hours to check.

The re-proof now sits between the engine and the page, so its budget decides how long a solver-backed scenario waits: today 30 s for a claim and 240 s for a run of the job. Both become settings to measure in phase 3.

## 7. What stays and what goes

Measured by marking every function and running the prototype on 12 weeks. That run did not exercise `clinch` with its wins-out questions, `reprove` or the carry of earlier runs, so the line ranges below are a guide; the deletion itself goes by the compiler and the gate. Three helpers that sit inside or beside blocks marked for deletion are also called from code that stays (`compute_pure_sov_pool`, `mask_to_predicate`, `compute_edge_disjoint_out_of_conf_absorbers`).

| File | Lines now | Fate | Estimate after |
|---|---|---|---|
| `scenarios.rs` | 8,852 | Keep the listing core. Delete the old widening (838), the at-least extraction (about 1,000), the witness and portfolio region shortcuts (about 2,000, to be confirmed when deleting), the unknown and deferred-leaf branches. The two points-only region shortcuts (strict-points test, out-of-reach widener) stay until measured without them | 3,500 |
| `cegar.rs` | 7,179 | Becomes `ask`. Delete the three waterfalls (2,592, bypassed), 1,464 lines that never ran, and about 1,800 lines of pumpkin model that is built for every list and never solved | 1,000 |
| `highs_cegar.rs` | 4,180 | Keep as the NFL rule model, independent of the solver. Three optional clause families are deleted in phase 1, not repaired: the sweep clauses, `swp3c` and `pwccom3` (about 165 lines with four faults among them; 16.2, 17.2). The wrong correction test is fixed. The other optional families (about 2,100 lines written to help HiGHS) are left out of the lean model of the second proof from the start, and each has to pass the row test with its small seasons and pay for itself under CP-SAT in phase 4, or go | at most 3,800 |
| `milp_oneshot.rs` | 3,545 | Delete once its two remaining callers (the old waterfall and the old confirmation) are gone | 0 |
| `status_search.rs` | 3,420 | Keep; drop the leaf-solver mode | 3,200 |
| `points_bnb.rs` | 2,476 | Keep | 2,400 |
| `highs_ffi.rs` | 1,076 | Replace by an exact integer model and one CP-SAT backend | 400 |
| `reprove.rs`, `earlier.rs`, `implicants.rs` | 1,027 | Keep. `reprove` stays search-only and returns the whole completion (6.7); `earlier` checks the input digest (6.4); the trimming of a merged list is no longer called (section 5) | 900 |
| **Total** | **31,780** | | **about 15,000** |

Also removed: the HiGHS library and its packaging in `packages/cli/build.mjs`, and the wall-clock test file `tests/spike_benchmark.rs` (replaced by section 9; its season oracle and its negative regressions are kept and moved). The at-least handling in `LeagueOdds.php`, `ScenarioRunner.php`, `SolverReproof.php`, `ScenarioLists.vue`, `odds.ts` and their tests exists only as uncommitted changes and is dropped with them.

Policy for what remains: a shortcut that only produces confirmed completions may stay if it earns its place on the benchmark. A shortcut that declares something impossible, or declares a region possible, must be exact or go. A model row is in the first group only in the sense that a loose model is still correct: every row that is not needed for the rules is optional, and an optional row that is wrong makes the engine wrong.

## 8. Work plan

Progress: phases 0 and 1 are done (2026-12-07; results in sections 18 and 19). Phase 2 is done (2026-12-08; results in sections 20 and 21). Phase 3 is done (2026-12-09; results in section 22, which lists where it differs from the steps below and has three engine units the steps do not name, 4f to 4h). Phase 4 is done (2026-12-13; results in section 23, and 23.6 lists where it differs from the steps below): the full tier of its gate failed once, the fault is corrected (23.5), and the tier passed on `6071840`. Both phase 2 sections list where the work differs from the steps below: the points-only shortcuts are deleted with the two large ones, and step 3 leaves the limits that only stop work, the two passes among them, to phase 3 step 1. Section 19 lists where phase 1 differs from the steps below: the second proof is four provers in order, a turn in progress is cut at the run's stop, and step 4 already removed part of what phase 2 steps 1 and 3 name.

Each step is one small commit, and no step is done until the gate in section 9 passes. From phase 1 on, each unit is reviewed by Codex before it is committed.

Where the work lands (decision 8, settled: `main`). Two facts constrain how: the site deploys from `main`, and the uncommitted changes outside `crates/` switch the site's engine from the TypeScript bundle to the Rust binary (`config/snapshots.php`) and add the at-least display. Committing the tree as it stands would put the unreviewed engine into the next deploy. Also, the untracked CI workflow starts on any push to `main` that touches `crates/**` and publishes a release. So: `crates/` and the test data go to `main`; the site keeps the TypeScript engine until phase 3 closes; the site-side changes in the working tree are set aside (most of them are the at-least display, which goes away) and the site integration is written in phase 3; the workflow is fixed or left out before the first push.

### Phase 0: baseline and safety net (no behaviour change)

1. Commit `crates/` as it stands, so every later change is a diff. Not the site-side changes, and not the workflow until it is valid.
2. Put the test data in the repo: inputs and expected lists for the 39 weeks, the expected statuses for the same weeks, the five round-2 false lists as negative cases, each with a completion that can be replayed, and the reviewers' small seasons of 17.2 (the three-club and four-club wild-card ties, the all-ties division, and Codex's season with its mismatched pair for the carry). Expected lists come from the TS engine and are compared as sets of results, because TS prints a trimmed list and the engine will print the full one (section 5). A partial TS list is marked "must be contained in"; an engine list that is complete where the TS list is partial is allowed and recorded (BUF 2021 wk 15, top seed, eliminate: 249 ways and partial in TS, complete in the prototype). A list TS never finished comes from the prototype and is marked as having no independent reference.
3. Add the checker and the gate command. The checker stops with a failure status when it finds anything, uses step budgets and no clock, and probes outside every way, not the first 60 (section 9).
4. Add the row test (section 9), on the model as the engine builds it for a week question: the week's games open, the team's later games fixed as the engine fixes them, every other game pinned through the model's bounds; both question modes; a failure status on any excluded counterexample and on any sample it could not decide. My scratch version did none of this. It made every open game a week game, so the clauses that exist only when the team has at most one open game against a rival were never built, and it exited 0 whatever it found (both reviewers; 17.3 row 10).
5. Run the same test once against the TypeScript model. It is what the site runs today and where the expected lists come from. Its model is built after every game of the team is fixed, so the two cases of 16.2 cannot arise in it; that is an argument, not a test.

Exit: the gate runs on the current engine and reproduces today's numbers; the checker flags exactly the five round-2 false lists; the row test flags the four known faults on the weeks and the small seasons (the tie literal and the merged clause in the sweep family, `swp3c`, `pwccom3`). Anything else it flags is a finding for phase 1 and does not hold phase 0.

### Phase 1: the new question path

1. Exact integer model and the CP-SAT backend (single worker, fixed seed, `linearization_level: 2`, version pinned and checked by the helper when it starts). The backend's interface is: build the model once, add rows, solve under bounds. The helper then receives the model once per list and afterwards only new rows and bounds; the prototype sends 500–880 KB of model text for every solve. Row bounds are finite (the prototype writes the largest and smallest 64-bit numbers for an open side), and products are built in wide arithmetic and checked before they are narrowed. Fixing a column narrows its domain and never widens it (6.2). The binary must run with no HiGHS library present; the prototype still loads it while building a model. "Solver available", in the output and wherever the code decides whether to use the solver, means that the CP-SAT helper passed its version check; the one test that asserts the HiGHS version changes here and keeps its check of behaviour.
2. Fix the model. Delete the three clause families of 17.2: the sweep clauses, `swp3c` and `pwccom3`. Correct the "wins its division" test in the correction rows (16.2). Refuse the all-ties reading (6.2). Add the progress rule of 6.2. Each with a small season that fails before the change. Gemini reports one more correction-row fault from reading (`highs_cegar.rs:3315`: a check runs over the clubs that survive the conference-record step where it should run over every club in the seeding); it gets a season first, and a fix if the season fails.
3. `ask` as in 6.2: two modes, the cheap searches, then search and solver in turns, the fault rule for both methods, and the replay of every "possible" answer.
4. Route the lists and `clinch` to `ask`. A status the solver settles gets the same second proof as a kept way (today the status path skips it when a flag says "already confirmed", and the prototype sets that flag on the solver's first answer). "Controls destiny" records whether it rests on the solver; today that flag is dropped (`scenarios.rs:427–462, 488–492`). The two callers of the old list confirmation (`scenarios.rs:2667, 2708`, through `cegar.rs:4308–4311, 4660`) move to the second proof of 6.3 step 4 in this step, because step 5 deletes what they call. `reprove` stays on the searches.
5. Delete the waterfalls, the pumpkin model and `milp_oneshot.rs`.

Exit: every list, as a set of results and with the allowed change from partial to complete, and every status, "controls destiny" included, equal to the expected data; row test clean on the weeks and the small seasons; agreement test clean in both directions; times table recorded; the turn-balance rule of 6.2 measured against the fixed ratio; the lean second proof measured against the variant without generalised correction rows (6.3).

### Phase 2: plain listing

1. The widening loop and proof at the moment of keeping (6.3 steps 3 and 4); delete the old widening, the at-least extraction and the widening's side list of solver answers not yet proven a second time.
2. Regions. The one list that got slower without the witness and portfolio shortcuts (NO 2023 wk 14) is explained. Gemini measured it in round 2 (17.3 row 20; its figures, not rerun by me): its own round-1 replacement made regions barely larger (3.62 free week games on average against 3.50), the extra time was in the exact-search stage of the questions (876 calls and 766 s against 219 calls and 264 s), and the list is fast again (582 s) once two-result widening is not tried on lists the search answers. So: measure that list again with the widening rule of phase 5 step 2 and a smaller exact-search stage, then delete the two large shortcuts, then measure the two points-only shortcuts off and keep them only if they pay. No replacement region code is written; Gemini withdrew its round-1 proposal.
3. Remove the unknown, deferred-leaf and fallback branches, and every clock limit. Add the repeat-run test on the list part of the output (6.5).
4. The merge into every way that cannot be widened, without limits, with the full-set test of section 9; an unfinished list is written unmerged (6.3 steps 6 and 7). The solver flag of each way and the list's solver-backed kept ways are written (6.5).

Exit: gate; two runs, and runs with one and with several workers, give the same list output; brute-force completeness and brute-force full-set tests on small weeks; region test clean.

### Phase 3: scheduling, command line, site

1. Fair turns: list tasks on exactly `workers` threads, a solver model created when a list first needs one and dropped when the list ends, giving up the worker at turn ends, borrowing of kept ways.
2. Command line: `--workers`; no deadline unless `--total-ms` is given (today it defaults to 240 s, so removing `--uncapped` alone would cap every run); remove `--uncapped`; reject unknown flags; a fault in one list is reported in the output and does not stop the others (6.2). The long-run wrapper (`EngineCli::scenariosLong`) and its test change in the same commit.
3. Carry: the digest of the input an output was proved on (6.4), with the mismatched pair as a gate case.
4. Site: the integration for plain ways with their state; pending until proven for lists, statuses and "controls destiny" (6.7); the re-proof on solver-backed kept ways, returning and storing the whole completion; the wording of a condition derived from its result set (6.5); the engine identity with helper and OR-tools version; a new method version, so outputs of the old engine are never carried; the helper stops when its parent stops, including when PHP kills a run; deploy notes and CI for Python and the pinned OR-tools; what the page does with a list of thousands of ways (decision 12).

Exit: gate; site tests (section 9): a pending way or status is in no page's data; it appears when confirmed; a contradicted one never appears and is not carried; the state survives a copy and a refresh; a run stopped at a deadline and continued gives the same list output as one uninterrupted run; a 240 s whole-week run leaves unfinished only lists that are long in their own right. Only now does the site switch engines.

### Phase 4: deletion pass

1. Remove HiGHS, dead helpers and unused dependencies; take the all-ties parameter out of the status-first search; rename files by role.
2. Each remaining shortcut is measured and removed if it does not pay. For the optional clause families that are left (Gemini lists about 2,100 lines: the ordering of division leaders, the top-seed and playoff dominance rows, the deferred and the local strength-of-victory rows; the two-club chains and the witness polisher to be measured one by one), the rule is: a family is in the model only if it passes the row test with the small seasons and shortens whole-list time under CP-SAT, second proofs included, on weeks it was not tuned on. The HiGHS measurements cannot rank them (Codex). They are never in the lean model of the second proof.
3. The map: keep pumpkin, or replace it by packed ways with a recursive split (Gemini: about 60 lines, drops three dependencies) or by a bitmap of week results (Codex: 5 MB per list at 16 games, 46 MB at 18). Decide by measuring time and memory with thousands of blocked ways.
4. Replace the old test file with data-driven tests, keeping its oracle.

Exit: gate; line count reported against the estimate.

### Phase 5: speed where it still hurts

Only with measurements, one change at a time:

1. One list across several cores (shared map, one solver and one search per worker). This is what the largest lists need: TEN 2021 wk 16 has 8,709 ways before the merge into the full set and is mostly many cheap questions.
2. The widening rule (15.3). Baseline: two-result widening only while the solver answers the list. Candidates from the review: never try "win or loss, not a tie" (the prototype tries both two-result forms for every condition; the merge finds this rare form anyway); decide per way rather than per list, from the method that just proved the way, with at most one solver-only probe whose allowance is tied to the cost of that proof.
3. Calling CP-SAT in-process, if the helper still costs enough after the change in phase 1 step 1.

Dropped from this list after testing: sending clinch questions to the model that has exact strength-of-victory rows (it exists; the elimination questions use it). On the two 2021 playoff-clinch lists it was about even on one and 15% better on the other. The rejected candidates it avoids were not what made those lists slow (section 15).

### Phase 6: ship

Server setup, the weekly long run, and the retirement of what is no longer used. The server has 2 GB for the site, the database, the queue workers and the engine; memory has to be measured there with the long run and the regular run overlapping, with one worker for the long run as the starting point.

### Later: other leagues

Section 10.

## 9. Tests and gates

Checks of the output:

- **Expected lists**: 39 weeks, compared as sets of results (the TS lists are trimmed, the engine's are full; section 5), plus exact comparison of the list keys and complete flags. A partial reference list must be contained in the engine's list, and a list that is partial in the reference and complete in the engine is allowed and recorded.
- **Expected statuses**: every clinched, eliminated and controls-destiny status of the same weeks against the TypeScript statuses. A wrong status hides its lists from every other check.
- **Checker**: for every way, search for a counterexample and replay it through the seeding code; for complete lists, probe results just outside every way. A found counterexample is proof of a false way. It cannot prove ways true. It uses step budgets, not clocks, returns a failure status on any finding or missing output, and calls the searches and the seeding code only, never the solver. Large lists take hours (TEN 2021 wk 16: 10 h 57), so it has a quick tier and its own parallelism.
- **Completeness and the full set by brute force**: on weeks with few open games, enumerate every combination of results and compare what is covered; enumerate every way that cannot be widened and compare with the list.
- **Repeat run**: the list part of the output (6.5) is identical on a second run and with a different number of workers.
- **Stop and continue**: a run stopped at a deadline, then continued, gives the same list output as one uninterrupted run; every way of the stopped run's incomplete lists passes the checker.

Checks of the parts:

- **Row test.** Take a season state as the engine sees it for a week question: the week's games open, the team's later games fixed as the engine fixes them. Give every other open game a random result and ask the seeding code whether the completion is a counterexample. If it is, pin the model to that completion through its bounds: the model must be feasible. An infeasible model means some row excludes a real counterexample. It runs on the lean model (the rows the rules need), on the full model, and with correction rows in play. For the last, samples that are not counterexamples are asked as ways with two to four games left free, so that several correction rows are learned and interact, and every counterexample seen earlier is replayed after later corrections. Both question modes. It exits with a failure on any excluded counterexample and on any sample it could not decide. It runs in the gate on every change to the model.
  
  Random completions of real weeks are not enough. They found two wrong rows; the two found in round 2 sit in ties that 4.8 million random counterexamples never produced (17.2). So the test also runs on small hand-built seasons, and each wrong clause found so far stays as a negative case. The seasons, from both reviewers' answers to question 13:
  - three and four clubs level for one or two wild-card places, with head-to-head sweeps that are complete, partial and one-sided (the two seasons of 17.2), each with the deciding game open and with it already final;
  - a three-club tie that drops one club at conference record, at common games or at strength of victory and comes out the other way on the two-club restart;
  - two tied clubs in one division where the survivor changes while the conference records stay as they are;
  - ties the rules cannot break in the team's division and in another division at once (the correction fault of 16.3 row 3), and a three-club unbreakable division tie in which a two-club step keeps one club out of the wild card (Gemini's all-ties season);
  - boundary counts: a club with no wins in a strength-of-victory tie; exactly four common games; a cancelled game, so that clubs have 16 and 17 scheduled games;
  - a season with two open games run to the end in both orders, so that a correction learned last is tested against a counterexample seen first.
- **Agreement, both directions**: in test runs, a sample of questions answered by one method is put to the other, including the questions asked while widening. A solver "impossible" against a search witness is a model bug; a search "impossible" against a solver witness is a search bug.
- **Full-set test on the merge**, in every run and not only in tests, by a routine separate from the merge, without a step limit, on the ways as they are written to the output (read back, so a fault in writing conditions is caught too): (1) the written ways and the kept ways cover exactly the same results, each inside the union of the other; (2) no written way lies inside another; (3) for any two written ways and any game, the way that takes both ways' results for that game and only their common results for every other game lies inside one written way. (2) and (3) together are what makes a set of ways the full set of section 5. On a list of more than a few thousand ways, (3) is checked on a fixed sample of pairs in the run and in full in the gate's full tier. A way with an empty result set for any game is an error.
- **Region test**: in test runs, a sample of accepted regions is checked by enumerating the week's combinations inside the region, with the later games fixed, through the seeding code. It includes Gemini's all-ties season, because the region check is the one place where the stricter reading of an unbreakable tie is used (section 5).
- **Carry test**: an earlier output handed over with an input it was not made from is refused (6.4; Codex's pair).
- **Wording test**: a stored condition whose wording disagrees with its result set cannot be written, or is refused when it is read (6.5).

Negative tests, which must fail when the thing they guard is broken:

- the five round-2 false lists are flagged by the checker;
- a deliberately wrong row added to the model is flagged by the row test, and so is each of the four wrong clauses of 16.2 and 17.2 when it is put back;
- a wins-out question whose way has the team losing is answered "impossible" (6.2), and an unknown command-line flag is rejected;
- a fault in one list is reported, leaves the other lists in place and fails the gate (6.2);
- on the site: a way or status that rests on the solver is in no page's data before it is confirmed, never when it is contradicted, and is not carried then; the state survives a copy between snapshots and the refresh after a long run (6.7).

Rules for all of them:

- **No wall-clock assertions.** Times are reported in a table next to the previous run, never asserted.
- Two tiers: quick (the weeks that finish within two minutes, the row test at a few thousand samples per list, every small season) on every step; full (all 39 weeks, long lists included) before a phase is closed.
- A reference that is partial, or that comes from the prototype itself, is marked as such and counts for less.

## 10. Other leagues

The listing, scheduling, output and checker know nothing about the NFL. A league supplies:

1. Its rules: seed a completed season (required).
2. A model whose rows allow every real counterexample (required; a loose model is correct, only slower).
3. Optional exact searches and relevance weights (speed only).
4. Any dominance rule, such as fixing the team's own later games, with its argument written down.

The NFL-specific code is then the rule model (about 4,000 lines) and the searches (about 5,600 lines). I would extract this boundary when the second league arrives, not before.

## 11. Decisions for the owner

| # | Decision | My recommendation |
|---|---|---|
| 1 | How CP-SAT is called | Start with a small helper process (`pip install ortools`, version pinned and checked at start). It works today on Windows and Linux. The helper script can be built into the binary, so there is one file to ship and one identity to hash. OR-tools also has a C entry point (`SolveCpModelWithParameters`) for in-process use on Linux later; the Windows Python package does not export it |
| 2 | Second opinion for solver answers (today's rule, D73: HiGHS with presolve on and off must both say infeasible) | Every way that rests on the solver gets a second proof when it is kept: by the search if it finishes, otherwise by CP-SAT with presolve off on a separate model without this list's correction rows. A proof by the search is the only fully independent one; the solver's second proof checks the solver, not the model (6.3). Drop HiGHS entirely |
| 3 | The TypeScript clinch engine | Keep it frozen as the source of expected lists and statuses until the season ends, then delete |
| 4 | "At least k of n" conditions | Drop. Nothing in production uses them |
| 5 | Test data in the repo (a few MB compressed) | Yes |
| 6 | Where the weekly long run executes | Probably the site's server: the worst benchmark week needs about two CPU-hours on my machine. The server is slower per core, limited by CPU credits and has 2 GB of memory, so this must be measured there; a 4 GB server is the fallback |
| 7 | The map's solver (pumpkin today) | Keep for now; decide in phase 4 by measurement between pumpkin and the two simpler structures the reviewers proposed |
| 8 | Where the work lands | **Decided by the owner, 2026-12-06: `main`.** As recommended: `main`, but `crates/` and test data only until phase 3 closes; the site stays on the TypeScript engine until then, and the CI workflow is fixed or left out before the first push (section 8). The alternative is a branch merged at the end of phase 3, which Gemini recommends; it is safer against an accidental deploy and loses nothing but the owner's preference |
| 9 | A scenario that rests on the solver | **Decided by the owner, 2026-12-06: it is not shown until it is proven; until then it is pending (6.7).** This replaces "publish, then withdraw" of revision 9 |
| 10 | What a list is (section 5) | **Decided by the owner, 2026-12-06: every way that cannot be widened**, so that ways can be tracked as the week's games finish. 871 of 894 lists are unchanged, the 39 weeks go from 21,340 to 23,007 ways, and the largest list from 8,709 to 47,243 (17.2). Trimming for display stays possible later |
| 11 | A solver-backed scenario that the search-only re-proof cannot settle within its budget (6.7 item 6) | **Decided by the owner, 2026-12-06: (a) it stays pending**, and its list keeps the "not a complete list" note. The alternative, (b), was to show it once the re-proof has used its budget without finding a counterexample. In a sample, the search settled 82% of the ways of solver-backed lists within 30 s and 88% within 5 minutes; 12% stayed undecided, on 27 of 84 such lists (17.2). (b) stays a small change on the site if that remainder turns out to matter once phase 1 has trimmed the model |
| 12 | What a page does with a list of thousands of ways | **Decided by the owner, 2026-12-09: a list shows its first 25 ways and says how many more there are.** Built in `ffd3fa5` (22.6) |

## 12. Risks and unknowns

- A model row or correction row that excludes a real counterexample gives a false way. Two review rounds found four such rows, in three optional clause families, and one fault in the correction rows by reading. Two of the four were found by my random row test and two by small seasons the reviewers built by hand, in ties that 4.8 million random counterexamples on real weeks never produced (16.2, 17.2). One of the four gives a wrong "impossible" on real questions whenever the solver is the method that answers (IND 2021 wk 17). There may be more. What is done about it: the three families are deleted; the second proof of a kept way runs on a lean model without any optional family, so a wrong optional row turns into a reported fault and not into a kept way; the row test gets the hand-built seasons; and nothing that rests on the solver is shown before a search has confirmed it (6.7). What still rests on the model after all that: nothing a page shows as a scenario or a status. A wrong solver answer can still hide true scenarios behind a pending one, which shows as a list marked incomplete.
- The searches (about 5,600 lines) are trusted for "impossible" answers. Covered by equality with the TS lists, the agreement test and the checker, not by proof. Under the all-ties reading the status-first search gives a wrong "impossible" on a season Gemini built (reported with the season; not rerun by me). No question uses that reading, and 6.2 now rules it out.
- The very largest lists take hours on one core until one list can use several (TEN 2021 wk 16: 5 h 55 before the changes of section 15).
- "No limit" on one method is not safe. A single question took the solver alone more than 30 minutes of rejected candidates, and single presolve-off solves took up to 28 minutes (section 15). Turns between the two methods remove both cases on the lists measured, but the balance of the turns is tuned on few lists and one benchmark list got slower before an adjustment.
- The merge is trusted as a set operation. It needs the full-set test from the first day.
- The full set of ways is much larger than the trimmed one on the largest lists: 47,243 against 8,709 on TEN 2021 wk 16, 13,261 against 7,987 on ARI 2021 wk 17 (17.2). Storage, the size of a page's data and the full-set test all have to cope with that. The merge itself is not the problem (86 s on TEN).
- "Pending until proven" trades wrong scenarios for late ones. A solver-backed scenario waits for the search-only re-proof, whose budget (30 s a claim today) decides how long; and a scenario the search cannot settle stays pending, with its list marked incomplete (decision 11): in a sample, 12% of the ways of solver-backed lists after 5 minutes of search each, on 27 of 84 such lists.
- CP-SAT behaviour can change between versions: pin it, have the helper check the version, and rerun the full gate before any upgrade.
- The server has 2 GB of memory for everything; each helper process uses 50–200 MB, and the regular run and the long run can overlap.
- The estimates in section 7 are estimates.
- Other leagues have far more open games; nothing here has been measured for them. Borrowing between targets (6.4) holds only where a division winner always makes the playoffs.

## 13. Tried and rejected

- Asking the solver which conditions an answer depends on (assumption cores): each such solve cost about four normal solves, and the ways the search finds are already tight.
- Dropping many conditions in one question (keep only the k most relevant): succeeded once in 1,700 ways.
- Large step limits for the searches: up to 50 s wasted on a question the solver answers in 0.2 s.
- pumpkin as the main solver: failed 90 of 328 models.
- CP-SAT presolve and probing settings: at most 20%.
- Accepting regions by the existing witness and portfolio shortcuts instead of exact search: no faster on nine of ten lists, and about 2,000 lines more. This one is not settled: the tenth list (NO 2023 wk 14) was clearly slower with exact search only, so phase 2 step 2 must find out why before the shortcuts are deleted.
- The solver loop with no limit as the only method after the cheap searches (the first draft of 6.2): proofs of 20–100 s where the search needs 1 s.
- Much larger fixed step limits for the searches on every question: slower overall, because the limit is spent on questions the solver answers at once.
- Turns bounded only by the number of rejected candidates: a single hard solve never hands over.
- Other CP-SAT settings for the hard proofs: 8 workers brought 26–33 s down to 10 s; the search needs 1 s. Lower linearization levels did not finish in 150 s.
- Widening a condition to two of the three results: the hardest questions on the list, and the merge yields the same conditions.
- Asking merged ways again as a whole (the first draft of 6.3 step 5): 5.2 of 8 hours on one list.
- Rebuilding `reprove` on `ask` (revision 8): the solver would confirm its own claims. It stays search-only.
- A second proof on the same model, learned correction rows included (the prototype's confirming pass): a bad correction row passes both solves.
- Proving solver-backed ways in one pass at the end of a list (revision 8): until then unproven ways sit in the kept set, where a deadline stop, a borrowing list or the carry can pick them up.
- Trusting the model's rows because the checker passes: the checker found no false way on 39 weeks while two rows were wrong (16.2).
- Repairing the wrong clauses (revision 9 would have corrected two rows): four faults in about 165 lines of three optional families, found two at a time. The families are deleted (17.2).
- Publishing first and withdrawing on a contradiction (revision 9): six more places a withdrawal would have to reach. Replaced by pending until proven (6.7).
- A list as a trimmed set (revisions 1 to 9, and the site today): replaced by the full set (section 5).
- A single presolve-off solve on the base rows as the second proof (revision 9): feasible for any way whose proof needs a correction row.
- A no-good row only when the same candidate comes straight back (revision 9): misses A, B, A.
- Gemini's round-1 replacement for the region shortcuts (a different later state for each part of a region): its author measured it in round 2 and withdrew it (phase 2 step 2).
- Random completions of real weeks as the only source for the row test: 4.8 million counterexamples never produced the two ties in which round 2 found wrong clauses.

## 14. Questions for reviewers

1. Is there any path in section 6 by which a way reaches the output without having been answered impossible exactly as it stands?
2. `SeasonCegarSolver::new` fixes the team's own later games (won when looking for a make, lost when looking for a miss). Is that valid for every target and outcome, ties included?
3. `learn_rejection_cut` (`highs_cegar.rs`, 579 lines): which corrections could exclude a real counterexample?
4. Region acceptance calls `exact_combinatorial_search_with_ties(.., !want_make, false, true, ..)` with the later games fixed. Is "no exception found" exact for every tiebreak step, including strength of victory and schedule?
5. Borrowing ways between targets: are the implications in 6.4 safe in every case the engine lists?
6. Does anything on the delete list serve `clinch` (including its wins-out and all-ties questions), `reprove`, or the earlier-run carry?
7. Any concern with CP-SAT on these models: coefficient sizes in the cross-multiplied rows, integer treatment of the columns HiGHS had as continuous, or `linearization_level: 2`?
8. Turns between the search and the solver (6.2): is there a better deterministic way to keep the two budgets balanced than a per-list ratio from counts? Is measured time acceptable if it only sizes budgets and never decides an answer?
9. Should the map keep pumpkin, or is there a simpler structure that stays fast with thousands of blocked ways?
10. What is missing from the tests in section 9?
11. Is "every kept way proven as it stands, a second proof for solver-backed ones, then a merge with a cover test" as strong as asking every merged way again? What could the cover test miss?
12. Widening (15.3): dropping two-result widening changes which questions are asked, not what is listed. Is there a case where a complete list then cannot be reached, or where the merge fails to produce a two-result condition that widening would have found? And is there a better rule for when a two-result widening is worth asking than the four measured in 15.3?

Questions 1 to 12 were answered in round 1; 16.4 has the answers in short. For a second round:

13. The row test (section 9): which situations does random sampling reach too rarely, beyond the ones listed, and what small seasons would cover them?
14. The `swp3c` clause (16.2): add the missing exception, or delete the clause? More generally, which optional clause families are worth keeping under CP-SAT at all?
15. Publishing and withdrawal (6.7): is anything published, copied or carried that the withdrawal does not reach? And after a withdrawal the same build would make the same claim on the next snapshot: is there a cheap guard (for instance replaying the stored contradicting completions against new claims before they are published), or should solver-backed claims of that build wait for their re-proof from then on?
16. Proof when a way is kept (6.3 step 4): is there still a path by which an unproven way is lent, written or carried?
17. Is there a correction row, other than the one in 16.3 row 3, whose premises are tested under a different tie resolution than the one that rejected the candidate?

Questions 13 to 17 were answered in round 2; 17.4 has the answers in short.

## 15. What the long lists of the unseen weeks changed (2026-12-05, evening)

### 15.1 The five long lists and the TypeScript reference

The first prototype (section 4) was run alone, without a cap, on the five long lists of the three unseen weeks it had not finished in 45 minutes. The TypeScript engine was run on the same three weeks (8 workers, 90 minutes) as an independent reference. Across the 350 lists of those weeks the two engines never conflict.

| List | First prototype, one core | TypeScript, 8 workers, 90 min |
|---|---|---|
| BUF 2021 wk 15, top seed, eliminate | complete, 530 ways, 31 min | incomplete, 249 ways |
| CHI 2021 wk 15, playoffs, eliminate | complete, 2,289 ways, 76 min | incomplete, 2,120 ways |
| ARI 2021 wk 17, top seed, eliminate | complete, 7,987 ways, 2 h 24 | incomplete, 5,490 ways |
| TEN 2021 wk 16, playoffs, clinch | complete, 8,709 ways, 5 h 55 | incomplete, 2,905 ways |
| NE 2021 wk 15, playoffs, clinch | **not finished in 8 hours** | complete, 201 ways, 27 min |

Every partial TypeScript list lies inside the prototype's complete list.

### 15.2 Why NE did not finish

NE was the first list on which TypeScript beat the prototype, so I traced it. Three causes, all in rules I had added in the prototype, none in the rule model or the searches:

1. **The solver ran alone, without limit, after 2,000 search steps.** On this list its proofs take 20–100 s each; the status-first search proves the same questions in about 1 s with 30,000 to 130,000 steps. I had capped the search at 2,000 steps and let it switch off when it stopped scoring. Other CP-SAT settings do not close the gap (8 workers: 10 s).
2. **Widening to two of the three results** ("away win or tie") produced the hardest questions on the list: 10–30 s each, for both methods.
3. **Merged ways were asked again as a whole,** with presolve off. In the 8-hour run, 51 such solves took 5.2 hours (about 6 minutes each, the longest 28 minutes).

My first two explanations were wrong, and earlier revisions of this plan carried them. I first reported a single solver call that did not return. I then blamed the clinch model for having no strength-of-victory rows: rejected candidates do dominate the first minutes of this list (86% of them fail at strength of victory or schedule), but sending clinch questions to the model that has those rows changed little (about even on NE, 15% better on TEN).

### 15.3 The three changes (now in 6.2 and 6.3) and what they did

Search and solver in turns; confirming kept ways instead of merged ways; and widening. For widening, four rules for two-result widening were measured, because the first replacement ("never") was not a win everywhere. One core per list, same machine. The machine was busier during the later runs (20 to 29 runs at once, against about 20 for the first column), so differences under about 15% mean little. Times in seconds.

| List | Ways | Always (first prototype) | Never | Optional solver probe | Only on solver-answered lists |
|---|---|---|---|---|---|
| NE 2021 wk 15 | 201 | not in 8 h | **892** | slower than "never" (stopped) | **788** |
| TEN 2021 wk 16 | 8,709 | 21,288 | 7,022 | | |
| ARI 2021 wk 17 | 7,987 | 8,648 | 3,934 | | 3,511 |
| JAX 2023 wk 16 | | 594 | 188 | 398 | 198 |
| GB 2025 wk 16 | | 808 | 226 | 779 | 235 |
| LAC 2023 wk 16 | | 1,152 | 492 | | 1,157 |
| NO 2023 wk 14 | | 849 | 563 | | 583 |
| CHI 2021 wk 15 | 2,289 | 4,538 | 4,087 | | 4,136 |
| LAC 2023 wk 15 | 1,028 | 4,147 | 3,772 | | 4,304 |
| KC 2025 wk 15 | | 1,578 | 1,498 | | 1,941 |
| ATL 2023 wk 14 | | 127 | 119 | | 152 |
| Eight lists under 50 s | | 2–45 | 2–32 | | 3–35 |
| LV 2026 wk 12 | | 73 | 94 | 95 | 88 |
| BUF 2021 wk 15 | 530 | 1,844 | 2,178 | 1,920 | 1,915 |
| LAC 2023 wk 14 | 995 | 1,870 | 2,463 | 2,187 | 2,134 |
| NO 2025 wk 12 | 729 | 4,236 | 6,221 | | 5,067 |
| LV 2023 wk 15 | 721 | 2,948 | 5,102 | | 4,226 |
| WSH 2025 wk 12 | 313 | 1,355 | 3,227 | 1,988 | 2,057 |
| **23 lists without NE and TEN** | | **9.7 h** | **9.5 h** | | **8.8 h** |

The rules in the last three columns:

- **Never**: widening only drops conditions.
- **Optional solver probe**: a two-result widening is asked of the solver only, under a small step budget; no answer means "do not widen".
- **Only on solver-answered lists**: two-result widening is tried while the solver has answered at least three quarters of the list's last 16 hard questions (counts only).

Every list in every column is identical, as a set of results, to the first prototype's list (NE to the TypeScript list).

What the table says:

- Turns and confirming kept ways are settled gains: they are what turns NE from unfinished into 13–15 minutes and TEN from 5 h 55 into 1 h 57. (TEN with turns and drop-only widening but merged ways still asked again was unfinished at a 4-hour cap, with 4,798 of 8,709 ways confirmed.)
- Two-result widening splits the lists by the method that answers them. Where the search answers nearly everything (NE, JAX, GB, ARI, TEN: 85–100%), a two-result question costs as much as both halves together or more, and "never" is two to four times faster. Where the solver answers nearly everything (WSH, LV 2023 wk 15, NO 2025 wk 12, LAC 2023 wk 14, BUF: 85–98%), a two-result question costs no more than a single-result one, and "never" doubles the ways that must be found and confirmed one by one (WSH: 728 kept ways instead of 339 for the same 313 merged ways).
- The last rule is the best single rule measured: it keeps the gains on the search-answered lists and gives the lowest total. It still leaves the solver-answered lists 1.1 to 1.5 times slower than the first prototype, and it loses the gain on LAC 2023 wk 16 and is slowest on KC, two lists where both methods answer. Part of that gap is the turns themselves: on a solver-answered list the search's early turns are wasted.
- Declining to widen is always safe, because a way that is not widened is still a correct way. The choice affects time only.
- A count-based rule that lets a method sit out the early turns on a list where it has answered nothing lately changed little (NE 892 → 781 s, others within noise).
- Whole weeks have not been rerun with these changes.

### 15.4 TEN 2021 wk 16

8,709 ways. In the first prototype: 80,404 questions, half the time in 2,000-step searches and half in the solver, 73% inside widening, 5 h 55. With the three changes: 66,116 questions, nearly all answered by the cheap searches, 1 h 57. It is a large list of cheap questions, which is what "one list across several cores" (phase 5) is for.

### 15.5 Other results since the first draft

- **Checker:** all 20 single-list outputs of the first prototype pass, including the four lists of 700 to 1,000 ways. Also clean: BUF 2021 wk 15, CHI 2021 wk 15 (2,289 ways), ARI 2021 wk 17 (7,987 ways), the new NE list, and the week outputs of 2021 weeks 15, 16 and 17. TEN 2021 wk 16 (8,709 ways) passed as well, on 2026-12-06: no false way, and none of the 356 probes outside its ways found a missing one. The outputs made with the three changes are identical to checked outputs, so they were not checked again, except NE. The large lists take 1.5 to 2.7 hours each to check on one core and TEN took 10 h 57, so the checker needs tiers and its own parallelism (section 9).
- **All 19 weeks with fair turns and without the witness and portfolio region shortcuts (first prototype; the two points-only shortcuts were still on, see section 4):** 2,501 of 2,506 lists complete at the 45-minute cap, the same five unfinished as before, and no conflict with TS (2,484 identical to the TS lists).
- **The one slower list is confirmed:** NO 2023 wk 14 took 1,545 s in that run against 809 s with the shortcuts.

## 16. Review round 1 (2026-12-06)

### 16.1 The reviews and how they were checked

Gemini's review is Solo scratchpad 742 (11 findings and answers to the 12 questions). Codex's is `storage/app/private/plan-review/codex.md` (7 findings and answers). They worked separately; "both" below means each found it on its own.

I checked every finding against the code. Six I settled by running something (16.2); the rest I confirmed, or could not confirm, by reading, and 16.3 and 16.5 say which. The tools are in the scratch folder (appendix): `rowcheck` and its variants, patches p24 to p26.

### 16.2 What I ran

**The row test.** Gemini's first finding names four places where the rule model excludes real counterexamples. Reading the code is how such claims went wrong in earlier rounds, so I built the row test of section 9 on the prototype copy: fix every open game to a random completion; if the seeding code calls it a counterexample, the model must be feasible.

25 weeks from 2020 to 2026, every team, all six lists, 2,000 completions per list: 9,600,000 completions, 4,800,879 of them counterexamples, 3,214 excluded by the model.

| Model | Excluded | What the completions have in common | Cause | Check of the cause |
|---|---|---|---|---|
| Clinch, playoffs | 3,198 | the team ties a conference rival from another division in a game still open | `highs_cegar.rs:811–818`: the literal named "team does not win" is in fact "team loses", so three wild-card clauses treat the tie as a head-to-head win for the team | with that one literal corrected, all 3,198 are feasible |
| Elimination, playoffs | 16 | three clubs level for a wild card | `highs_cegar.rs:1576–1604` (`swp3c`): the clause requires the team's conference record to be at least a rival's, and lacks the exception that the team has beaten both other clubs once it beats the third in a game still open | with the clause left out, all 16 are feasible |
| Division and top seed, both directions | 0 | | | |

With both changes none of the 3,214 is excluded. These are the first and third of Gemini's four. The second (four clubs level for a wild card in the clinch model) and the other half of the third (the `pwccom3` clause) did not show up in this sample, which does not clear them.

**Do the two rows make the engine give wrong answers?** The first one does.

- IND 2021 wk 17, playoffs, clinch, with the Raiders–Colts game a tie. I sampled 400 questions of the kind the engine asks (that tie plus none to all of the other week results) and put them to the solver alone. The model as it stands answers 45 of them "impossible" where a real completion has the Colts missing the playoffs; with the literal corrected all 45 are answered "possible", each with a completion replayed through the seeding code. This is with CP-SAT, on a fresh model for each question, with no correction rows. The shortest of the 45 has seven conditions, the shape of a real way: "the Colts clinch with a tie against the Raiders and six other results" would be a false scenario.
- With the searches enabled, as the engine runs, all 400 are answered correctly, because a search answers before the solver is asked. That is why the prototype's list for that week is right and the checker passed. Under turns (6.2) the solver can win such a question on a harder list, and a second proof by the solver would pass, since both solves contain the row.
- The same comparison on every week that has such games (model as it stands against model with the literal corrected, 400 questions for each team that plays a conference rival from another division, 17 weeks, 86,400 questions, HiGHS): the only different answers are 46 of IND's, the 45 above among them. Each of the 3,214 excluded completions replayed as a week question (this week's results fixed, later games free): 2,933 questions on 19 of the 20 weeks that had any (the replay of 2025 wk 14 did not finish within its 40 minutes), 4 wrong, the same IND case.
- The second row (`swp3c`) is wrong for single completions and has not been shown to change an answer: 92,000 sampled elimination questions on 18 weeks, with and without the clause, gave no different answer.

In the real engine the team's later games are fixed in advance, so both rows can bite only through a game of the week being listed: the team ties a wild-card rival from another division this week, or beats the third club of a three-way tie this week. Those are ordinary late-season situations.

The TypeScript engine on the site builds its model after every game of the team is fixed (`milp.ts:253`), so it has no open game of the team and neither case arises in it. I have not run the row test on it; phase 0 step 5 does.

**HiGHS returning a wrong "infeasible".** A by-product of the comparison. MIA 2021 wk 17, playoffs, clinch: HiGHS with presolve on answers 10 of 400 sampled questions "impossible" on a model that is feasible. The search finds a verified counterexample for each, CP-SAT answers all ten "possible" on the same model, and HiGHS's own solve-twice rule (presolve on and off, D73) also catches all ten. This is the kind of fault a second proof by the solver is for (6.3), and one more reason to replace HiGHS by an exact integer solver.

**The learned rows.** The same test with correction rows in play: completions that are not counterexamples are put to the model too, which rejects each and learns a correction row, and every later counterexample must stay feasible. With both changes above applied: 12 weeks, every team, 1,000 completions per list: 2,304,000 completions, 1,151,759 counterexamples, 4,730 correction rows learned, 0 excluded. (The repeating candidate described next occurred 10 times in this run and was ended each time by the extra row.) This exercises the correction rows in bulk. It does not reach the fault both reviewers found by reading (16.3 row 3), which needs a division tie that the rules cannot break; a hand-built season has to cover that.

**A correction row that does not rule out its own candidate.** Found while building the row test, by neither reviewer. With every game fixed to a completion that is not a counterexample, the solver loop should reject it once and report infeasible. On PIT, top seed, eliminate, 2023 wk 17 it instead proposed the same candidate again after every correction row: 3,000 times in 40 s, and without end in an earlier run. Adding a row that excludes exactly that assignment when a candidate repeats ends it at once (300 such questions in 1 s). This is the progress rule in 6.2, and it is probably part of why single questions took the solver alone over 30 minutes on NE (15.2).

**Other things reproduced.**

- NYJ 2023 wk 15, playoffs, eliminate: 28 ways cannot be widened and the complete list prints 14 that cover the same 1,185 of 6,561 results (Codex 2). The TypeScript engine trims the same way (`scenarios.ts:1110`).
- `standings reprove` on 2023 wk 15, CAR, division, "controls destiny", with the condition that CAR loses its own game: the answer is "contradicted", with CAR losing that game as the witness (Codex 4, Gemini 4).
- The 19-week run described in revision 8 as "regions accepted by exact search only" ran with the witness and portfolio shortcuts off and the two points-only shortcuts on (`weeks4/run.sh`, patch p9). The fully exact mode was never run (both).

### 16.3 Findings accepted, and where they went

| # | Finding | From | How checked | Now in |
|---|---|---|---|---|
| 1 | A contradicted claim stays on the site, is copied and is carried; a wrong status keeps its lists from being computed | both | read: `SolverReproof.php:86–98`, `LeagueOdds.php:136–144`, `ScenarioRunner.php:215–237, 343–349`, `scenarios.rs:774–779` | 6.7, phase 3 |
| 2 | Model rows exclude real counterexamples | Gemini 1 | run: two of four confirmed | 16.2, phase 1 step 2, row test (section 9), phase 4 step 2 |
| 3 | Correction rows for a playoff clinch test "wins its division under some resolution of an unbreakable tie" where "under every" is needed, and then ignore the other divisions | both | read: `highs_cegar.rs:3205–3221, 3377` | phase 1 step 2; row test, learned-rows mode |
| 4 | The second proof ran on the same model, learned rows included; solver-settled statuses skipped it | both | read: prototype `cegar.rs:448, 463`, `scenarios.rs:2672`; repo `scenarios.rs:299` | 6.3 step 4, phase 1 step 4 |
| 5 | `reprove` rebuilt on `ask` would have the solver confirm itself | Gemini 2, Codex | by design | 6.7 |
| 6 | With proof at the end of a list, unproven ways could be borrowed, written at a deadline, or carried | Gemini 3 | read: prototype `scenarios.rs:2657–2684` | 6.3 step 4 |
| 7 | Wins-out: the prototype's `ask` skips the searches and the turns for it; the searches apply conditions before the wins-out test | both | run (`reprove`); read: `points_bnb.rs:1367–1389`, `status_search.rs:3197–3217`, prototype `cegar.rs:304, 406` | 5, 6.2, section 9 |
| 8 | "Unknown" when the final replay rejects a candidate the solver loop accepted | Gemini 5 | read: prototype `cegar.rs:476, 562` | 6.2 (a fault, not an answer) |
| 9 | A list is a non-redundant set, not every way that cannot be widened | Codex 2 | run | section 5, decision 10 |
| 10 | "Exact regions" was measured with two shortcuts still on | both | read | sections 4, 7, 15.5; phase 2 step 2 |
| 11 | A turn's cost was the product of two limits; one long question holds a worker; the status-first search declines above 14 two-result conditions; a stop loses the regions | Codex 6 | read: `status_search.rs:3238`, prototype `cegar.rs:448–452, 513–516` | 6.2, 6.4 |
| 12 | "Same bytes" cannot hold with run time and counters in the output, nor with a step cap in the trimming; the merge is too slow for the stopping path | both | read: `scenarios.rs:2644`; TEN log (141 s) | 6.5, 6.3 steps 6 and 7 |
| 13 | `--total-ms` defaults to 240 s, so removing `--uncapped` alone caps every run | Gemini 6 | read: `main.rs:372–373` | phase 3 step 2 |
| 14 | The engine identity leaves out the helper and the solver | both | read: `EngineCli.php:138–159` | 6.7, phase 3 step 3 |
| 15 | Committing the tree starts the release workflow. My addition: it would also switch the site's engine | Gemini 10 | read: the workflow; `git diff config/snapshots.php` | section 8, decision 8 |
| 16 | One thread and one solver model per team; the helper outlives a killed run | Gemini 9 | read: prototype `scenarios.rs:878` | 6.4, phase 3 |
| 17 | The helper is sent the whole model for every solve; open row sides are written as the extreme 64-bit numbers; the binary still needs HiGHS | Gemini 11 and 7, Codex 7 | read: patch p1 line 108, prototype `highs_ffi.rs:477` | phase 1 step 1 |
| 18 | Tests: statuses; negative tests; the checker's exit status, clocks and "first 60 ways"; agreement in both directions; a region check; stop and continue; one against several workers; keep the oracle | both | read: `waycheck.rs:310–349` | section 9 |
| 19 | Three helpers on the delete list are still called; the one-shot solver has two callers left; the coverage run never exercised `clinch` with wins-out, `reprove` or the carry | Gemini 7, Codex | read | section 7 |
| 20 | Optional model clauses should be measured under CP-SAT and deleted if they do not pay | Gemini 11 | follows from 16.2 | phase 4 step 2 |

### 16.4 The twelve questions, in short

1. **A way in the output without proof as it stands?** Five paths: merged ways (intended), carried ways, borrowed ways, a wider way returned by the solver than was asked, and a way accepted during widening because known ways cover it. All are closed by proving the way that is kept, when it is kept (6.3 step 4), and by carrying only from runs that did so (6.4).
2. **Fixing the team's own later games:** valid for every target and direction, ties included; both give the argument. No change.
3. **Corrections that could exclude a real counterexample:** row 3 above, from both. Codex names further candidates it did not verify: the pruning of the last wild-card slot, the projected division winners, and the strength-of-victory ratio of a club that has beaten nobody.
4. **Region acceptance:** both find the quantifiers right. Codex is less sure that every pruning step inside the search is exact, hence the region test (section 9).
5. **Borrowing between targets:** safe for the NFL (both); only where a division winner always makes the playoffs.
6. **Delete list:** rows 5, 7 and 19 above.
7. **CP-SAT and the numbers:** no concern at these sizes. Codex measured 991 saved models: largest coefficient 2,335. Both still ask for finite bounds, checked arithmetic and a version check (phase 1 step 1).
8. **Balancing the turns:** no measured time (both). Gemini's cumulative-effort rule is in 6.2, to be measured.
9. **The map:** the two reviewers propose different replacements; phase 4 step 3 measures them.
10. **Missing tests:** section 9.
11. **Kept ways plus cover test against asking merged ways again:** equally sound provided every kept way is sound (both). The cover test cannot catch a false kept way, a one-sided or capped comparison, an empty result set, or a fault in writing the conditions; section 9 now requires the last three to be covered.
12. **Dropping two-result widening:** a complete list is always reachable, and on a complete list the merge finds every two-result condition (both). Rules worth measuring are in phase 5 step 2.

### 16.5 Not reproduced, or not checked

- Gemini 1, the four-club tie in the clinch model and the `pwccom3` clause: not seen in 4.8 million counterexamples. Small hand-built seasons would settle them (section 9). In round 2 Gemini brought a season for each, and both are wrong (17.2).
- Gemini 4, an inconsistency in the status-first search's all-ties mode: not checked. The lists do not use that mode.
- Gemini 8, the explanation of the slow list without region shortcuts and its 80-line replacement: plausible, untested; it is the first thing to try in phase 2 step 2.
- Gemini 3, that a widened borrowed way is dropped, instead of falling back to the borrowed one, when its confirmation meets the deadline: not checked, and moot once ways are proven when kept.
- Gemini 9's memory figures (100–200 MB per helper) and Codex's coefficient measurement: taken as reported, not rerun.
- Codex's further candidates in question 3.

### 16.6 Where I disagree

1. **Codex 2 as a blocker.** The fact is right and the list is not wrong: this is how the engine on the site prints lists today, and printing all 28 would double that list with ways that add no result. I changed the definition in section 5, not the output. Decision 10 is the owner's. (The owner has since decided for the full set; decision 10.)
2. **The wins-out fault as a blocker (Codex 4, Gemini 4).** It is real and reproduced, but nothing in production asks a wins-out question with conditions: the statuses ask it with none, and the site's re-proof asks only "clinched" and "eliminated". It would become a blocker if `ask` were built without modes, which 6.2 now rules out.
3. **Staging the output format and keeping a reader for at-least rows (Codex 7, Gemini 7).** Those rows exist only in the uncommitted tree. Production has never stored one, so there is nothing to stage. The related point, a new method version so that old outputs are never carried, stands and is in phase 3.
4. **Gemini 5's remedy.** It proposes to carry on with the search when the final replay rejects a solver candidate. That would hide an engine fault. 6.2 makes it an error.
5. **"Fix all four bugs" (Gemini 1).** Two reproduced. I would fix those two and the correction-row test, and put every optional clause through the row test and a pay-or-go measurement, rather than patch further clauses on the strength of reading alone. The clause families were written for a solver that is being removed. (Round 2 settled the other two against me: 17.2.)
6. **A branch instead of `main` (Gemini 10).** A branch is the safer place and decision 8 says so. The owner asked for `main`; committing `crates/` only gives the same protection.

## 17. Review round 2 and the owner's decisions (2026-12-06, evening)

### 17.1 The reviews and the decisions

Gemini reviewed revision 9 in Solo scratchpad 743 (nine findings, answers to questions 13 to 17, and for each round-1 item of 16.5 and 16.6 either a season that can be run or a withdrawal). Codex reviewed it in `storage/app/private/plan-review/codex-round2.md` (seven findings and the same answers). Both withdrew their remaining objections of 16.6 except on the clause families, where they brought seasons and were right.

On the same evening the owner settled three decisions (section 11): the work lands on `main` (8); a scenario that rests on the solver is not shown until it is proven (9, which replaces the withdrawal of revision 9; 6.7); a list holds every way that cannot be widened (10; section 5).

### 17.2 What I ran

**Two more wrong clause families.** Both reviewers built small seasons, and I ran my row test on them (`rev10\fix`), with the solver as the only method, CP-SAT, 60 random completions per list:

| Season | List | Counterexamples | Excluded, with both changes of 16.2 | Excluded, with the family off |
|---|---|---|---|---|
| Gemini, three clubs level for the last wild card (`pwccom3_3club`) | T, playoffs, eliminate | 20 | 20 | 0 (`pwccom3` off) |
| Codex, the same kind of tie (`codex_season`) | T, playoffs, eliminate | 19 | 19 | 0 (`pwccom3` off) |
| Gemini, four clubs level for two wild cards (`swp_cl_4club`) | T, playoffs, clinch | 60 | 60 | 0 (sweep clauses off) |

`pwccom3` (`highs_cegar.rs:1799–1869`) forces a comparison of common-game records in a three-club tie that a head-to-head sweep has already decided. The sweep family is wrong a second time, apart from the tie literal of 16.2: one clause was merged from two over only the clubs both apply to (`highs_cegar.rs:679, 860–880`; the TypeScript model keeps the two clauses apart, `milp.ts:2096–2105`). So all three families that round 1 named are wrong, in four ways, and my 4.8 million random counterexamples on real weeks never produced the two ties that show the new ones. In 16.6 I declined to act on these two on the strength of reading alone; Gemini then did what I asked for, and the seasons settle it.

The row test itself has the faults the reviewers name: it exits 0 whatever it finds (seen in these runs), and it makes every open game a week game, so the model it tests is not the one a week question builds.

**The endless repeat is explained.** Gemini traced the repeat of 16.2 to the way a column is fixed: the new bounds overwrite the old ones instead of narrowing them (`highs_ffi.rs:536–542`). For a rival that is ahead whatever happens, the model first sets "rival finishes ahead" to 1 and writes no row (`reify_ge`), and the top-seed question then sets the same column to 0, which silently removes the contradiction (`highs_cegar.rs:529–531`). With a switch that narrows instead (patch p27): the question that repeated 7,000 times in 45 s no longer repeats at all, the model reports the empty domain, and all 1,800 samples for that team finish within two minutes with nothing excluded.

**The carry accepts an output made from other scores.** Codex's pair: the same season with one earlier result reversed, and the old output handed over with the new input. The engine reports the earlier output as used and writes, both as complete lists, "T clinches the playoffs with a home win" and "T is eliminated whatever happens". `earlier.rs:230–298` checks that the earlier input fits the current one and never that the earlier output was made from that input.

**The full set of ways (decision 10).** For every complete list of the prototype's outputs I computed every way that cannot be widened, with the engine's own merge (`implicants.rs`, which computes that set before it trims):

| Lists | Count | Ways as printed today | Every way |
|---|---|---|---|
| The 39 weeks, complete lists with at least one way | 894 | 21,340 | 23,007 |
| of these, unchanged | 871 | | |
| of these, longer | 23 | | |
| NYJ 2023 wk 15, playoffs, eliminate (largest ratio) | | 14 | 28 |
| TB 2021 wk 17, top seed, eliminate | | 187 | 346 |
| BUF 2020 wk 16, top seed, eliminate (most added) | | 2,877 | 3,645 |
| CHI 2021 wk 15, playoffs, eliminate | | 2,289 | 2,289 |
| ARI 2021 wk 17, top seed, eliminate | | 7,987 | 13,261 |
| TEN 2021 wk 16, playoffs, clinch | | 8,709 | 47,243 |

815 of the 894 lists have at most ten ways. The merge took at most 1.4 s on any list of the 39 weeks, 10 s on ARI and 86 s on TEN. Trimming the full sets again gives exactly the printed counts on every list where I ran it (all but TEN).

**How many scenarios would wait, and how many a search can settle (decisions 9 and 11).** In the prototype's outputs of the 39 weeks, 84 of the 900 lists that have any way rest on the solver somewhere; 46 of the 84 have at most ten ways. I put up to 20 ways of each of those lists to the search-only re-proof of the repo's engine, with the 30 s a way the site uses: 901 ways on 84 lists, 738 confirmed, 163 undecided (18%), none contradicted; 51 lists had every sampled way confirmed and 33 had at least one undecided. With 5 minutes a way instead of 30 s, 53 of those 163 were confirmed (in 38 to 293 s) and 110 stayed undecided, none contradicted: 12% of the sample, on 27 lists. The prototype marks whole lists, not ways, as resting on the solver, so the sample includes ways a search had proven anyway; among the ways that truly rest on the solver the undecided share is higher.

### 17.3 Findings accepted, and where they went

| # | Finding | From | How checked | Now in |
|---|---|---|---|---|
| 1 | `pwccom3` excludes real counterexamples | both | run | phase 1 step 2 (deleted); section 9 |
| 2 | The sweep family is wrong a second time (the merged clause) | Gemini | run | phase 1 step 2 (deleted); section 9 |
| 3 | A second proof on the base rows cannot be a single solve; it needs its own loop, and a confirmed completion found there is a fault, not a way to drop. Codex: make that model lean, without the optional families | Gemini 1, Codex 1 | read | 6.3 step 4 |
| 4 | The all-ties reading must not reach a question; under it the status-first search answers a wrong "impossible", and the model's correction rows assume the other reading | Gemini 4 | read: both callers pass the plain reading (`scenarios.rs:293, 1363`); season not rerun | section 5, 6.2, phase 1 step 2, phase 4 step 1 |
| 5 | "Controls destiny" drops its solver flag, and the re-proof would ask "eliminated" about an alive team | Gemini 2 | read: `scenarios.rs:427–462, 488–492`, `SolverReproof.php:61, 125–128` | 6.7 item 3, phase 1 step 4 |
| 6 | A withdrawal does not reach copies by content, the refresh after a long run, earlier long-run outputs, the fallback status or borrowed lists, and a refresh can race it | Gemini 3, Codex 3 | read: `SnapshotRunner.php:174–192`, `ScenarioRunner.php:135–151, 343–352`, `ScenarioOutputs.php:50–71` | 6.7, rewritten on the owner's decision 9 |
| 7 | The re-proof returns only the games named in the claim, so the completion cannot be replayed or kept | both | read: `reprove.rs:259–272` | 6.7 item 5 |
| 8 | The carry accepts an output with an input it was not made from | Codex 2 | run | 6.4, phase 3 step 3, section 9 |
| 9 | A condition's wording and its result set are stored side by side; the carry and the cover test read one, the page prints the other | Codex 7 | read: `ScenarioRunner.php:296–314`, `LeagueOdds.php:249–253` | 6.5, section 9 |
| 10 | The row test exits 0, does not test the model a week question builds, and in its learned-rows mode asks only fully pinned samples | Codex 4, Gemini 7 | run (exit status), read | phase 0 step 4, section 9 |
| 11 | The cause of the endless repeat; and a check for an immediate repeat misses A, B, A | Gemini 5, Codex 6 | run | 6.2, phase 1 step 1 |
| 12 | The turn balance can keep choosing a method that declines at no cost | Codex 6 | read: `status_search.rs:3238` | 6.2 |
| 13 | A wins-out question with the team losing: 6.2 said "impossible", section 9 said "rejected" | Codex 6 | read | section 9 |
| 14 | Phase order: the old confirmation and the HiGHS checks were needed after the step that removed what they use | Codex 5, Gemini 8 | read: `cegar.rs:23`, `tests/spike_benchmark.rs:1131–1135` | phase 1 steps 1 and 4 |
| 15 | With the small seasons in the gate, the exits of phases 0 and 1 could not pass | Gemini 6, Codex 4 | follows from rows 1 and 2 | phase 0 exit, phase 1 step 2 |
| 16 | A completion from a search that the replay rejects must be a fault too; a fault should stop its list, not the whole run | Gemini 8 | read | 6.2, phase 3 step 2 |
| 17 | Equality with a partial reference would reject an engine that finishes the list | Codex 4 | read: BUF 2021 wk 15, 249 ways and partial in TS, 530 and complete in the prototype | phase 0 step 2, section 9 |
| 18 | A borrowed way widened for the weaker target is a new claim; the widening keeps a side list of unproven solver answers | Gemini | read | 6.3 step 4, phase 2 step 1 |
| 19 | Keep the output's shape and put the solver flag of each way beside it; carry the flag through merge, borrowing and carry | Gemini | read | 6.3 step 6, 6.4, 6.5 |
| 20 | The slow list without region shortcuts is explained, and the round-1 replacement is withdrawn by its author | Gemini | its measurements, not rerun | phase 2 step 2 |

### 17.4 Questions 13 to 17, in short

13. **What random sampling reaches too rarely:** the seasons now listed in section 9, from both.
14. **`swp3c`: repair or delete?** Delete, and `pwccom3` and the sweep clauses with it (both). Start from the rows the rules need; an optional family comes back only if it passes the small seasons and shortens whole-list time under CP-SAT. The HiGHS measurements cannot rank them (Codex).
15. **What withdrawal misses:** row 6. On the same build making the same claim again, both said: replay stored completions against new claims, and have that build's solver claims wait for their re-proof from then on. The owner's rule is the second half, always.
16. **Paths for an unproven way:** the single-solve second proof, widened borrowed ways, the widening's side list, flags lost in merging, borrowing or carrying, and the mismatched carry. All are in 6.3 to 6.5.
17. **Other correction rows tested under the wrong reading of a tie:** neither found one. Gemini gives the argument branch by branch and reports one more fault of another kind from reading (`highs_cegar.rs:3315`); Codex advises excluding the exact rejected assignment wherever a general premise cannot be tied to the resolution that rejected the candidate.

### 17.5 Not rerun, or not checked

- Gemini's all-ties season for the status-first search. The reading is removed from questions instead.
- Gemini's further correction-row fault at `highs_cegar.rs:3315`. Phase 1 step 2 builds a season for it first.
- The race between a refresh and a withdrawal (Codex 3): read, not run, and no longer the design.
- Gemini's measurements of NO 2023 wk 14.
- Codex's replays of its two saved solver models with presolve off. I ran the row test on its season, not its model files.
- Whether either new clause family ever changed a published list. Codex did not establish it and neither did I.

### 17.6 Where I disagree

1. **Codex 2 as a blocker.** Reproduced, and the digest is cheap and goes in. But the site builds each pair from one snapshot's own input and output (`ScenarioRunner.php:226–231`), so it takes a storage fault to pair them wrongly. Phase 3.
2. **A confirming loop that excludes only exact rejected assignments (Codex 1).** It would take the correction-row code out of what a kept way rests on, which is the right aim. I expect it to finish on few ways, since each rejected candidate then removes a single completion; Gemini makes the same point about the repeat of 16.2, where a question with 30 open games would lose one assignment in 3^30 at a time. Phase 1 measures it; where it finishes it is the stronger proof, and the loop with general correction rows stays the fallback.
3. **Gemini 3's remedies** (withdraw across every snapshot with the same content, reject earlier sources, reruns for one team and target). Not built. With nothing unproven on a page there is nothing to chase; what remains is that the pending state travels with the row (6.7 item 7).
4. **Storing a withdrawn list as empty and incomplete (Gemini 9).** Replaced in the same way. Its observation stands and is used: leaving a row out reads on the page as "this cannot happen this week", so a list with pending ways shows its proven ways with the "not a complete list" note.

## 18. Phase 0 results (2026-12-07)

Phase 0 is done. Six commits on `main`, local and not pushed: `f2baa20` (the engine as it stood), `7623ad4` (the gate: row test, checker and their data), `9e9b5ba` and `271c517` (expected data and the comparison), `2eda6a0` (the two tiers), `5ef7d35` (replays). The site-side changes in the working tree and the CI workflow are untouched.

**What exists.** A crate `crates/standings-gate` with one command: `gate rows` (row test), `gate check` (checker on one output), `gate weeks` (run the engine on weeks, compare statuses and lists with the expected data, optionally check), `gate quick` and `gate full` (the two tiers of section 9). Five tests run with `cargo test -p standings-gate` in about a second. The data is 0.7 MB: inputs, expected statuses and expected lists for the 39 weeks, the four small seasons of 17.2, the five round-2 false lists with the completions that refute them, and sixteen completions a clause is known to exclude.

**The reference.** The TypeScript engine with 8 workers and 15 minutes a week (90 minutes for the three 2021 weeks already run): 4,900 lists for targets still alive, 4,880 of them complete. The other 20 each have the prototype's complete list beside them. 3,744 statuses, 20 of them without an answer on "controls destiny". Eight lists that TypeScript writes for targets its own status pass could not settle in time (each a single empty way, or none) are left out; `clinch` shows those targets as settled.

**Exit checks.**

| Check | Result |
|---|---|
| The engine as it stands, 240 s and 4 workers, all 39 weeks | 4,900 lists: 4,856 complete and equal to the reference; 24 unfinished and inside it; 2 complete where the reference is not (they contain it and equal the prototype's list); 18 unfinished in both. No mismatch. All 3,744 statuses equal. The checker on those outputs: no false way, no suspect |
| The same, on the 19 weeks of the earlier gate | 23 of 2,506 lists unfinished, against 20 in round 3. This run had four weeks at a time on a busy machine, and the engine still stops lists on a clock |
| Checker | flags each of the five round-2 false lists, with searches only, in under a second; passes a true way |
| Row test, small seasons | flags `pwccom3` on both three-club seasons and the merged sweep clause on the four-club season; clean on the division season |
| Row test, 39 weeks, 200 completions a list, learned rows (2,246,400 completions, 1,367,047 counterexamples) | 780 excluded, 388 unanswered. The tie literal on playoff-clinch lists (286 for each model, 98 more when replayed after corrections, 5 ways). The repeat fault of 16.2 on top-seed elimination questions (387 unanswered at a cap of 256 corrections) |
| Row test, `swp3c` | too rare for 200 samples. The sixteen completions of 16.2 are stored and replayed: with the team's later games settled as the engine settles them, all sixteen are still counterexamples and one is still excluded (WSH 2023 wk 15) |
| Row test against the TypeScript model (step 5) | 117,985 solves, none excluded: 55,084 on the 39 weeks (29,611 counterexamples) and 62,901 on the three wild-card seasons. The counterexamples the Rust models exclude are feasible in the TypeScript models, so the engine on the site does not share these faults |

**New findings for phase 1**, both from the learned-rows run and reproducible with the same seed (`gate rows --samples 200 --learned --team nfl-den 2022w13`):

- DEN 2022 wk 13, playoffs, eliminate: a way with a few games left free that both models call impossible although one completion inside it is a counterexample.
- MIA 2025 wk 13, playoffs, eliminate: one question that reached the cap of 256 corrections on the linear model.

**Where this differs from the wording of section 8.**

- The row test runs on the engine's two models as they are. The lean model does not exist before phase 1.
- For the TypeScript test the three wild-card seasons were given three more open games each: as built, they leave the TypeScript model without a column, because it only has columns for open games that touch the team's conference. The script is in the scratch folder (`phase0\ts_rows.mts`), not in the repo; the TypeScript engine is frozen.
- Codex's mismatched pair for the carry is not stored as a file. It is the season `wildcard-three-clubs-sweep-open-decider` with one earlier result reversed, and the carry test of phase 3 builds it.
- The quick tier takes 8 min 39 s with 8 jobs (1,040,400 row-test completions, then 16 weeks). Both tiers end with a failure status until phase 1 has removed the wrong clauses; that is the row test doing its job.
- `rustfmt` is not installed for the toolchain on this machine, so the new files are formatted by hand.

## 19. Phase 1 results (2026-12-07)

Phase 1 is done. Six commits on `main`, local and not pushed, each reviewed by Codex before it was committed: `49941e7` (the three clause families deleted), `8cddb69` (the exact integer model and the CP-SAT helper), `e8ab730` (model faults fixed, the progress rule, random small seasons in the gate), `de5e65d` (the question path, `ask`), `2ddb1b6` (the lists and the statuses ask through it), `ccf988f` (what it replaced is deleted). The site-side changes in the working tree and the CI workflow are untouched. The site still runs the TypeScript engine.

**What exists.**

- `model.rs`, `cpsat.rs`, `cpsat_helper.py`: an integer model whose domains only narrow and whose rows have finite sides, solved by CP-SAT in a helper process (one per solving thread, one worker, fixed seed, OR-tools pinned to 9.15.6755 and checked when the helper starts). A model goes to the helper once; after that only new rows and bounds. The engine needs a Python with that OR-tools: `STANDINGS_PYTHON`, or `python3` / `python` on the path. No HiGHS anywhere.
- `ask.rs`: `Asker` answers the questions of one list or one status. Two modes; cheap searches under step limits, each skipped on a list where it stops answering; then search and solver in turns on counted allowances (32,000 nodes and 0.05 units of CP-SAT's deterministic time, fourfold per round); every "possible" answer replayed; a fault where the engine contradicts itself; the second proof.
- `highs_cegar.rs`: the rule model with `turn` as its only way to solve, the exact-assignment row after every rejected candidate, and three variants of itself (lean, reduced, exact corrections).
- `scenarios.rs`: lists and statuses ask through `Asker`. A kept way gets its second proof before the merge unless a search proved it as it stands. A status the solver settles gets the same proof. "Controls destiny" records whether it rests on the solver. Faults are reported in the output and fail the gate.
- The gate: `gate ask` (the question path against every completion of small seasons, search against solver on real weeks, every prover of the second proof on its own), the row test on four models, random small seasons of three kinds (`random-<seed>`), seven more stored seasons, and tests that an output of another method is not carried, that ways carried past a played game give the lists of a fresh run, and that the search-only re-proof confirms a true claim, contradicts a false one and leaves both undecided without time. `cargo test --workspace` runs 24 tests.
- The engine crate is 20,438 lines (31,780 before phase 1; the plan's estimate for the end of phase 4 is about 15,000).

**Exit checks.**

| Check | Result |
|---|---|
| Every list and status against the expected data: 39 weeks, 240 s, 4 workers, with the checker | 4,900 lists: 4,867 complete and equal to the reference; 13 unfinished and inside it; 4 complete where the reference is not; 16 unfinished in both. No mismatch and no fault. All 3,744 statuses equal, "controls destiny" included, none unanswered. The checker on these outputs: no false way, no suspect. 29 lists are unfinished, against 42 in phase 0: 18 that phase 0 left unfinished now finish, and 5 that it finished do not (below). No week runs past its 240 s |
| Row test, 39 weeks, 200 completions a list, learned rows, four models (linear, full, lean, reduced) | 2,246,416 completions, 1,366,922 counterexamples: none excluded, none undecided (phase 0: 780 excluded, 388 undecided) |
| Row test, 11 stored and 2,000 random small seasons, learned rows | 31,583,520 completions on 263,196 lists, 17,102,230 counterexamples: none excluded, none undecided |
| Question path against every completion of the small seasons (11 stored, 2,000 random) | 5,263,920 questions on 263,196 lists; 15,791,760 answers (both methods, search only, solver only) and 7,895,880 second proofs (as the engine runs them, and each of the four provers alone) compared with every completion: none wrong, no fault |
| Search against solver on the 39 weeks (agreement, both directions) | 67,392 questions on 11,232 lists: both methods answered 67,319 and agree on every one; 73 were left open by one method within its rounds. The solver proved a wider way than asked 13,694 times, and the search found a counterexample in none. No fault |
| Times table | below |
| Turn balance (the method that has used less goes first) against the fixed order (solver first) | Equal within noise, so not adopted; below |
| Lean second proof against the variant without general correction rows | 137 of 228 ways against 27; below |

Which build each check ran on: the row test of the small seasons on `2ddb1b6`, and the row test of the weeks on step 5 before its last three unused leftovers were removed; neither difference touches the model. Every other check is on `ccf988f`. The gate's `full` command chains the same five stages; they were run one by one so that the long ones could overlap.

**Faults found and fixed in phase 1.** All in the solver's model or the code around it; none of them is in the TypeScript engine's model.

1. The three clause families of 17.2, deleted, also from the second copy of them in the old path's own model (Codex).
2. The repeat fault of 16.2: fixing a column widened its bounds. Domains now only narrow, and every rejected candidate adds the row that excludes exactly its assignment.
3. Five faults in the model and its correction rows, each with a stored season that fails before the fix: the "wins its division" test in the playoff-clinch shortcut; a club without a scheduled game; Gemini's `check_set` fault (confirmed); a winless club at strength of victory; a head-to-head row for more than two clubs where one of them has no game against the others. Three of the five were found by the random small seasons, two by Codex.
4. Rows that assume a regular schedule (every club has a conference game, any two clubs of a division meet) were built for seasons that are not regular (Codex). The optional rows are now built only on a regular schedule.
5. In the question path (Codex): the status-first search stalled at its refinement depth without handing over; a helper that failed made the engine panic.
6. In the routing (Codex): a list that is tried again in the second pass and then ends in a fault had already lent its ways; an output of the engine before this phase, or of the TypeScript engine, was carried as proven (the scenario method is now `exact-scenarios@3`); the faults of statuses computed inside a scenario run were dropped.

The two phase 0 findings (DEN 2022 wk 13, MIA 2025 wk 13) are gone with fault 2 and the clause deletion.

**The second proof, measured.** Each prover alone, on a model made for the way, on every second proof of the 39 weeks (228 ways on 68 lists; up to 4.25 units of effort a model, three turns for the search). No prover found a counterexample.

| Prover | Proves | of 228 |
|---|---|---|
| Search (110 in its first turn, 19 in the second, 22 in the third) | 151 | 66% |
| Lean model, general correction rows | 137 | 60% |
| Lean model, exact assignments only (Codex's stricter loop) | 27 | 12% |
| Reduced model, exact assignments only | 97 | 43% |
| Fresh copy of the list's model (median 0.2 s) | 226 | 99% |

The exact-only lean model proves only ways that need no correction at all. So the stricter loop is not "the proof to use" on the lean model. Its idea lives on in the reduced model.

**Turn balance, measured.** Both rules on all 39 weeks at 240 s and 4 workers, side by side under the same load (heavier than in the times table, so more lists are unfinished here).

| | Fixed order | Less used first |
|---|---|---|
| Seconds, 39 weeks | 4,546 | 4,548 |
| Lists unfinished (the same lists) | 38 | 38 |
| Seconds on the 1,165 lists both finish | 2,302 | 2,327 |
| Of the 45 lists of 10 s or more: faster by more than 15% | 3 | 1 |
| Questions asked on the 38 unfinished lists before the stop | 24,066 | 24,374 |

The one list where the rule shows is the one the plan named: NE 2021 wk 15, playoffs, clinch, which the search answers, got 35% further (541 questions against 400). Nothing else moves beyond noise, because in a round both methods get their turn anyway. The fixed order stays the default; the rule stays in the code (`Balance::LessUsedFirst`) and should be measured again on the long lists run to the end, where it has more to decide (phase 5).

**Times.** Whole weeks at 240 s and 4 workers; seconds of the scenario run and lists left unfinished.

| Week | Phase 0 (HiGHS, old path) | Old path on CP-SAT | Phase 1 |
|---|---|---|---|
| 2020 wk 12 | 239 s, 1 open | 35 s | 55 s |
| 2020 wk 13 | 184 s, 1 open | 184 s, 1 open | 239 s, 4 open |
| 2020 wk 15 | 183 s, 1 open | 66 s | 36 s |
| 2020 wk 16 | 229 s, 3 open | 229 s, 3 open | 229 s, 3 open |
| 2021 wk 12 | 11 s | 6 s | 39 s |
| 2021 wk 13 | 64 s | 25 s | 151 s |
| 2021 wk 14 | 51 s | 21 s | 27 s |
| 2021 wk 15 | 239 s, 4 open | 239 s, 5 open | 239 s, 4 open |
| 2021 wk 16 | 239 s, 3 open | 239 s, 3 open | 230 s, 2 open |
| 2021 wk 17 | 239 s, 3 open | 236 s, 2 open | 195 s, 1 open |
| 2022 wk 12 | 86 s | 43 s | 110 s |
| 2022 wk 13 | 239 s, 1 open | 49 s | 57 s |
| 2022 wk 14 | 21 s | 18 s | 50 s |
| 2022 wk 15 | 236 s, 2 open | 222 s | 229 s, 1 open |
| 2023 wk 13 | 29 s | 12 s | 93 s |
| 2023 wk 14 | 239 s, 3 open | 239 s, 3 open | 239 s, 2 open |
| 2023 wk 15 | 239 s, 3 open | 239 s, 3 open | 239 s, 3 open |
| 2023 wk 16 | 239 s, 6 open | 239 s, 3 open | 239 s, 3 open |
| 2024 wk 13 | 239 s, 2 open | 211 s | 215 s, 1 open |
| 2024 wk 14 | 239 s, 2 open | 121 s | 218 s |
| 2024 wk 16 | 36 s | 11 s | 1 s |
| 2024 wk 17 | 61 s | 48 s | 102 s |
| 2025 wk 12 | 239 s, 2 open | 239 s, 2 open | 239 s, 3 open |
| 2025 wk 13 | 68 s | 24 s | 187 s, 1 open |
| 2025 wk 15 | 197 s, 1 open | 195 s, 1 open | 232 s, 1 open |
| 2025 wk 16 | 239 s, 1 open | 206 s, 1 open | 196 s |
| 2025 wk 17 | 183 s, 1 open | 183 s, 1 open | 29 s |
| 2026 wk 12 | 239 s, 2 open | 195 s, 1 open | 136 s |
| 11 other weeks | under 30 s each, every list finished | | |
| **All 39 weeks** | **4,776 s, 42 open** | **3,801 s, 29 open** | **4,293 s, 29 open** |

The columns are commits `5ef7d35`, `de5e65d` (CP-SAT in, the lists still on the old path) and `ccf988f`. The phase 1 column ran beside one other job of 8 threads. The five lists that phase 0 finished and phase 1 does not: three top-seed lists of 2020 wk 13 (MIA, WSH, CHI), which the passes starve; NYG 2025 wk 12, playoffs, eliminate, which the one-shot model used to prove; and NYJ 2025 wk 13, playoffs, eliminate, which phase 0 wrote in 62 s with at-least ways and which is a long list as plain ways. The first two are explained below.

**Where this differs from the plan.**

- *The second proof is four provers in order, not the search and then the lean model.* The lean model alone cannot finish many mid-season ways: one that the list's model proves in 0.4 s was open after 135 s of search and lean model, and three weeks ran into the 240 s limit on second proofs alone. Now: the search (one turn), the lean model (two turns, general corrections, made for the way), a reduced model (two turns, exact corrections only, kept for the list), then a fresh copy of the list's model until it answers. The reduced model is Codex's: the optional rows cut off after the conference record, so without the sweep, common-game and strength-of-victory rows between divisions. A prover that settles neither of its last two ways on a list sits out and is tried again every eighth time. A model is kept from one way to the next only if it corrects with exact assignments, so that a wrong general row learned on one way cannot help to prove another (Codex showed that it can). The output says which prover proved a way; everything but the search counts as resting on the solver and stays pending under 6.7.
- *A turn in progress is cut at the run's stop.* The plan stops a question at the end of a turn. A turn of a late round runs for minutes, so a 240 s run ended after 414 s and four quick lists behind it never started. The solver gets the time left as CP-SAT's time limit, the searches as the deadline they already took. A cut turn is dropped; it is not an answer. The cut is cooperative, and a limit on the wait for the helper's reply is still to come (phase 3, with the watchdog for a silent helper).
- *Step 4 already removed some of phase 2's list*: the at-least extraction, the old widening with its side list, the switch to the point-by-point order on a clock, and deferred leaves. They called what step 5 deletes. The engine writes plain ways only; it still reads at-least ways from an earlier output of its own method, of which none exist.
- *The negative test for a wrong row* adds a row that is wrong on purpose (`add_wrong_row_for_test`). The four wrong clauses are not put back for it: phase 0 showed the row test flags them, and their stored seasons and the sixteen replays stay in the gate.
- *Random small seasons* were not in the plan. They found three model faults within minutes that 1.4 million random completions of real weeks had not, and are now in both tiers.
- *The old wall-clock test file* (`tests/spike_benchmark.rs`) has five of its six tests marked as ignored: they assert run times, trimmed lists and at-least ways, and one reads a file that is not in the repo. Its oracle test stays active. Phase 4 replaces the file.
- *Left as they were*: the clock limits as stop times (a list's question limit, the 60 s for second proofs after it, the pass limits of the statuses), the two passes, and the merge with its trimming. Phases 2 and 3.

**Two things the 39 weeks showed that the plan did not expect.**

1. *The one-shot model is effective under CP-SAT.* The plan deletes `milp_oneshot.rs` because the prototype bypassed it; that was measured with HiGHS. With the old list path on CP-SAT (commit `de5e65d`) the 39 weeks take 3,801 s with 29 lists unfinished, against 4,293 s with 29 unfinished for the new path: the old path is 2 to 8 times faster on seven mid-season weeks (2021 wk 12 and 13, 2022 wk 12 and 14, 2023 wk 13, 2024 wk 17, 2025 wk 13) and slower on four (2020 wk 15, 2024 wk 16, 2025 wk 17, 2026 wk 12). One list shows it starkly: NYG 2025 wk 12, playoffs, eliminate (3 ways) takes 7 s through the one-shot model, and the new path cannot prove one of its ways in 360 s (17 units of solver effort, 10.9 million search nodes). Against every completion of 131 small seasons the one-shot model answered 89,322 of 137,592 ways, none wrongly (58,389 with a counterexample that the replay confirms, 30,933 "impossible"), and gave no answer on 35%. Those counts do not say how many of its answers no other prover gives (Codex). It is deleted as planned and stays in the history at `de5e65d`. Under the rule that a kept way needs a second proof by another prover it can add speed but not reach: a way only it can prove still has no second proof. It is a candidate for phase 5, as a first prover whose answers the others confirm.
2. *The two passes starve quick lists behind one long list.* A list that needs more than the first pass's 1.5 s waits for the second pass, where one long list of an earlier stage holds everything behind it (2020 wk 13: PIT's playoff-clinch list runs 230 s, and three top-seed lists that need a few seconds never get a second try). The old engine finished those lists in the first pass; with second proofs they take longer. Phase 3 replaces the passes by list tasks, which removes this.

**For later phases.**

- Phase 2: a widening probe with a budget (Codex; 6.2 already allows declining); measure it with the widening rule.
- Phase 3: the watchdog for a silent helper and a limit on the wait for its reply; the digest of the input for the carry; a new status method beside the new scenario method.
- Phase 5: the one-shot model as a first prover; more search turns in the second proof (41 more of the 228 ways would be proven by search, and so shown at once, with a second and third turn).

## 20. Phase 2, first part (2026-12-08)

At the end of this part phase 2 was not done. Steps 1 and 4 were, with two of the phase's exit checks and the region test. Steps 2 and 3 waited for the owner's word on the one-shot model (below) and are in section 21. Six commits on `main`, local and not pushed, each reviewed by Codex before it was committed: `612e9a7` and `e65d251` (step 1), `349ecc8` and `64fa5d8` (step 4), `f3fcaee` (the repeat-run check), `7710255` (the region test). The site-side changes in the working tree and the CI workflow are untouched. The site still runs the TypeScript engine.

**What phase 2 delivers, and what it does not.** Phase 2 makes the lists right in how they are kept, written and checked. It does not make the long lists fast: that is phase 5, and whether a list finishes inside a site run is phase 3 (scheduling) and phase 5 (speed). At 240 s a week, 21 of 4,900 lists are still unfinished (29 after phase 1), and each of them is written as what is proven so far and marked as not complete.

**Done.**

| Step | What | Commit |
|---|---|---|
| 1 | A way is proven as it stands at the moment a list keeps it; the pass at the end is gone. A stop, a list that borrows and the next run see proven ways only. A way that counts as impossible and holds results the list found possible is a fault, whichever comes first | `612e9a7` |
| 1 | What was left of the at-least ways is deleted. A condition that is not a plain one is refused where a list or a claim is read. An earlier output is read for its own source | `e65d251` |
| 1 | A budget of rounds for the widening probes: measured, not adopted. On 11 long lists and the 39 weeks it never helped | none |
| 4 | A complete list is written as every way that cannot be widened, without limits; a stopped list as its kept ways, unmerged. Every run checks what it wrote against what the list holds (`fullset.rs`): every pair of ways up to 5,000,000 pairs, an evenly stepped sample beyond, every pair in the gate's full tier | `349ecc8` |
| 4 | Beside each written way, whether it rests on the solver; and what a list that rests on the solver holds: the kept ways a search has to prove again (`solver_kept`) and the ways a search proved (`search_kept`). One rule for these records (`check_proof_records`), applied by the writer, by the next run and by the gate. The next run starts from them. An earlier output is read as strictly as the engine writes, and has to be about the week of its own input. The re-proof refuses a claim that stands for no results | `64fa5d8` |
| exit | The repeat-run check (`gate repeat`): one worker against several, complete lists compared as the bytes printed | `f3fcaee` |
| exit | The region test (`gate regions`, `weeks --regions`), and a fault where a region a list found possible shares results with a way that counts as impossible, in both orders | `7710255` |

**Not done, waiting for the owner.** Step 2 (delete the two large region shortcuts, measure the two points-only ones) and step 3 (remove the unknown and fallback branches and the clock limits). Step 3 follows step 2, because the clock limits it removes sit in the region code that step 2 decides on. Step 2 keeps or deletes shortcuts by measured time, and the deleted one-shot model would shift those times if it came back: on the uncapped run of 2025 week 12 after phase 1 every list finished (1 h 56 on four workers; three lists took 21, 37 and 95 minutes), so the one-shot model is a question of speed only. My recommendation is to leave it deleted and measure it in phase 5. The owner decided so on 2026-12-08. Steps 2 and 3, and the same week run again without a cap on the engine of `7710255`, are in section 21.

**Differences from the plan.**

1. *One more field in the output.* 6.5 names a flag beside each way and the solver-backed kept ways. A list that rests on the solver now also writes the ways a search proved. Without them the next run could not tell which part of a merged way a search had proven, and Codex showed three ways that went wrong: a proof lost after a game was played, a need to prove more again after a refresh, and records that could not be checked. With both parts written, everything a list says of its proofs is worked out again from them. The site has no use for the field. Over the 39 weeks 49 of 4,900 lists rest on the solver; they write 725 ways to prove again and 753 ways a search proved, against 18,150 ways in all.
2. *The region test is by sampling, not by enumeration with the later games fixed* (section 9). A region today can rest on several later completions, so there is no one completion to fix. What is tested is the claim the list acts on: every combination inside a region is possible. The stricter form belongs with step 2.
3. *A negative in the region test is a proof only on late weeks.* With at most seven games after the week, every completion is put through the seeding code. With more, two searches that agree are reported as a suspect, because they prune by one routine (Codex).
4. *Step order.* Step 4 and the two checks were done before steps 2 and 3, which wait.
5. *The gate crate depends on `serde` directly* (it was in the workspace), for the reader that refuses a field written twice.

**Checks.** All on the engine of `7710255` unless said.

| Check | Result |
|---|---|
| Every list and status against the expected data: 39 weeks, 240 s, 4 workers, with the checker | 4,900 lists: 4,873 complete and equal to the reference; 7 unfinished and inside it; 6 complete where the reference is not; 14 unfinished in both. No mismatch, no fault, no false way, no suspect, no badly written list. All 3,744 statuses equal. 21 lists unfinished (phase 1: 29); 3,768 s over the weeks (phase 1: 4,293 s) |
| The full set, every pair of ways (`--every-pair`), 39 weeks, on `349ecc8` | No list that is not the full set of its ways |
| Repeat run, 39 weeks, one worker against four, both at 240 s | 4,870 lists complete in both and the same bytes; 9 unfinished with one worker and inside the other run's list; 21 unfinished by both; no difference; the same lists in the same order in every week |
| Region test, 39 weeks, 12 regions a list | 8,140 regions, 197,256 combinations of results: 197,226 possible, 30 undecided, none wrong, no suspect, no complete list without a region. No fault from the engine's own check of regions against ways |
| Region test, 11 stored and 2,000 random small seasons | 108,751 regions, 1,549,927 combinations, all possible (14 seasons have no list) |
| Quick tier (row test, question check, 13 weeks with the checker), on `349ecc8` | Clean |
| `cargo test --workspace` | 41 tests (24 after phase 1) |

Not run again in this part: the row test and the question check of the full tier. The model and the question path did not change.

**What the reviews found.** Twenty-two rounds over the six units. None of the findings was a wrong list on real data; all were paths by which one could arise or by which the gate would not see it.

- *Step 1*: a way refuted by a completion the list had saved itself was kept; borrowed ways were lost on a stop; a counterexample found after a way was kept was ignored; a condition with both forms was read as plain.
- *The full set*: the check on what was written could lose a kept way; my estimate of the cost of checking every pair was wrong by orders of magnitude (Codex measured 104 s for 13,261 ways and about five and a half hours for the largest list), hence the sample in a run and every pair in the gate.
- *The proof records* (four rounds): an earlier output whose records disagree could turn a way that waits for its proof into a proven one; the re-proof confirmed a claim that stood for no results; a list that borrows dropped the lender's search proof; a refresh that is stopped at once dropped a way that was showing.
- *The repeat-run check* (four rounds): it could compare one worker with itself through a kept file, pass an unfinished list that contradicts a complete one, pass with nothing compared, and it compared parsed values, not bytes.
- *The region test* (four rounds): a stop during widening could hide a contradiction between an answer and a region (now every impossible answer is held against the regions before it is cached); an output could leave a game out of its list of games and so hide it from the gate; the test could pass having looked at nothing; ties were drawn one time in twenty-four instead of one in eight.

**For step 2, noted.** The witness buffer stops growing at 128 and the list of known impossible ways at 256; a region is not held against an answer that has left that list and was not kept. Codex's bound by points (the leader's least final percentage against each rival's most) would confirm some suspects of the region test on early weeks, should one turn up.

## 21. Phase 2, second part: steps 2 and 3 (2026-12-08)

Phase 2 is done. The owner decided on 2026-12-08 that the one-shot model stays deleted and is measured in phase 5, and that step 2 goes ahead. Three commits on `main`, local and not pushed, each reviewed by Codex before it was committed: `434102a` and `0aa07aa` (step 2), `9a3ac98` (step 3). The site-side changes in the working tree and the CI workflow are untouched. The site still runs the TypeScript engine.

**What these steps deliver, and what they do not.** A list now accepts a region of results in one way only, and the gate can hold every accepted region to it. About 2,000 lines of shortcuts are gone, and how far a region grows no longer depends on the load of the machine (difference 5 below lists the limits that are left, all outside the region code). The lists did not get faster by much: the 39 weeks take 2 to 3% less time and leave four fewer lists unfinished at 240 s. Making the long lists fast is phase 5, and whether a list finishes inside a site run is phases 3 and 5, as before.

**The uncapped run that section 20 announced.** 2025 week 12 on the engine of `7710255`, four workers, no cap: every list complete, no fault, 1 h 51 (after phase 1: 1 h 56). The three slow lists: NO top seed 94 min, WSH top seed 31 min, NYG playoffs 18 min (after phase 1: 95, 37 and 21 min). My first attempt at this run left out the long time limit, so it stopped at the default 240 s; that output is not used.

**Done.**

| Step | What | Commit |
|---|---|---|
| 2 | The witness test and the portfolio test of a region are deleted, with the seven helpers only they used. A list accepts a wider region only when an exact search over the week's games, with every later game fixed as one completion has it, finds no combination that decides the question. A completion that comes from a shortcut and not from a question is replayed through the seeding code, and one that fails is a fault of the list | `434102a` |
| 2 | The two points-only shortcuts are deleted as well: the strict-points test and the out-of-reach widener, and with the widener the test that ended a list before it started when nothing can be decided this week. Every region now holds with one set of later results | `0aa07aa` |
| 2, gate | The region test in the form section 9 describes: a run writes each sampled region with the later results it holds with, and the gate puts combinations inside it through the seeding code with exactly those. Nothing is searched, so a wrong region is a finding and never a suspect. A complete list that wrote every region it found has to cover the week with its ways and regions | both |
| 3 | The region code has no clock of its own: its searches keep their node limits and take the stop of the list. The limit on the stack of the top-down order is gone (it could not be reached). A map of the week's results that gives no answer is a fault, where the list used to go on or call itself unfinished | `9a3ac98` |

**Measured for step 2.** Switches read from the environment in a scratch build of `7710255`; the switches are not in the tree.

All 39 weeks at 240 s and 4 workers, the three variants at once on one machine:

| | As committed (`7710255`) | The two large shortcuts off | All four off |
|---|---|---|---|
| Seconds over the 39 weeks | 4,196 | 4,085 | 4,095 |
| Lists unfinished | 29 | 25 | 25 |
| Lists complete and equal to the reference | 4,868 | 4,870 | 4,870 |
| Mismatches, faults | 0 | 0 | 0 |

The machine was busier than for the 21 unfinished lists in section 20, so only the columns compare. The same 25 lists are unfinished in the last two columns, and the 4,870 lists that are complete in all three have the same ways.

Eight long lists alone, one worker, no cap:

| List (the longest list of the team) | Ways | As committed | Large off | All four off |
|---|---|---|---|---|
| JAX 2023 wk 16, top seed, eliminate | 1,711 | 191 s | 101 s | 102 s |
| GB 2025 wk 16, top seed, eliminate | 1,329 | 232 s | 137 s | 137 s |
| NO 2023 wk 14, top seed, eliminate | 175 | 555 s | 532 s | 536 s |
| ATL 2023 wk 14, top seed, eliminate | 23 | 144 s | 143 s | 143 s |
| LV 2026 wk 12, top seed, eliminate | 11 | 153 s | 163 s | 155 s |
| LAC 2023 wk 16, playoffs, eliminate | 823 | 1,309 s | 1,293 s | 1,293 s |
| NYJ 2025 wk 13, playoffs, eliminate | 11 | 927 s | 893 s | 892 s |
| NE 2021 wk 15, playoffs, clinch | 202 | 842 s | 1,009 s | 1,010 s |
| **All eight** | | **4,354 s** | **4,270 s** | **4,269 s** |

Every list is the same in all three columns.

- *The list the plan named is explained.* NO 2023 wk 14 took 1,545 s without the large shortcuts and 809 s with them in the prototype. With the question path of phase 1 (cheap searches under step limits that sit out where they stop answering) and the widening rule of 15.3 (two results only while the solver answers the list) it is no slower without them. That is what Gemini measured in round 2 (17.3 row 20).
- *Where the large shortcuts cost.* On JAX and GB more than half of the time went into the shortcuts themselves: 107 of 191 s and 115 of 232 s inside the region growth, against 14 and 18 s without them.
- *One list is slower without them:* NE 2021 wk 15, by 20%. It asks fewer questions (1,657 against 1,894) and spends 1 s in the region growth; the time is in its questions, which on this list go to turns. Two runs without the shortcuts took the same time to the second, so it is the order of work and not the load. It is a list for phase 5.
- *Early weeks*, where the whole-week test did the most: weeks 3, 6, 9 and 11 of 2025, made from the week 12 input by taking the later results out, 192 lists each. With the points-only shortcuts on and off: 0.2 s against 0.3 s, 0.3 against 0.4, 0.2 against 0.3, and 229 s against 229 s (week 11, which has one long list).

**Measured for step 3.**

| | Second unit of step 2 (`0aa07aa`) | Step 3 |
|---|---|---|
| Seconds over the 39 weeks, 240 s and 4 workers, the two side by side | 4,006 | 3,994 |
| Lists unfinished | 26 | 25 |
| Lists complete in both | 4,874, with the same ways | |
| The eight long lists alone, one worker, no cap | 3,301 s | 3,310 s |

The eight lists are the same in both columns and none differs by more than 9 s. They ran alone on the machine, so their seconds do not compare with the table of step 2, which ran three variants at once. In the 39 weeks the one list that differs is CHI 2020 wk 13, top seed, eliminate, which finishes close to the limit. The millisecond limits alone, on and off by switch in the scratch build, all 39 weeks side by side: 4,110 s and 24 lists unfinished with them, 4,114 s and 25 without (KC 2020 wk 16, top seed, clinch, another list at the limit), and the same ways in all 4,875 lists complete in both. With the limits off, two runs of NE 2021 wk 15 asked the same 1,651 questions and found the same 337 regions; with them on, two runs of NO 2023 wk 14 on one build asked 2,524 and 2,539. The node limit is not what holds the regions small: with sixteen times as many nodes NO and NE found the same regions.

**Exit checks of the phase.** On the engine of `9a3ac98`.

| Check | Result |
|---|---|
| Every list and status against the expected data: 39 weeks, 240 s, 4 workers, with the checker | 4,900 lists: 4,871 complete and equal to the reference; 9 unfinished and inside it; 5 complete where the reference is not; 15 unfinished in both. No mismatch, no fault, no false way, no badly written list. All 3,744 statuses equal. 24 lists unfinished, with two timing runs beside it for the first half hour (section 20: 21, alone) |
| Region test, 39 weeks, 12 regions a list | 9,213 regions, 1,967,084 combinations of results put through the seeding code with the later results written beside the region: all possible. No complete list that fails to cover its week |
| Region test, 11 stored and 2,000 random small seasons | 99,077 regions, 6,469,497 combinations, all possible (14 seasons have no list) |
| Repeat run, 39 weeks, one worker against four, both at 240 s | 4,867 lists complete in both and the same bytes; 10 unfinished with one worker and inside the other run's list; 23 unfinished by both; no difference |
| Row test of the quick tier: 16 weeks, and 81 small seasons with learned rows | 2,190,608 completions, 1,255,823 counterexamples, none excluded |
| Question check of the quick tier: the same small seasons against every completion, the 16 weeks search against solver | 220,716 questions, none wrong, no fault (15 on the weeks undecided by one of the two) |
| `cargo test --workspace` | 42 tests (41 after the first part) |

Not run again: the row test and the question check of the full tier, and the full-set test with every pair of ways. Since phase 1 the model, the status-first search and the seeding code have not changed at all, the question path has gained two plain readers, and the points bound has lost the out-of-reach pair and gives no answer above 640 games. The 4,870 lists that are complete both on `7710255` and here have the same ways, so what the full-set test found there holds here.

**Differences from the plan.**

1. *The points-only shortcuts are deleted, not kept.* The plan keeps them if they pay; they do not, anywhere measured. The test of a whole week, which the plan did not name, is the widener's test on every result and went with it. They were also the one place left where a list took results as possible without a completion: the widener put its point and its region on the map on a count of points.
2. *The region test is the replay alone.* With every region tied to one set of later results, the half of the test that searched for a completion, with its suspects and its undecided combinations, is gone. 200 combinations a region are replayed, or all of them where the region holds no more than 600.
3. *Two more fields in an output that was asked for regions*: the later results beside each sampled region, and how many regions each list was asked for. The gate reads them from the output as text. Neither is read back by the engine, so an earlier output is carried whatever they look like. The site never asks for regions.
4. *Two new faults*: a completion from a shortcut that the replay rejects, and a map without an answer.
5. *What step 3 leaves for phase 3.* The limits that are stops and not decisions stay until the list tasks of phase 3 step 1 replace the two passes: the run's stop, a list's question limit with the 1.5 s of the first pass, the minute for second proofs past it, the ten seconds kept before the run's stop (a complete list still merges without a limit), and the pass limits of the statuses with their 50 ms for "controls its own destiny". Of these the two passes can still change the order of work with the load: a list that needs about 1.5 s falls into the first pass or the second.

**What the reviews found.** Nine rounds over the three units. As before, none of the findings was a wrong list on real data.

- *Step 2, first unit* (two rounds): a completion from a shortcut that failed its replay was dropped and the list went on, where 6.2 asks for a fault; a region that lost its later results got the weaker test and passed it; an output with a sample of regions in another shape was not carried; the letters of the later results were said to follow the input, which has a cancelled game the season does not count; the conditions of a region were not read as strictly as those of a way.
- *Step 2, second unit* (four rounds): without the whole-week test a season of more than 640 games stopped the run at an assertion of the points bound; a complete list without ways passed the region test on one region; the gate took the size of the sample from the command and not from the output it was reading; an output written loosely (no complete flag, a sample larger than asked for) slipped past the new check; my test for the long season had two clubs meet 600 times, which wraps a counter of the seeding code.
- *Step 3* (three rounds): the growth of a region ran past the stop of the list (382 ms past a 20 ms stop on a season made of ties); the search with a saved completion's later games in the top-down order had a fallback with budgets beyond its stated nodes; the map was asked once more after the stop.
- *One mistake of mine in step 3, caught by measuring.* Codex asked for that search without its fallback in the top-down order. I took the fallback out of the same search inside the widening as well. Side by side on the 39 weeks that cost 156 s and three lists: BUF 2025 wk 17, top seed, eliminate went from 19 s to unfinished at 180 s, because each probe of its widening became a question. The fallback is back there, and the comment at the call says what it is worth.
- *One false alarm of mine.* My rewritten region test failed on the build without the points-only shortcuts and reported a wrong region. The engine was right: the test counted the combinations of a club's other lists, whose regions hold. A direct check on that week found all 169 regions accepted again by the engine's own search with the later results written beside them.

**For later phases.**

- Phase 3: the limits step 3 left (difference 5), of which the 50 ms of "controls its own destiny" decide on a clock whether there is an answer. And the input reader should refuse a season in which two clubs meet more than 255 times: a release build wraps the counters of the seeding code without a word.
- Phase 4: the points bound keeps two parameters that are now always the same (`fixed_worst`, `wins_out`); the helpers that only produce completions (the move of a saved completion, the relaxing and the polishing of a witness) are still to be measured one by one. The engine crate is 18,913 lines (20,912 after the first part of this phase; the plan's estimate for the end of phase 4 is about 15,000). The three lists that forget their oldest entry (128 saved completions, 256 impossible ways, 256 regions; noted in section 20) are as they were.
- Phase 5: on the top-seed elimination lists the regions are small and stay small whatever the search is given (NO 2023 wk 14: 2.7 free games of 15 on average, 2,539 questions for 175 ways). That, and NE 2021 wk 15, is where one list across several cores or a better way to grow a region would pay.

## 22. Phase 3: scheduling, command line, carry, and the site's side (2026-12-08 and 09)

The owner said on 2026-12-08 to go on with phase 3. Phase 3 is done: twelve units and one follow-up, each reviewed by Codex and committed on `main` after its checks. Nothing is pushed (`main` is 68 commits ahead of `origin/main`).

**What this phase delivers, and what it does not.** The engine takes fair turns, has a strict command line, ties every output to the input it was made from, stops its helpers with itself, and tells the site what it is. The site's code for the switch is written and tested: nothing that rests on the solver is shown before a search has proved it. The phase does not make a long list shorter (that is phase 5), it does not remove what phase 4 removes, and it has not put anything on the server: nothing is pushed, and the deploy script and the CI workflow have never run.

### 22.1 Commits

| Step | What | Commit |
|---|---|---|
| 1 | Fair turns: every list and every team's statuses a task on a fixed number of workers; the long-list rule for borrowing; one stop for a run; helpers belong to workers | `01af8cc` |
| 2 | The command line takes only the flags a command has, with no stop unless `--total-ms` gives one; a panic in one list or one team's statuses is a fault of that list or team; one JSON error on stderr with the engine's notices | `c225941` |
| 3 | An output names the input it was made from by a digest, and the carry refuses a pair that does not belong together; the gate holds a saved output against its season; each earlier source is read for itself; the reader refuses more than 255 meetings of two clubs | `c5394b6` |
| 4a | `gate resume`: a run that is stopped and gone on from, held against the stopped run and against a run that was never stopped | `0993626` |
| 4b | The re-proof returns the whole completion, replayed through the seeding code, and says whether a claim had its search | `1372784` |
| 4c | `standings identity`; the statuses' own method (`exact-tiebreaks@2`); the carry refuses across solver and no solver | `106f535` |
| 4d | The life of a helper: it stops when its input stream ends, all of it is stopped with it, its error stream is read, and a solve is waited for only so long | `970ce5a` |
| 4e | The command compiles for Linux | `feb3f64` |
| 4f | The summary a scenarios run prints beside an output file says whether the run had its solver | `6cab4e8` |
| 4g | `standings digest`: the digest of an input as an output names it; the summary names it too | `1c3ca2f` |
| 4h | The clinch output and the re-proof output name the input they were made from | `8dab0d2` |
| 4 (site) | The site's side of the switch | `1d7f2f7` |
| | The release workflow's gate step, sized for a hosted runner | `051cc93` |
| | Decision 12: a list keeps and shows its first 25 ways and counts the rest | `ffd3fa5` |

Each unit was reviewed by Codex before it was committed: step 1 in four rounds, step 2 in four, step 3 in three, the engine units of step 4 in eight rounds (4f to 4h with the site's), the site in five.

### 22.2 Step 1: fair turns

Every list is a task that takes turns at the run's workers, and so are the statuses of every team. A task computes only while it holds a worker; once it has held one for 250 ms it gives it up to the waiting task that has had the least. It can do so before every question, between the turns of a question and the solves of a turn, every 64 nodes of a search, and in the loops that merge and check a list's ways. A list waits for the lists of its team it borrows from until each has ended or has become a long one, by a count of its own work, so what a list starts from is the same in every run. A helper belongs to a worker, so a run starts no more helpers than it has workers.

Side by side on one machine, all 39 weeks at 240 s and 4 workers: the commit before (`9a3ac98`) 3,905 s, 4,872 lists equal to the reference and 23 not complete; step 1 3,870 s, 4,874 equal and 18 not complete. 4,877 lists are complete in both, with the same ways. Five lists are finished only after step 1 (the top-seed eliminations of MIA 2020 wk 13, BUF 2020 wk 16, TB 2023 wk 15 and JAX 2023 wk 16, and DET 2024 wk 13, playoffs, clinch); none is lost.

Differences from the plan:

1. *Not "exactly `workers` threads".* A thread for each list and each team, of which `workers` compute at any moment. A list's state lives on its thread's stack, and making that resumable by hand would have meant rewriting phases 1 and 2 as state machines for the same behaviour. What the sentence was after is met: `workers` threads compute and a run starts at most `workers` helpers.
2. *A slice of time, not "every 32 questions".* A question costs from a third of a millisecond to minutes. The clock decides which task computes when and nothing else.
3. *A list waits for a lender that is not long, where 6.4 says it never waits.* Never waiting makes what a list starts from a matter of timing, and the repeat-run check compares bytes. Borrowing changes no list; over the 39 weeks it matters for two (DAL 2021 wk 16 and LAR 2024 wk 17, playoffs, clinch: under a second with the division list's ways, 102 s and 76 s without).
4. *The measure of a long list* took three attempts, each run on all 39 weeks; the first two were mine and wrong (by count, a 0.6 s list was long and a 104 s list was not; by the steps of every search alike, a quick lender was long after a second). In the tree: the solver's effort, the nodes of the search in turns at 100,000 to the unit, and every step of any search at 2,000,000 to the unit; a list is long at one unit. The weight of a step is tuned on these 39 weeks.
5. *"Controls its own destiny" is asked with the cheap searches alone*: one round of turns took 39 s on IND 2024 wk 12. The same five such questions are open on the 39 weeks as before.
6. *No second kept back before the stop*: Codex showed that it made a larger budget finish fewer lists.

### 22.3 Step 2: the command line

A command takes the flags it has: an unknown flag, a flag twice and a flag without its value are errors of the input. `scenarios` and `clinch` work until they are done unless `--total-ms` gives a stop, counted from where the command began; `--uncapped` is gone. A panic in the work on one list or one team's statuses is caught there and is that list's or team's fault, with the place of the panic; the helper of the task that panicked is not handed on. A run that fails writes one JSON error on stderr and nothing else, with the engine's notices inside it (that it found no solver, and why); a run that ends well writes them in lines of their own.

The long-run wrapper of the site did not change in this commit, as the plan had it: the committed wrapper called the TypeScript engine, which needs `--uncapped`. It changed with the site.

### 22.4 Step 3: the digest

`input_digest` is SHA-256 over every field the engine reads of an input, written so that no two inputs give the same bytes; it is written out in the engine crate (no new dependency) and tested on the standard's examples and against two encoders written apart from it. An output carries the digest of its input. The carry refuses an output without one and an output that was not made from the input it comes with: Codex's pair of round 2 (17.2) is the gate case, built from `wildcard-three-clubs-sweep-open-decider` with one earlier result reversed. The gate itself holds a saved output against the season it checks. And an earlier source that cannot be read (its entry, its input or its output) is one source not used, not a run refused.

### 22.5 Step 4, the engine's side

- **`gate resume`** is the exit check "a run stopped at a deadline and continued gives the same list output". Each week is run with a stop, then again from that run's output as the site hands a run over, and the second run is held against the stopped one (a finished list is written the same; every way of an unfinished list is still inside that list; the lists are the week's, each once) and against a run that was never stopped. A list counts as having gone on only when the run says it started the list from earlier ways, finished it, and wrote it as the whole run did; a command that has no such list fails.
- **The re-proof** returns every game that was open with its result, after the completion has gone through the seeding code; a completion that fails that is a fault of the search and leaves the claim undecided. A claim that the team controls its destiny is asked with the team's wins taken into its conditions. A result says whether its claim had the time for its search, so the site can ask again about one it did not get to.
- **`standings identity`** says the engine's version, its two methods and the version of its solver, or that it has none. The helper script and the one OR-tools version it accepts are built into the binary, so the binary's hash and this answer are everything an output depends on beside its input. The carry refuses an output made with the solver in a run without one and the other way round, and an output that says it had no solver and has ways that rest on one.
- **A helper** reads its requests on a thread of their own and ends the moment its input stream ends, which is how the engine stops it and what happens when the engine is gone. It is held as a whole from launch (a process group; on Windows a job, which the system ends with the engine), so a launcher or a wrapper in between does not matter. Its error stream is read by the engine and goes into the reason or a notice. A solve is waited for only so long, counted from before its request is sent and with any helper that has to be started on the way: at the run's stop the solve is cut short, otherwise it is a fault. What an attempt without an answer could have used of its effort is counted.
- **What the site's review asked of the engine** (4f to 4h): the summary of a run whose output goes to a file says whether the run had its solver and names the digest of its input, since the site keeps a long run's output without reading it; `standings digest` gives the digest of an input, so that whoever holds an input can hold an output against it; and the clinch output and the re-proof output name their input as the scenarios output does.
- **The command compiles for Linux.** It did not: a declaration in the code that silences C-level output, from the HiGHS days, is one the current compiler refuses for that target. I found it by type-checking the workspace for Linux on this machine (`cargo check --target x86_64-unknown-linux-gnu`, a target I added to the toolchain for it). Nothing here has run on Linux; the CI workflow will be the first run.

### 22.6 Step 4, the site

The site's side was written from the committed files. The uncommitted changes that were in the working tree (the at-least display and a first switch of engines) were set aside first; a copy is in `storage/app/private/plan-review/site-working-tree-2026-12-08/`.

**The engine as the site calls it.** Standings, statuses, scenarios, the re-proof, `identity` and `digest` are the native binary (`packages/cli/dist/standings`), with the Python for its solver named in `STANDINGS_PYTHON`, a number of workers (`SNAPSHOT_ENGINE_WORKERS`, 2), and a stop a little before the wrapper's own. The build that outputs are kept under is the binary's hash together with its `identity`, so it says whether the engine has its solver. `packages/cli/build.mjs` builds the binary, or on the server checks the one the deploy downloaded against the tree it deploys.

**Pending until proven (6.7).** A status, a "controls its own destiny" and a way of a list that rest on the solver are stored and not shown: pages and the scenarios run read `shownStatus`, `shownControlsDestiny`, `shownAlternatives` and `shownComplete`, never the columns. A pending clinch or elimination counts as alive, so its lists are computed. The re-proof asks the search about each such status, each destiny claim with its own question, and each way a list has to prove (the kept ways, not the written ones). Confirmed: shown. Undecided after its search: it stays pending. No time for its search in this run: the next run asks again. Contradicted: never shown; the completion is kept with the row, in a row of its own (`clinch_contradictions`) and, for the first twenty of a snapshot, in its diagnostics; and no output kept for the season so far is handed to a later run (a counter on the season, raised in the same transaction; an output is handed on only while the counter is what it was when the output's run began).

**What the site holds a reply against before it writes anything.** Codex's five rounds were about this, and each of these was a way to put something false on a page:

- *the build*: a run that says of itself that it had no solver where the build has one, or the other way round, is not used (statuses, lists, the long run);
- *the input*: every output names the digest of the input it was made from, and the site asks the engine for the digest of the snapshot's stored input and refuses a reply that names another (statuses, lists, the long run, proofs);
- *what was asked*: the lists a run has to write are worked out from the stored input, the statuses that went to the engine and the targets the clinch run named, and from nothing the engine answers. A list that is not there is written without a way and not complete, so a page says it was not worked out, not that nothing can happen. An output with no week while games are to play, or with a game that is not to play, is refused;
- *itself*: a condition worded otherwise than its results, two conditions on one game, two lists for one claim, proof fields that say in one place that a way rests on the solver and in another that it does not, a stopped list whose ways to prove are not its flagged ways, are all refused, the whole output with them;
- *the claims*: the re-proof's replies have to be as many as the claims, in order, each naming its claim; only a searched, fault-free reply is an answer; a contradiction comes with one result for each game still to play, inside the claim's conditions, and with the team winning out where the claim is about its destiny. No answer of a reply that fails any of this is applied.

One limit, which Codex accepted: for a complete list the site does not check that the flagged ways follow from the ways to prove. That is the engine's cover test, which the engine runs on every list it writes and reads.

**Outputs kept for later runs.** Each is written to a path of its own and is the snapshot's only once its lists are written, so a refused run leaves the snapshot with the output it had. A copy between snapshots has no output of its own.

**Deploy and CI.** `docs/deploy/forge.md` has the Python environment, `STANDINGS_PYTHON`, the token and the deploy script that downloads the engine's release for the commit it deploys. `.github/workflows/standings-cli.yml` builds the binary on a push that changes `crates/`, runs the engine's tests and a part of the gate, and publishes the release. The part of the gate is not the quick tier, which took 89 minutes with two jobs on this machine and would take a hosted runner hours: it is the row test on the 16 quick weeks and, with learned rows, on the stored small seasons, with 20 samples a list where the tier takes 200 and 120, and the statuses and lists of the quick weeks against the expected ones with the checker and the region test (11 minutes here: 92,168 and 27,720 completions, none excluded; 1,822 lists equal). `gate quick` and `gate full` stay a developer's run before a push. Neither has run: the first push will be the first time the engine is built and run on Linux.

Three migrations: the proof columns on the two clinch tables, the counter on `seasons`, and `clinch_contradictions`.

**Decision 12** (the owner, 2026-12-09: cap the lists). A list keeps and shows its first 25 ways (`snapshots.scenarios.ways`) and the page says how many more there are. The cap is applied when a list's row is written, not only on the page: pages build their data on every request and a row is copied to every snapshot in which only the odds moved, so a list of thousands of ways would be stored and decoded again and again. Every way is still read and checked at the write, and all of them stay in the engine's output beside the input. The first ways are the engine's first (the fewest conditions first), with the ways a search proved before those that rest on the solver; a list that is pending counts only proved ways among its "more". A row that was stored whole is shown by the same rule. What the numbers were, over the 39 weeks at 240 s: 922 lists with a way, median 2 ways, 86 with more than 10, 56 with more than 25, 27 with more than 100, 5 with more than 1,000; the largest finished at 240 s has 4,909 ways (KC 2020 wk 16, top seed, clinch) and the largest known 47,243 (a long run); the ways of one week came to 5.9 MB as page data (2020 wk 16). Codex reviewed it in two rounds; 162 site tests pass.

### 22.7 Exit checks

| Check | Result |
|---|---|
| Gate, 39 weeks at 240 s and 4 workers, on the build of 4a to 4e | 4,874 lists equal to the reference, 18 not complete, no mismatch, false way or suspect; 1,969,774 results of sampled regions and 6,469,497 on the small seasons, all possible |
| Repeat run, one worker against four | 4,877 lists complete in both, the same bytes; no difference |
| A run stopped and gone on from (`gate resume`, stop at 10 s) | the stop found 59 lists unfinished, 57 of them with ways; 40 went on from those ways and were finished as the whole run finished them; 4,882 lists complete in both runs and the same; no difference |
| Engine tests on the committed tree | 66 pass, 5 ignored (Windows); the workspace type-checks for Linux |
| Site tests | 160 pass, against the binary built from the committed tree by `packages/cli/build.mjs` |
| A 240 s whole-week run leaves unfinished only lists that are long in their own right | 18 lists were left unfinished; each was run again with its team alone (every other team's statuses handed in as settled), 240 s and 4 workers: none of the 18 finished. All are long in their own right |
| The gate's quick tier on the build of all eight units | passed: 921,608 and 1,269,000 row-test completions, none excluded; 220,716 questions, none wrong; 1,822 lists equal to the reference, the same on a second run; 664,792 and 215,787 results of regions, all possible. 89 minutes with two jobs and two workers |

The gate ran with the site's tests on the same machine for part of the time, which costs a run time and nothing else: the counts of lists not complete are the same as in the quiet run of step 3. Units 4f to 4h add a command and fields to outputs and change nothing a run computes; they were not in the build of the 39-week gate and have the engine's tests and the quick tier.

### 22.8 What the reviews found

Codex read every unit and ran it. The engine units of step 4 took eight rounds, almost all of them on the life of a helper: a deadline that did not cover the sending of a request or a helper's start, effort not counted on every way out, an unbounded error stream, a helper's children outliving it, and on Windows a helper that could exist outside its job (closed by putting the engine itself into a job before its first helper; the process-creation attribute Codex named is not in the stable standard library).

The site took five rounds, and in each Codex made the site show something false by answering for the engine: a fault shown as "nothing can happen"; a contradicted output still carried behind two copies; a refused refresh that replaced a good output; swapped replies of the re-proof confirming another team's status; proof fields that published a pending way; a run without its solver reused under a build with one; then a stopped list whose way to prove was not the way shown, a confirmation that came with a fault, a missing status or target hiding a missing list, fields of the reply standing in for the site's own; then a correct reply for another input, a confirmation with a counterexample attached, a game twice in one way; then the same for the statuses and the proofs. Round 5 had no finding. What these have in common is in 22.6: the site took the engine's word where it could have checked it.

### 22.9 Open, and for the owner

1. **Nothing is pushed.** `main` is 69 commits ahead. The owner said on 2026-12-09 that the server is a password-protected test site that only he visits, that nothing with scenarios was ever deployed (the remote `main` is the wireframe commit of 2026-11-20), and that it is fine to prove the engine there and fix forward. The push was tried and refused by GitHub (403: the stored credential reads the repository and cannot write to it), so the owner pushes. A push deploys the site from `main` and starts the release workflow. Before the first push the server needs `python3-venv`, the environment at `/home/forge/standings-venv` with the pinned OR-tools, `STANDINGS_PYTHON`, and a `GITHUB_TOKEN` for the deploy script (`docs/deploy/forge.md`). A deploy fails, before anything is activated, until the release for its `crates/` exists.
2. **Never run:** the deploy script, the workflow, and the engine on Linux at all. Memory on the 2 GB server with two workers and their helpers is not measured.
3. **Decision 12** is settled and built (22.6).
4. **Rows of the old engine** exist only in the database of the development machine: the server has never had a status pipeline or a scenario. There, a status or list that the TypeScript engine marked as resting on the solver and that has no confirmed re-proof shows as alive, or without those ways, until a snapshot is computed by the new engine.
5. **The re-proof's budget** is as it was: 30 s a claim and 240 s a run of the job; a claim the run did not get to is asked again, an undecided one stays pending (decision 11).
6. **A flaky helper start now costs a run.** A run that says it had no solver where the build has one is not used; the job tries once more after a minute. Before, such a run was used.
7. **Something I saw and did not change:** a scenarios run looks for an earlier output among the season's latest five finished snapshots, and a snapshot that copied its lists (only the odds moved) has no output of its own. After five such snapshots in a row a run starts from the week's long run only, or from nothing. That was so before this phase.
8. The decision log in `docs/plan` is not updated.
9. The Rust toolchain on this machine has one more target (`x86_64-unknown-linux-gnu`), added for the type-check.


## 23. Phase 4: the deletion pass (2026-12-11 to 13)

The owner said on 2026-12-11 to do the re-proof unit and then phase 4. The four steps are done: six units, each reviewed by Codex and committed on `main` after its checks. The full tier of the gate then failed on the trimmed model: a correction row was wrong on real weeks. A seventh unit corrects that row and two more that Codex found while reviewing it (23.5), and the full tier passed on it on 2026-12-13 (23.8). The owner pushed all of it on 2026-12-18 (23.9).

**The re-proof unit** (`454ff10`, on the site's side, before the phase; six review rounds). On production's week 14 the long run finished two lists that rest on the solver, and the re-proof's 30 seconds a way confirmed 9 of their 56 kept ways, so both lists stayed pending. Two changes, both approved by the owner: a claim the 30-second search leaves undecided gets one long search on the long worker, and a way that rests on the solver is shown once the search has confirmed a kept way with its conditions, while the list stays marked as not complete. Measured on that input: 54 of the 56 are confirmed within about twelve minutes each, and one way of each list is undecided after six hours. The unit has one migration and needs nothing new on the server.

**What this phase delivers, and what it does not.** The engine is smaller and has one solver system: the map of a list no longer needs a second solver, and every shortcut and optional row family that is left was measured and kept because it pays. Lists come out the same. The phase was not meant to make lists faster, and on the two benchmark sets it does anyway (below). It does not make the lists that take an hour short: that is phase 5.

### 23.1 Commits

| Step | What | Commit |
|---|---|---|
| 1 | The all-ties reading is out of the status-first search; two parameters of the points bound that every caller passed the same; two helpers nothing called; `highs_cegar.rs` is `question_model.rs` and its type `QuestionModel` | `f266f7a` |
| 4 | The old benchmark test file is `tests/oracle.rs` (the brute-force oracle on random seasons, unchanged) and `tests/history.rs` (four tests, below); a flag of the witness search that was always off; a dependency nothing used | `0b6c287` |
| 3 | The map of a list is `map.rs`; the pumpkin solver is gone | `b65ef8e` |
| 2 | What does not pay, first part: the witness search, the solver hints, the polisher, and the rows after the conference record between divisions with all the strength-of-victory machinery | `fb276fe` |
| 2 | Second part: the optional rows of the two clinch questions for the top seed and the playoffs | `05cb01d` |
| 2 | Third part: two pieces that changed no list's work | `aaaf7b9` |
| after the full tier | Three correction rows get the premise each of them lacked; three small seasons that fail without it | `6071840` |

Codex reviewed every unit before it was committed: step 1 in one round, step 4 in two, the map in three, the parts of step 2 in two, one and one, and the unit after the full tier in three. In the six units of the steps it found no change to what the engine computes where none was meant, and no wrong row in the trimmed model; neither it nor I looked at what the correction rows do once the model proposes other candidates, which is where the fault was (23.5).

### 23.2 Step 2: how each shortcut was measured

A copy of the engine outside the repo got a switch for each shortcut and each optional row family, 35 in all, read from the environment. The benchmark is 80 team-weeks of 2020 to 2022, weeks the engine was never tuned on: every team of those 20 weeks whose six lists together took between 0.3 and 100 seconds and all finished, and the four longest that finished. A second set of 71 team-weeks of 2023 to 2026 was made the same way. Each team-week runs alone on one worker with no stop that matters (600 s). For every list the run says its time, its questions, the nodes of its searches, the solver's effort (CP-SAT's deterministic time, which does not depend on the load of the machine), and its ways. The baseline was run twice: the work counts are identical and the time differs by 3%. The switches of the solver's model were run on the team-weeks that use the solver (29 of the 80, 26 of the 71).

No switch produced a fault or a list with another number of ways. That is all this benchmark can see: times, work, and how many ways a list has. It cannot see a correction row that is wrong, and the trimmed model had one (23.5). One switch could not be thrown as first written: the correction rows read columns that the top-seed rows define, and a list without those rows panicked in the correction code. It was measured with that part of the corrections off too.

**The solver's model**, each switched off alone, 2020 to 2022 (156 lists, 781 s; time and work as a share of the baseline):

| Switched off | Time | Solver effort | Search nodes | Lists slower / faster by a quarter | Lists that no longer finish | |
|---|---|---|---|---|---|---|
| Every optional row (the lean model) | 2.69 | 1.80 | 7.43 | 12 / 1 | 8 | |
| The general correction rows (exact assignments only) | 2.92 | 2.77 | 13.25 | 8 / 0 | 7 | stays |
| The top-seed rows against the leader of another division | 2.95 | 2.30 | 7.33 | 12 / 0 | 7 | stays |
| The playoff rows against the leader of another division | 0.99 | 1.03 | 1.25 | 1 / 0 | 1 | stays |
| The order of a division's leaders | 1.32 | 1.41 | 2.06 | 6 / 7 | 0 | stays |
| The rows after the conference record, with strength of victory (the "reduced" model) | 1.02 | 0.99 | 0.99 | 2 / 1 | 0 | gone |
| The exact strength-of-victory rows alone | 1.07 | 1.00 | 1.00 | 1 / 0 | 0 | gone |
| The deferred and eager strength-of-victory rows alone | 0.94 | 1.00 | 1.00 | 0 / 0 | 0 | gone |
| The local strength-of-victory rows alone | 0.94 | 1.00 | 1.00 | 0 / 0 | 0 | gone |
| The polisher | 0.93 | 0.92 | 0.68 | 1 / 2 | 0 | gone |
| The solver hints (the "objective") | 0.77 | 0.59 | 0.46 | 1 / 5 | 0 | gone |
| Top seed, clinch: the conference-record row | 0.97 | 1.00 | 1.00 | 0 / 0 | 0 | gone |
| Playoffs, clinch: the leader of another division | 0.84 | 0.61 | 0.64 | 0 / 1 | 0 | gone |
| Playoffs, clinch: the order of the team's division | 0.76 | 0.46 | 0.48 | 0 / 1 | 0 | gone |
| Playoffs, clinch: the pairs with a club of another division | 0.91 | 0.64 | 0.52 | 0 / 1 | 0 | gone |
| The division head-to-head rows for three or more clubs | 0.99 | 1.02 | 1.04 | 2 / 0 | 0 | stays (below) |
| The two-club chains | 0.91 | 0.65 | 0.51 | 2 / 2 | 0 | stays (below) |

Where the work counts read 1.00 the switch changed nothing the engine did on these lists, and the time is the noise of the machine. The three playoff-clinch groups act on one list of this set (DAL 2022 wk 15, 174 s), which is faster without each of them.

**In combination**, because one switch at a time does not say what the rest does once the others are gone. Each line adds to the one before; time and solver effort against a baseline under the same load:

| Switched off together | 2020 to 2022 | 2023 to 2026 |
|---|---|---|
| The reduced model, the hints, the polisher | 0.77, 0.60 | 1.00, 0.92 |
| and the four clinch groups | 0.77, 0.59 | 0.88, 0.81 |
| and the division head-to-head rows | 0.78, 0.60 | 1.10, 1.31 |
| and the two-club chains | 0.82, 0.73 | 1.60, 2.47 |

Alone on 2023 to 2026: the chains 1.19 (effort 1.18, nodes 1.76), the head-to-head rows 1.19 (1.34, 1.63), the reduced model 0.98, the hints 1.00, the polisher 1.02.

So the two-club chains stay: in the model as it now is they shorten both sets. The division head-to-head rows stay too, and that is against the letter of the rule in phase 4 step 2: on the weeks the engine was not tuned on they have no measurable effect (0.99 alone, 1% in combination), and on the weeks of 2023 to 2026 the lists are 19% slower without them. They are 45 lines. The owner can have them out.

**The cheap searches and the lists**, each switched off alone, all 80 team-weeks of 2020 to 2022 (404 lists, 1,275 s):

| Switched off | Time | Lists slower / faster by a quarter | | |
|---|---|---|---|---|
| The exact search of the cheap stage | 1.19 | 33 / 5 | nodes 1.42 | stays |
| The sitting-out of a cheap search that has stopped answering | 1.43 | 35 / 0 | | stays |
| The status-first search of the cheap stage | 1.04 | 8 / 5 | 0.98 on 2023 to 2026 | stays |
| The same search a second time without its conditional mode | 1.04 | 0 / 0 | work identical on both sets | gone |
| The witness search | 0.98 | 3 / 6 | | gone |
| The points bound | 1.03 | 6 / 2 | a few lines at its call | stays |
| The widening by the points bound | 1.06 | 2 / 1 | | stays |
| The counterexample of the points bound | 1.03 | 1 / 1 | | stays |
| The test of a whole way with the later games of a saved completion | 1.15 | 9 / 2 | | stays |
| A counterexample with the later games of a saved completion | 1.10 | 10 / 4 | | stays |
| A saved completion moved to other results | 1.23 | 15 / 5 | questions 1.17 | stays |
| The relaxing of a completion before its region is grown | 1.06 * | 15 / 4 | single lists 4 to 11 times slower | stays |
| The test before a widening question | 1.05 * | 15 / 2 | questions 1.74 | stays |
| The test of a whole way after a completion whose region was known | 1.05 * | 0 / 0 | work identical on both sets | gone |
| The weights of the games (all equal) | 1.00 * | 10 / 6 | solver effort 1.21 | stays |
| Two-result widening | 1.01 * | 1 / 3 | | phase 5 |

\* measured while the gate ran on the same machine, where the baseline itself is 9% slower; the work counts and the lists that moved are what to read.

**Before and after**, the engine as the phase began against the engine as it ends, with the new map and the corrected rows of 23.5, run one after the other on the same night:

| | Lists | Before | After | Time | Solver effort | Slower / faster by a quarter | No longer finish |
|---|---|---|---|---|---|---|---|
| 2020 to 2022 | 404 | 1,461 s | 1,218 s | 0.83 | 0.61 | 5 / 17 | 0 |
| 2023 to 2026 | 344 | 1,325 s | 1,138 s | 0.86 | 0.74 | 2 / 8 | 0 |

### 23.3 Step 3: the map

A list keeps a map of which results of the week nothing it knows covers yet, and reads its next question from it. It was a pumpkin solver. On the two largest lists of the benchmark (BUF and KC 2020 wk 16, 10 to 14 thousand blocked ways) the map took 11 s of 124 s and 6.5 s of 167 s; on every other list under half a second.

What seven real lists asked of their map was recorded and replayed against three structures, with a digest of the answers that all three agree on:

| List | Blocked ways | Requests | pumpkin | Packed ways, cut afresh each time | Bitmap of the week's results |
|---|---|---|---|---|---|
| BUF 2020 wk 16 top seed, eliminate | 13,583 | 13,584 bottom-up | 9.2 s, 37 MB | 3.4 s, 6 MB | 41.8 s, 20 MB |
| KC 2020 wk 16 top seed, clinch | 10,293 | 10,294 bottom-up | 6.5 s, 24 MB | 3.4 s, 6 MB | 46.4 s, 19 MB |
| JAX 2023 wk 16 top seed, eliminate | 4,845 | 4,846 bottom-up | 1.3 s, 14 MB | 0.7 s, 5 MB | 43.2 s, 27 MB |
| GB 2025 wk 16 top seed, eliminate | 3,837 | 3,838 bottom-up | 1.3 s, 14 MB | 0.1 s, 5 MB | 42.8 s, 27 MB |
| KC 2025 wk 15 playoffs, eliminate | 2,140 | 5,349 top-down | 0.19 s, 7 MB | 0.007 s, 5 MB | 0.003 s, 16 MB |
| ARI 2025 wk 12 top seed, eliminate | 671 | 1,970 top-down | 0.04 s | 0.001 s | under 0.001 s |
| ATL 2025 wk 12 top seed, eliminate | 552 | 1,498 top-down | 0.03 s | 0.001 s | 0.001 s |

The replay misled once. Packed ways with a fresh cut for every request (Gemini's proposal) were faster than pumpkin on the requests pumpkin's order had produced, and forty times slower in the engine: 226 s of map time on BUF against 11 s. In the bottom-up order the list blocks what it was just given and asks again, so a search that starts afresh goes through everything it found blocked before, and its own order of points is the worst case for it. With the search kept between requests (the parts of the week not known to be blocked, each with the number of ways it has been held against) the same requests take 0.09 s against pumpkin's 5.8 s. The bitmap (Codex's proposal) is fast top-down and slow bottom-up in the form I wrote, and takes more memory than the packed ways; it was not taken further.

What is built: `map.rs`, 233 lines and its tests. A way is packed into one word, three bits a game, so a week has at most 42 games; a week of more is refused as an error of the input (the old map had no limit; Codex's 22-game week is a test). A request looks at the stop of the list every 65,536 ways it has held parts against, and a request cut by the stop is no answer. Exhaustion is exact: the map knows when nothing is open without being asked for a point. Cargo.lock goes from 83 packages to 25.

End to end, against a baseline under the same load: 2020 to 2022 0.95 (no list slower by a quarter, 4 faster; BUF 124 s to 83 s, KC 167 s to 128 s); 2023 to 2026 1.11, of which one list is most (DET 2024 wk 13 playoffs, clinch: 177 s to 242 s, with twelve more questions, two of them hard). The map gives other points than pumpkin gave, so a list asks other questions on its way to the same ways; that moves single lists both ways and is not a cost of the structure.

### 23.4 Step 4: the old test file

`tests/spike_benchmark.rs` had six tests, five of them ignored since phase 1 because they assert run times, trimmed lists and at-least ways. The one active test, the brute-force oracle on 19 random seasons, is `tests/oracle.rs` byte for byte. Codex went through the five others for anything that is neither a run time nor covered by the gate. Four checks were kept, as `tests/history.rs` (19 s):

- Six seasons replayed week by week: with every later game taken back, each clinched or eliminated status has to agree with how the season ended (more than 900 statuses; a cancelled game stays cancelled, which the old test got wrong).
- The lists of the last week of 2024 for Denver and Baltimore against the scenarios the league published, by game and result.
- A list in the middle of a week: 2025 week 13 with thirteen games given a result by hand, where the Jets are out exactly when Kansas City wins. The gate's weeks all start with every game open.
- The five lists an earlier engine got wrong: after the results that refuted each, the club is still alive.

Each of the four fails when its expectation is broken on purpose. Not kept: the assertions that named lists finish (a run without a stop ends complete or in a fault, and what finishes inside a time the gate's weeks report), and a snapshot of 2026 week 13 that was never in the repo.

### 23.5 What the full tier found

The quick tier passed on `aaaf7b9`. The full tier, ten hours, exited 1:

| Stage | Result |
|---|---|
| Row test with learned rows, 39 weeks | 52 real counterexamples excluded in 2,246,416 samples, on 15 of the weeks: all on top-seed elimination lists, all by the list's model |
| Row test with learned rows, 2,012 small seasons | clean (31.6 million samples) |
| Question check, small seasons | clean (5.27 million questions) |
| Question check, 39 weeks | 1 wrong of 67,392: LAR 2021 wk 17 top seed, where the solver alone answered impossible |
| Weeks | 2025 wk 12: the engine withdrew two lists with its own fault "a way that rests on the solver has a counterexample" (WSH and NO, top seed eliminate). No list that was written has a false way. |
| Repeat run | differs by those two lists |
| Region test | clean |

**The fault this phase made.** When the seeding code refuses a candidate, the model learns a row from the trace of the tie. A top-seed question has a short form of that row, which leaves out the divisions whose leader dropped out of the tie at the conference record. It also left out that the clubs that went on from there were level on the conference record. BUF 2020 wk 13: BUF, KC and CLE level, CLE out on the conference record, KC then ahead of BUF on their game. The row said BUF loses the seed whenever KC is level with it and leads its division, which is false where BUF is ahead of KC on the conference record. The row has been like this since before the rebuild. Until `fb276fe` the rows after the conference record kept such candidates out of the model, so it never learned from one. I removed those rows because they did not pay in time; what was left, the former "reduced" rows with general corrections, is a combination the row test had never run (its `reduced` entry had exact corrections only). By checkout: `b65ef8e` is clean on BUF of that week, `fb276fe` has 8 excluded.

Three commits passed their gate with it because the quick tier runs the row test on real weeks without learned rows, and with learned rows only on small seasons, none of which had three division leaders level. The benchmark of 23.2 sees times and counts of ways.

**Two more, older than the phase.** Codex reviewed the correction and built seasons against the code around it. Two rows of the playoff question were wrong, in the list's model and in the lean model of the second proof, on `b65ef8e` as well, so the engine on the site has them:

- A tie for a wild card in which nobody is swept: the row left out that the team itself is not swept there. That is right for a division title or the top seed, where being swept ends it. Swept out of the tie for one wild card, the team is still in the race for the next, against another field.
- A club of the team's own division that is below the team: the row only said it is not level with the team. Above the team it takes the division from the club that had beaten the team to it; that club joins the wild-card race, and in that field the team can get a place.

Neither shows on the 39 weeks (2.2 million samples). Codex found them with seasons of ten and eleven clubs.

**The unit** (`6071840`, three review rounds): each of the three rows gets its premise, 41 lines in `question_model.rs`, and each has a stored season that fails without it at the settings of the gate's test: `top-seed-tie-ahead-at-the-conference-record`, `wildcard-swept-before-the-last-place` and `wildcard-after-another-club-takes-the-division` (the last two are Codex's). Codex then went through the other shortcuts of the correction code for a playoff question (a club pruned in a two-club division tie, a rival above the team in a clinch question, the last place with its skipped division steps, the reduced premises of a last step) and could not break one: 15 more seasons of its own, 8,001 counterexamples, none excluded.

With the unit: the learned row test on the 39 weeks and the 15 stored seasons, 2,590,216 samples, none excluded; LAR 2021 wk 17 without a wrong answer; 2025 wk 12 without a fault or a mismatch; and the full tier, which passed (23.8).

**The measurements again.** With the three corrected rows the engine does the same work on the benchmark as without them (solver effort 1.01, search nodes 1.02, questions 1.00 against the build before the correction), finishes the same lists with the same numbers of ways, and reports no fault. So the measurements of 23.2 that were taken with the trimmed rows stand within a few percent. The table at the end of 23.2 is the corrected engine against the engine as the phase began, run one after the other on 2026-12-13. The machine was 15% to 18% slower that night than when the table was first taken (the baseline alone: 1,275 s then, 1,461 s now, with identical work), so its seconds are higher; the first version, with the wrong row in the model, read 0.81 and 0.89.

**What I take from it.** Removing a row of the model is not only loosening it: the model then proposes candidates it never proposed, and the correction rows learned from them are code that had not run. After a change to the model's rows or its corrections, the learned row test on the real weeks runs before the commit (25 minutes with 20 jobs). Since `b984b67` the quick tier runs it on its sixteen weeks (23.9).

### 23.6 Where this differs from the plan

1. *HiGHS.* Step 1 names it; phase 1 had removed it from the engine already. The `highs` package of the TypeScript reference engine stays with that engine.
2. *The order.* Steps 1, 4, 3, 2: the measurements of step 2 ran for hours, and the test file and the map did not wait for them.
3. *The map is neither proposal as made.* Packed ways, with a search that is kept; a limit of 42 games in a week.
4. *The rule of step 2 was applied to the model as it will be, not only one family at a time.* One at a time the two-club chains do not pay on the untuned weeks; in the model without the other removals they do.
5. *The division head-to-head rows stay against the letter of the rule* (23.2).
6. *More went than the plan listed:* the witness search (913 lines), the solver hints with their part of the helper's protocol, and the optional rows of the two clinch questions. The question model went from 3,928 lines to 2,133.
7. *One more stored season*, `wildcard-tie-of-a-winless-club-after-a-loss`: with the strength-of-victory rows gone, the wild-card rows are written for every rival a team with one game left can end level with; before, a team that had beaten nobody had its rivals looked at for its win only.
8. *The second proof's third prover* was "the reduced model with exact corrections". The list's model is that reduced model now, so the third prover is the list's rows with exact corrections only (`Proof::ExactSolver`).

### 23.7 Lines

| | Before the phase | After | The plan's estimate |
|---|---|---|---|
| The engine crate (`standings-clinch/src`) | 20,483 | 17,937 | about 15,000 |
| Its question model | 3,928 | 2,133 | at most 3,800 |
| Its listing (`scenarios.rs`) | 5,264 | 5,136 | 3,500 |
| Its solver side (`model.rs`, `cpsat.rs`, the helper) | 1,624 | 1,576 | 400 |
| All crates with tests and the gate | 30,933 | 27,704 | |
| Packages in `Cargo.lock` | 83 | 25 | |

The engine crate is about 2,900 lines over the estimate. Three things account for it. Phases 2 and 3 added what the plan's inventory did not have: the turns of lists at the workers, the full-set check, the digest of an input, the map (about 1,560 lines). The solver side is a helper process with its life cycle and not an in-process binding (about 1,200 lines more than estimated). And the list-level shortcuts that the plan expected to go were measured and pay: moving and relaxing saved completions is about 1,600 lines of `scenarios.rs`, and without them the benchmark is 6% to 23% slower with single lists several times slower.

### 23.8 Exit checks

| Check | Result |
|---|---|
| Engine tests | 78 pass, none ignored (66 and 5 ignored before the phase) |
| Site tests against the binary of the final tree | 225 pass (5,597 assertions), on the binary of `6071840` |
| Quick tier of the gate on `f266f7a` (step 1) | passed, with the counts of every earlier run |
| Quick tier on `b65ef8e` (steps 4 and 3) | passed: the same row-test counts; 1,822 lists equal to the reference and the same on a second run; no wrong region |
| Quick tier on `aaaf7b9` (all of step 2) | passed (58 minutes, 2026-12-12): the row test with 921,608 samples of real weeks and 1,278,720 of the small seasons (one season more than before), no row wrong; 222,336 questions, none answered wrong, no fault; 1,822 lists equal to the reference and the same on a second run; no wrong region |
| Full tier on `aaaf7b9` | failed (2026-12-12, ten hours): 23.5 |
| Learned row test on the 39 weeks and the stored seasons, on `6071840` | 2,590,216 samples, none excluded |
| Full tier on `6071840` | passed (2026-12-13, 00:53 to 10:42): the learned row test with 2,246,416 samples of the 39 weeks and 31,623,480 of the small seasons, none excluded; 5,270,580 questions of the small seasons and 67,392 of the weeks, none answered wrong, no fault; 4,900 lists of the weeks, 4,874 equal to the reference, no mismatch, no false way, and the same on a second run; 6,467,105 results in the regions of the small seasons and 1,972,430 in those of the weeks, none wrong. 18 lists are not complete in the engine at the tier's limit of 240 s, 12 of them not in the reference either; the first run had 16, and the two more are the lists of 2025 wk 12 it withdrew, which now run to the limit in both |
| Benchmark before and after | 23.2 and 23.5: no list lost, the same ways, no fault |

### 23.9 Open, and for the owner

1. **Pushed.** The owner pushed the eight commits on 2026-12-18 (UTC). The workflow built and published the release `standings-a108b54031f0b84d` in nine minutes, and the site runs it, so the two older wrong rows of 23.5 are out of the site's engine. The first deploy failed at the download of the release, because Forge deployed at the push, before the workflow had published; since `651d0c2` the workflow runs on every push and asks Forge to deploy as its last step, and Forge's own push to deploy is off (`docs/deploy/forge.md`).
2. **The quick tier runs the learned row test on its sixteen weeks** (`b984b67`, 2026-12-18, pushed the same day). Before, it ran the weeks' row test without learned rows, and the fault of 23.5 went through three commits. Measured on 2026-12-17 with two jobs: the learned test takes 3,202 s where the plain one takes 1,483 s. On those sixteen weeks the fault of 23.5 showed on four, with six samples in all (the failed run's log), so a part of the weeks could have missed it, and the owner said to take all sixteen. The changed tier passed on 2026-12-18 in 83 minutes (58 before): 921,608 samples of the weeks and 1,308,960 of the small seasons, none excluded; 227,376 questions, none answered wrong, no fault; 1,822 lists equal to the reference and the same on a second run; no wrong region. The workflow's own gate step is unchanged: the plain test at 20 samples a list.
3. **The division head-to-head rows** stay against the letter of the rule (23.2). The owner agreed on 2026-12-17.
4. **From the re-proof unit, settled on 2026-12-17.** The owner keeps what was built: a list with a completion on record against one of its ways shows none of its ways, and such a completion also withdraws the team's status. Codex's follow-up is built (`2952e42`, one review round, pushed on 2026-12-18): the completions on record for a snapshot are held against its statuses where the clinch job writes them, where they are copied, and where a snapshot copies completions with its lists. Codex named two more gaps: a search can record a completion on the old snapshot while a new one is being published from it, and the copy then lacks it until the copied claim is searched again; and a completion against "controls its own destiny" that arrives before the status row is not held against it. The owner decided on 2026-12-18 to leave both until scenarios are public: neither shows a claim a search has disproved, and each takes an engine fault together with a coincidence of timing. They are written down in D96 of the decision log.
5. **What the benchmark does not say.** It is team-weeks that finish within 100 seconds, and four longer ones. The lists that take an hour were not in it; phase 5 is about those, and the two-result widening rule, which this phase measured and left alone, belongs there.
6. **The decision log** (`docs/plan/99-decisions-open-questions.md`) has the rebuild since 2026-12-18: D90 to D98 (`765a77d`), with notes on D4, D44, D70, D73 and D86. On the owner's word of the same day this plan is in the repo too, as `docs/plan/91-scenario-engine-plan.md`: a copy of this text under a short heading, made again when this text changes.


## Appendix: where the evidence is

Everything is in a temporary folder and moves into the repo in phase 0 where it matters: `C:\Users\rpane\AppData\Local\Temp\claude\s\034544160203\scratchpad`.

- `prof\crates` and `prof\patches\p1..p26`: the prototype and its changes in order (p12 to p23 are the traces and changes of the evening of 2026-12-05; p24 to p26 are switches added to check the review, and change nothing unless set).
- `probe`: the checker (`waycheck`) and single-question tools.
- `v3`, `weeks`, `weeks2`, `weeks3`, `v6u`: prototype outputs for the 20 lists, the 19 and 20 weeks, the fair-turn rerun and the long unseen lists.
- `ts21`: the TypeScript reference for the three 2021 weeks. `v11` to `v21`, `v17b` to `v21b`: the evening's runs; `v18` holds the finished NE list, `v19b` the 20 lists with the three changes.
- `cpsat`: the helper, saved solver models and the solver comparisons.
- `cov`: which functions ran.
- Earlier gate data and TS lists: `...\1b0d45972c9bac78\73cfb5b1-f4b4-4ad7-8a2e-e72f41becc47\scratchpad\rustgate` and `...\C--Users-rpane-projects-playoffodds\73cfb5b1-f4b4-4ad7-8a2e-e72f41becc47\scratchpad\research2`.
- History of the three review rounds: Solo scratchpads 738, 739, 740.
- `rev9`: the checks of review round 1. The row test is `prof\app\src\bin\rowcheck.rs` (variants `rowcheck2` to `rowcheck6`); `rev9\fail-*.txt` holds the 3,214 excluded completions, `rev9\final` their replays with the fixes, `rev9\weekq` their replays as week questions, `rev9\wq2` the week-question comparison, `rev9\learned` the learned-rows run, `rev9\nyj_prime.py` the count of the Jets list.
- The reviews: Solo scratchpad 742 (Gemini) and `storage/app/private/plan-review/codex.md` in the repo folder, which git ignores (Codex).
- `rev10`: the checks of review round 2. `rev10\fix` holds the reviewers' small seasons, `rev10\out` the row-test runs on them, the repeat check and the counts of the full sets (`primes-weeks.tsv`, `primes-long.tsv`; tool `prof\app\src\bin\primecount.rs`), `rev10\reproof` the search-only re-proof of the solver-backed lists. Patch `prof\patches\p27` is the switch that narrows bounds.
- `phase1`: the patch series of phase 1 steps 4 and 5 (`route_*.py`, `delete_old.py`, the review fixes) and `regen2.sh`, which rebuilds a scratch checkout from them; the runs behind section 19 (`u10` every prover on every second proof, `u4g` the old path on CP-SAT, `u20` and `u20b` the two turn-balance rules, `u18`, `u21` and `u22` the full tier and the final 39 weeks); the scripts that read them (`measure_table.py`, `balance_compare.py`, `times_table.py`). Codex's review briefs and my replies for each unit are in `storage/app/private/plan-review/phase1-*.md` in the repo folder, which git ignores.
- The round-2 reviews: Solo scratchpad 743 (Gemini) and `storage/app/private/plan-review/codex-round2.md` (Codex). Their own files: `C:\Users\rpane\.gemini\antigravity-cli\brain\7906fae5-9b1c-4d06-80d4-db4d475f9b09\scratch\r2check` and `%TEMP%\playoffodds-codex-r2-pwccom3`.
- `phase2`: the patch scripts of phase 2 and `regen.sh`, which rebuilds a scratch checkout from them; the build of `7710255` with switches read from the environment (`s2a`) and the builds of the three units of section 21 as committed (`s2c`, `s2f`, `s3e`). The runs behind section 21: the three variants over the 39 weeks (`s2w-base`, `s2w-B`, `s2w-E`), the millisecond limits on and off (`s2w-E2`, `s2w-EC`), step 3 beside the second unit (`s2w-u2`, `s2w-s3`), the long lists alone (`s2l1`, `s2l2`, `s3l2`), the early weeks (`s2early`), the uncapped week (`u7710255`), the gate of each unit (`gate-unit1`, `gate-unit2`, `gate-step3`) and the repeat run (`repeat-step3`). The scripts that read them: `s2_table.py`, `s2_weeks_table.py`. Codex's review briefs and my replies for each unit are in `storage/app/private/plan-review/phase2-*.md` in the repo folder, which git ignores.
- `phase3`: the patch scripts of phase 3 (`p3s*.py`, `site_r*.py`) and `regen.sh`; the frozen builds whose gates section 22 reports (`s2a` step 2, `s3a` step 3, `s4a` units 4a to 4e, `s4h` all eight units); the runs: `..\phase2\gate-p3s3a` and `gate-p3s4a` (weeks, seasons, kept outputs), `repeat-s3a`, `repeat-s4a`, `resume-s4a`, `quick-s4h`, `own-s4h` (each unfinished list with its team alone; tool `own_right.py`), `ci-size` (the part of the gate the release workflow runs). The review notes and patches of every round are in `storage/app/private/plan-review/phase3-*` in the repo folder, which git ignores; the site changes that were set aside are in `storage/app/private/plan-review/site-working-tree-2026-12-08`.
- `phase4`: the copies of the engine with a switch for each shortcut (`bench` as the phase began, `bench2` with the new map, `bench3` and `bench4` after the removals; made by `bench_patch*.py`); the team-weeks of the two benchmark sets (`units-bench.txt`, `units-tuned.txt`, and their solver parts); the driver and the scripts that read its runs (`bench.py`, `compare.py`, `select.py`); the runs behind section 23 (`runs`, 68 folders, and the table `table-u.txt`); the map's replay tool with the recorded requests and its results (`mapbench`, `traces`, `traces2`, `mapbench-results.txt`); the scripts that made each deletion (`del_*.py`, `map_patch.py`, `tests_split.py`); the logs of the tests and gates of each step (`step*-test.log`, `step*-gate.log`, `full-gate.log` of the full tier that failed, with its kept outputs in `full-keep`, and `full-gate2.log` with `full-keep2` of the one after the correction). `fault` holds the work on what the full tier found: the scripts of the three corrections (`fix_*.py`), the debug hook that names the correction row which first excludes a given counterexample (`debug_patch.py`), the script of the new season, the row tests of each state (`fix-weeks.out`, `fix3-weeks.out`), and the runs `q_base2`, `q_fix2`, `qt_base2`, `qt_fix2` under `runs` for the table of 23.2. The reviews of the six units of the steps went to Codex as messages in its Solo session and are not kept as files; the brief for the unit after the full tier is `storage/app/private/plan-review/phase4-full-tier-fault.md` in the repo folder, which git ignores, and Codex's own seasons are in `%TEMP%\playoff-row-review-93987074`.
