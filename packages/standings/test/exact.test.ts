// The exact clinch search (D58, features/14 §3) against an unreduced oracle: on random seasons with a few games
// left, every completion of every open game, run through the full NFL procedure with every way the unknowable
// steps (points in simulated games, coin tosses) could break. With unlimited refinement the search must match
// the oracle exactly; with none or the default refinement every claim it makes must still hold, and so must every
// status computeClinch reports.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import highsLoader from 'highs';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { computeClinch, computeStandings, prepareSeason, SeasonState, weekOf, type RulesModule, type SeasonIndex, type StandingsInput } from '../src';
import { exactSearch } from '../src/clinch/exact';
import { clinchModel, eliminationModel, solveModel, type IntegerSolver } from '../src/clinch/milp';
import { buildProblem, CLINCH_TARGETS, type ClinchTarget } from '../src/clinch/problem';
import { branchAndBound } from '../src/clinch/solvers';
import { NeedGames, type OpenStep, type Projection, type TieContext, type TieResolver } from '../src/core/context';
import { computeSeeding } from '../src/core/seeding';
import { strengthOfVictory, type Step } from '../src/core/steps';
import { AWAY_WIN, HOME_WIN, TIE, type Outcome } from '../src/types';
import { divisionalSeason, fullScenario, levelSeason, randomSeason, scenario } from './helpers';

interface Possible {
  make: boolean;
  miss: boolean;
  /** A miss in a world where the team won all its open games (so it doesn't control its own destiny). */
  missWinningOut: boolean;
  /** A completion in which it makes it (misses) however the unknowable steps go. */
  sureMake: boolean;
  sureMiss: boolean;
}

/** Every completion and every resolution of the unknowable steps: which outcomes are possible for each team and target. */
function oracle(input: StandingsInput): Map<string, Possible> {
  const { idx, baseline, rules } = prepareSeason(input);
  const s = new SeasonState(idx);
  s.copyFrom(baseline);
  const open: number[] = [];
  for (let g = 0; g < idx.gameIds.length; g++) if (s.result[g] === 0) open.push(g);
  const possible = new Map<string, Possible>();
  for (let t = 0; t < s.n; t++) for (const target of CLINCH_TARGETS) possible.set(`${t}|${target}`, { make: false, miss: false, missWinningOut: false, sureMake: false, sureMiss: false });
  const lostOpen = new Int32Array(s.n); // open games a team didn't win in this completion

  const judge = () => {
    const choices: { pick: number; arity: number }[] = [];
    // Per team and target in this completion: reached in some way the unknowable steps go, missed in some.
    const someMake = new Set<string>();
    const someMiss = new Set<string>();
    for (;;) {
      let depth = 0;
      const resolver: TieResolver = {
        decide(clubs) {
          if (depth === choices.length) choices.push({ pick: 0, arity: clubs.length });
          return clubs[choices[depth++]!.pick]!;
        },
      };
      const { seeds, divisionWinner } = computeSeeding(s, rules, resolver, null, false);
      for (let t = 0; t < s.n; t++) {
        const conf = seeds[idx.confOf[t]!]!;
        for (const target of CLINCH_TARGETS) {
          const reached = target === 'playoffs' ? conf.includes(t) : target === 'division' ? divisionWinner[t] === 1 : conf[0] === t;
          const p = possible.get(`${t}|${target}`)!;
          if (reached) {
            p.make = true;
            someMake.add(`${t}|${target}`);
          } else {
            p.miss = true;
            someMiss.add(`${t}|${target}`);
            if (lostOpen[t] === 0) p.missWinningOut = true;
          }
        }
      }
      choices.length = depth;
      while (choices.length > 0 && choices.at(-1)!.pick === choices.at(-1)!.arity - 1) choices.pop();
      if (choices.length === 0) break;
      choices.at(-1)!.pick++;
    }
    for (const [key, p] of possible) {
      if (!someMiss.has(key)) p.sureMake = true;
      if (!someMake.has(key)) p.sureMiss = true;
    }
  };

  const outcomes: Outcome[] = [HOME_WIN, AWAY_WIN, TIE];
  const rec = (k: number) => {
    if (k === open.length) return judge();
    const g = open[k]!;
    for (const outcome of outcomes) {
      const h = idx.home[g]!;
      const a = idx.away[g]!;
      if (outcome !== HOME_WIN) lostOpen[h]!++;
      if (outcome !== AWAY_WIN) lostOpen[a]!++;
      s.apply(g, outcome);
      rec(k + 1);
      s.unapply(g);
      if (outcome !== HOME_WIN) lostOpen[h]!--;
      if (outcome !== AWAY_WIN) lostOpen[a]!--;
    }
  };
  rec(0);
  return possible;
}

// Seeds 3000+ are short seasons of mostly interconference games with NFC games still open, so ties often reach
// strength of victory while games that move it are pending.
// Seeds 5000+ are short seasons with many clubs level: seed 5000 is one where a team could be pruned for a level
// division rival, which the clinch-side "tiebreaks known in advance" rule must allow for.
const SEASONS = [
  ...Array.from({ length: 10 }, (_, i) => ({ seed: 2000 + i, perTeam: 9 + (i % 4), unplayed: 5 + (i % 3), nfc: 0, same: 0.75 })),
  ...Array.from({ length: 6 }, (_, i) => ({ seed: 3000 + i, perTeam: 4 + (i % 2), unplayed: 5, nfc: 4, same: 0.15 })),
  ...Array.from({ length: 4 }, (_, i) => ({ seed: 5000 + i, perTeam: 6, unplayed: 6, nfc: 0, same: 0.6 })),
  // Two where strength of victory's conditions prove a way the steps go impossible (D71), from a sweep of 300: 3115
  // with one way enough for a witness, 3029 with every way required.
  ...[3029, 3115].map((seed) => ({ seed, perTeam: 4 + (seed % 2), unplayed: 5, nfc: 4, same: 0.15 })),
];
// Seasons scheduled like the NFL's, with the open games mostly division games, for the ties the bounds settle in
// advance (D64). Picked from a sweep of 3000 against this oracle, which found no mismatch, for the wrong versions of
// the settling they catch:
// - only pairs of rivals checked, not every set of level clubs: 3, 8, 185;
// - division record compared before head-to-head is decided and equal: 18, 23, 99, 185, 200;
// - another division's sure clubs settled without its other level clubs ranking behind them (make side): 34, 99;
// - ... or ranking ahead of them (miss side): 61, 200, 221.
// Three more for the division order's common games and conference record (D66), from a second sweep of 3000:
// - common games skipped or compared after conference record: 1124, 1646, 2610;
// - common opponents taken from games already played rather than the schedule: 1124, 2610.
// Forced losses (D67), from a third sweep of 1000: forcing them for a playoff spot or in a miss search is caught by
// every seed above; forcing them one point early by 185 (division) and 27 (top seed).
// Passing a step when a club that must stay ahead is surely as good there (D68), from a sweep of 1000: passing it
// whenever no club surely beats the club checked is caught by most seeds above; passing it for any club as good,
// not one that must stay ahead, by 607 and 838 (make side).
// Four more have 40% of division games taken out, so some rivals meet once or never, and one has none, so no club
// has a division record (sweeps of 1000 and 300 such found no mismatch).
const DIVISIONAL = [
  ...[3, 8, 18, 23, 27, 34, 61, 99, 185, 200, 221, 607, 838, 1124, 1646, 2610].map((seed) => ({ seed, dropped: 0 })),
  ...[1, 2, 5, 7].map((seed) => ({ seed, dropped: 0.4 })),
  { seed: 9, dropped: 1 },
].map(({ seed, dropped }) => ({
  seed,
  extra: [4, 6, 8, 10][seed % 4]!,
  unplayed: 5 + (seed % 3),
  ties: seed % 5 === 0 ? 0.08 : 0.02,
  dropped,
}));
// Across all seasons: claims the points-only check can't make, branchings asked for by strength of victory or schedule
// (without its conditions), and ways its conditions settled: proved impossible (also with every way required) or
// played out to a witness.
const totals = { tiebreakOnly: 0, refinements: 0, impossible: 0, impossibleAllTies: 0, realized: 0 };
let witnesses = 0;
// Eliminations from the top seed or the playoffs the integer program answered first (D73), and clinches (D78): with no
// solution, or with a candidate the search confirmed.
const solverAnswers = { infeasible: 0, candidate: 0 };
const clinchSolverAnswers = { infeasible: 0, candidate: 0 };
// Questions the status-first search answered on its own having judged a completion (D80), not by its root bounds alone.
let fallbackAnswers = 0;
let highs: IntegerSolver;
beforeAll(async () => {
  highs = (await highsLoader()) as unknown as IntegerSolver;
});

/** Whether the team reaches the target under `witness`'s results, for each way the unknowable steps could go. */
function waysUnder(idx: SeasonIndex, baseline: SeasonState, rules: RulesModule, witness: Int8Array, team: number, target: ClinchTarget): boolean[] {
  const s = new SeasonState(idx);
  s.copyFrom(baseline);
  for (let g = 0; g < witness.length; g++) if (s.result[g] === 0) s.apply(g, witness[g] as Outcome);
  const ways: boolean[] = [];
  const choices: { pick: number; arity: number }[] = [];
  for (;;) {
    let depth = 0;
    const resolver: TieResolver = {
      decide(clubs) {
        if (depth === choices.length) choices.push({ pick: 0, arity: clubs.length });
        return clubs[choices[depth++]!.pick]!;
      },
    };
    const { seeds, divisionWinner } = computeSeeding(s, rules, resolver, null, false);
    const conf = seeds[idx.confOf[team]!]!;
    ways.push(target === 'playoffs' ? conf.includes(team) : target === 'division' ? divisionWinner[team] === 1 : conf[0] === team);
    choices.length = depth;
    while (choices.length > 0 && choices.at(-1)!.pick === choices.at(-1)!.arity - 1) choices.pop();
    if (choices.length === 0) return ways;
    choices.at(-1)!.pick++;
  }
}

/** Every AFC team and target against the oracle, then every status computeClinch reports. */
function matchesOracle(input: StandingsInput, seed: number | string): void {
    const { idx, baseline, rules } = prepareSeason(input);
    const possible = oracle(input);
    for (const team of idx.confTeams[idx.conferenceNames.indexOf('AFC')]!) {
      for (const target of CLINCH_TARGETS) {
        const p = possible.get(`${team}|${target}`)!;
        const label = `${idx.teamIds[team]} ${target} (seed ${seed})`;
        const search = (question: 'clinched' | 'eliminated', winsOut = false, conditions = true) => {
          const r = exactSearch(idx, baseline, rules, team, target, question, { winsOut, refineDepth: Infinity, conditions });
          if (conditions) {
            totals.impossible += r.conditions.impossible;
            totals.realized += r.conditions.realized;
          }
          else totals.refinements += r.needs;
          return r.found;
        };
        expect(search('clinched'), `${label}: a world where it misses`).toBe(p.miss);
        expect(search('eliminated'), `${label}: a world where it makes it`).toBe(p.make);
        expect(search('clinched', true), `${label}: a miss while winning out`).toBe(p.missWinningOut);
        // Branching on the open games alone, as when the conditions leave a pick undecided.
        expect(search('clinched', false, false), `${label}: a world where it misses (no conditions)`).toBe(p.miss);
        expect(search('eliminated', false, false), `${label}: a world where it makes it (no conditions)`).toBe(p.make);
        // The integer program first (D73): its "no solution" must be right, and so must the witness from its candidate.
        if (target !== 'division') {
          const r = exactSearch(idx, baseline, rules, team, target, 'eliminated', { refineDepth: Infinity, solver: highs, solverFirst: true, witness: true });
          expect(r.found, `${label}: a world where it makes it (solver first)`).toBe(p.make);
          if (r.solver) solverAnswers[r.solver]++;
          if (r.found) expect(waysUnder(idx, baseline, rules, r.witness!, team, target), `${label}: solver witness`).toContain(true);
        }
        // And the clinch question's (D78): its "no solution" must be a clinch, and its candidate's witness a real miss.
        {
          const r = exactSearch(idx, baseline, rules, team, target, 'clinched', { refineDepth: Infinity, solver: highs, solverFirst: true, witness: true });
          expect(r.found, `${label}: a world where it misses (solver first)`).toBe(p.miss);
          if (r.solver) clinchSolverAnswers[r.solver]++;
          if (r.found) expect(waysUnder(idx, baseline, rules, r.witness!, team, target), `${label}: clinch solver witness`).toContain(false);
        }
        // The status-first search on its own (D80), with and without conditioning level clubs' points: its answers, and its
        // witnesses under the full procedure.
        for (const fallbackConditional of [true, false]) {
          const first = { refineDepth: Infinity, witness: true, fallbackFirst: true, fallbackConditional };
          for (const question of ['clinched', 'eliminated'] as const) {
            for (const allTies of [false, true]) {
              const r = exactSearch(idx, baseline, rules, team, target, question, { ...first, allTies });
              const wanted = question === 'eliminated';
              const expected = wanted ? (allTies ? p.sureMake : p.make) : allTies ? p.sureMiss : p.miss;
              const how = `${question}, status first (allTies ${allTies}, conditional ${fallbackConditional})`;
              expect(r.found, `${label}: ${how}`).toBe(expected);
              if (r.byFallback && r.leaves > 0) fallbackAnswers++;
              if (!r.found) continue;
              const ways = waysUnder(idx, baseline, rules, r.witness!, team, target);
              expect(allTies ? ways.every((x) => x === wanted) : ways.includes(wanted), `${label}: ${how} witness`).toBe(true);
            }
          }
          const winningOut = exactSearch(idx, baseline, rules, team, target, 'clinched', { ...first, winsOut: true });
          expect(winningOut.found, `${label}: a miss while winning out, status first (conditional ${fallbackConditional})`).toBe(p.missWinningOut);
        }
        // Every way the unknowable steps go (clinching scenarios rule cubes out with this).
        const sure = (question: 'clinched' | 'eliminated') => {
          const r = exactSearch(idx, baseline, rules, team, target, question, { refineDepth: Infinity, allTies: true });
          totals.impossibleAllTies += r.conditions.impossible;
          return r.found;
        };
        expect(sure('eliminated'), `${label}: a world where it surely makes it`).toBe(p.sureMake);
        expect(sure('clinched'), `${label}: a world where it surely misses`).toBe(p.sureMiss);
        // A witness returned is one: under its results the team misses (makes) it some way the steps go, or every way.
        for (const question of ['clinched', 'eliminated'] as const) {
          for (const allTies of [false, true]) {
            const r = exactSearch(idx, baseline, rules, team, target, question, { refineDepth: Infinity, witness: true, allTies });
            if (!r.found) continue;
            witnesses++;
            const ways = waysUnder(idx, baseline, rules, r.witness!, team, target);
            const wanted = question === 'eliminated';
            expect(allTies ? ways.every((x) => x === wanted) : ways.includes(wanted), `${label}: ${question} witness (allTies ${allTies})`).toBe(true);
          }
        }
        // With limited refinement (none, or the default) the search may find a witness the oracle doesn't, never the reverse.
        for (const refineDepth of [0, undefined]) {
          const limited = (question: 'clinched' | 'eliminated') => exactSearch(idx, baseline, rules, team, target, question, { refineDepth }).found;
          const depth = refineDepth ?? 'default';
          if (limited('clinched') === false) expect(p.miss, `${label} claimed clinched (refinement ${depth})`).toBe(false);
          if (limited('eliminated') === false) expect(p.make, `${label} claimed eliminated (refinement ${depth})`).toBe(false);
        }
        const conservative = computeConservative(idx, baseline, rules, team, target);
        if ((!p.miss && !conservative.clinched) || (!p.make && !conservative.eliminated)) totals.tiebreakOnly++;
      }
    }
    // The statuses as reported, some taken from other targets' answers (the targets nest): every claim holds.
    const afc = idx.conferenceNames.indexOf('AFC');
    for (const st of computeClinch(input).statuses) {
      const team = idx.teamIndex.get(st.team)!;
      if (idx.confOf[team] !== afc) continue;
      const p = possible.get(`${team}|${st.target}`)!;
      const label = `${st.team} ${st.target} (seed ${seed}, computeClinch)`;
      if (st.status === 'clinched') expect(p.miss, `${label} claimed clinched`).toBe(false);
      if (st.status === 'eliminated') expect(p.make, `${label} claimed eliminated`).toBe(false);
      if (st.controls_destiny === true) expect(p.missWinningOut, `${label} claimed controls its destiny`).toBe(false);
    }
}

describe('exact clinch search', () => {
  it.each(SEASONS)('matches the unreduced oracle (seed $seed, $unplayed AFC and $nfc NFC open games)', ({ seed, perTeam, unplayed, nfc, same }) => {
    matchesOracle(randomSeason(seed, perTeam, unplayed, nfc, same), seed);
  });

  it.each(DIVISIONAL)('matches the unreduced oracle on a divisional schedule (seed $seed, $unplayed open games, $dropped dropped)', ({ seed, extra, unplayed, ties, dropped }) => {
    matchesOracle(divisionalSeason(90000 + seed, extra, unplayed, ties, dropped), seed);
  });

  // Seasons where ties reach strength of victory with games open (D82): every way out of an open step (clubs level, or
  // one strictly ahead) is searched, and the leaf integer program rules out ways whole-number results can't meet.
  // Versions that took a club as ahead only where it surely is (seed 15), offered no level outcomes (20), or gave the
  // leaf program no home wins (214, 225) each failed one of these.
  it.each([0, 15, 20, 214, 225])('matches the unreduced oracle where ties reach strength of victory with games open (seed %i)', (seed) => {
    matchesOracle(levelSeason(seed), `level ${seed}`);
  }, 60_000);

  it('remembers clubs chosen level at strength of victory as level when they meet there again (D82)', () => {
    // A version that remembered them as one ahead of the other proved n4 out of the playoffs here, though a completion
    // gets it in (a full oracle run on this season takes over a minute, so only this question).
    const input = levelSeason(354);
    const { idx, baseline, rules } = prepareSeason(input);
    const n4 = idx.teamIndex.get('n4')!;
    expect(oracle(input).get(`${n4}|playoffs`)!.make).toBe(true);
    const r = exactSearch(idx, baseline, rules, n4, 'playoffs', 'eliminated', { refineDepth: Infinity, witness: true });
    expect(r.found).toBe(true);
    expect(waysUnder(idx, baseline, rules, r.witness!, n4, 'playoffs')).toContain(true);
  });

  // Two holes in the research prototype's integer program (D73), from sweeps with it asked first, each a false
  // playoff elimination: head-to-head required of the team's division though a club in the tie had no games among
  // them (random schedules: 3220, 3557, 3606); and a third club that keeps a wild-card tie from coming down to two
  // allowed only if it was its division's first representative, though one named in an earlier round passes that
  // place on (a season with many ties, 70730).
  it.each([
    { name: 'random 3220', input: () => randomSeason(3220, 4, 5, 4, 0.15) },
    { name: 'random 3557', input: () => randomSeason(3557, 5, 5, 4, 0.15) },
    { name: 'random 3606', input: () => randomSeason(3606, 4, 5, 4, 0.15) },
    { name: 'divisional 70730', input: () => divisionalSeason(70730, 8, 7, 0.15, 0) },
    // Seasons of division games with three or more clubs level in a division (D75): a version that took division
    // record as deciding though a club had dropped out at head-to-head, where the procedure restarts with the rest,
    // proved false playoff eliminations in both. And one where a version that took a three-club tie's restart with two
    // clubs as given, though the third club might have stayed, did the same.
    { name: 'divisional 80142', input: () => divisionalSeason(80142, 4, 8, 0.1, 0) },
    { name: 'divisional 60027', input: () => divisionalSeason(60027, 4, 7, 0.25, 0) },
    { name: 'divisional 81132', input: () => divisionalSeason(81132, 4, 8, 0.1, 0) },
    // And one where a version capping the conference record of a club the team beat, in a wild-card tie with a third
    // club, missed that the third club had beaten that club too, so the two could sweep it out first (D75).
    { name: 'divisional 70058', input: () => divisionalSeason(70058, 8, 7, 0.15, 0) },
    // The clinch question's integer program (D78): a version missing each of these guards proved a false clinch in
    // one of them. A club in the team's wild-card tie needs at least its conference record only if it never beat the
    // team (divisional 90014), and likewise a level division winner in the seeding tie (divisional 90030); the sweep
    // rows hold only for a club the team beat in every game (divisional 70067); strength of victory decides only once
    // conference record hasn't (random 3056), and only for a club already at the team's percentage (random 3010).
    // And one that never shielded the team from wild-card ties while a club of its division ranked ahead of it stayed
    // in the pool proved a false clinch in divisional 90072.
    { name: 'divisional 90014', input: () => divisionalSeason(90014, 8, 7, 0.02, 0) },
    { name: 'divisional 90072', input: () => divisionalSeason(90072, 4, 5, 0.02, 0) },
    // D79's rows: a version that sent three clubs of the team's division to division record though one had dropped
    // out at head-to-head proved a false playoff elimination in divisional 80024.
    { name: 'divisional 80024', input: () => divisionalSeason(80024, 4, 8, 0.1, 0) },
    { name: 'divisional 90030', input: () => divisionalSeason(90030, 8, 5, 0.08, 0) },
    { name: 'divisional 70067', input: () => divisionalSeason(70067, 10, 7, 0.15, 0) },
    { name: 'random 3056', input: () => randomSeason(3056, 4, 5, 4, 0.15) },
    { name: 'random 3010', input: () => randomSeason(3010, 4, 5, 4, 0.15) },
  ])('matches the unreduced oracle with the integer program first ($name)', ({ name, input }) => {
    matchesOracle(input(), name);
  });

  it('keeps every real completion feasible in the integer programs (D79, D83, D84)', () => {
    // A row that rules out a real completion is wrong even where another completion hides it from the answer. For
    // completions in which an AFC team reaches a target winning out (or misses it losing out), every way the unknowable
    // steps could go, the program with its open games set to them must have a solution. Seasons where a version of
    // D79's own-division row without its guard failed this, the D78 regression seasons, three built for D83's rows and
    // eight for D84's (random seasons almost never reach them), each failed by a version with one guard dropped.
    const filler = ['e3<xe1', 'e4<xe2', 's4<xs1', 'w1<xw1', 'w2<xw2', 'w3<xw3', 'w4<xw4'];
    // Four North clubs well above the East's, the division winner and every wild card: an East club gets in only by
    // winning the East.
    const spread = ['e2>e3', 'e2>e4', 'e3>e4', 'n2>n3', 'n2>n4', 'n3>n4', 's2>s3', 's2>s4', 's3>s4', 'n2<xs2'];
    const north = ['n1', 'n2', 'n3', 'n4'].flatMap((c, i) => ['xe', 'xn', 'xs', 'xw'].flatMap((d) => [1, 2].map((k) => `${c}>${d}${((k + i) % 4) + 1}`)));
    let checked = 0;
    const seasons = [
      divisionalSeason(90023, 10, 7, 0.02, 0),
      divisionalSeason(80010, 4, 8, 0.1, 0),
      divisionalSeason(90014, 8, 7, 0.02, 0),
      divisionalSeason(70067, 10, 7, 0.15, 0),
      randomSeason(3056, 4, 5, 4, 0.15),
      // e1, n1 and s1 win their divisions at 3-2 when s1 beats n1: n1 has lost to both and drops out, and e1 is ahead of
      // s1 at conference record, though n1's is better than e1's. The smaller program left the third club's row out
      // while s1 and n1 had a game to play; a version asking it without the relaxation by that game ruled e1 out.
      fullScenario([
        'e1>n1', 'e2>e1', 'e1>xe1', 'e1>xe2', 'e1<xe3', 'n1>n2', 'n1>n3', 'n1>n4', '?s1>n1', 's2>s1', 's3>s1', 's1>xs1', 's1>xs2',
        'e2<xe4', 'e2<xn1', 'e2<xn2', 's2<xs3', 's2<xs4', 's3<xw1', 's3<xw2', ...filler,
      ]),
      // e1, e2 and e3 at 6-5, level at head-to-head; e3 drops out at division record and e1 beats e2 in the restart on
      // the games they have in common, though e2 is ahead over the two opponents all three played. A version carrying
      // the three to common games whether or not one dropped out at division record ruled e1 out.
      fullScenario([
        'e1>e2', 'e2>e1', 'e1>e3', 'e3>e1', 'e2>e3', 'e3>e2', 'e1>e4', 'e4>e1', 'e2>e4', 'e4>e2', 'e4>e3', 'e3<e4',
        'e1<w1', 'e2>w1', 'e3>w1', 'e1>s1', 'e1>s2', 'e2<s1', 'e2<s2', 'e2>n1', 'e2>n2', 'e1>n3', 'e1<n4',
        'e3>xn1', 'e3>xn2', 'e3>xn3', 'e3<xn4', 'e4<xe1', 'e4<xe2', 'e4<xe3', 'e4<xe4', 'e4<xs1',
        '?w3>w4', 's3<xs1', 's4<xs2', 'w2<xw2', ...north,
      ]),
      // e1, e2 and e3 at 4-4, level at head-to-head and division record; e1 is first at common games over e4 and w1, the
      // opponents all three played. A version counting the opponents of only the two compared (e3 among them for e1 and
      // e2) ruled e1 out.
      fullScenario([
        'e1>e2', 'e2<e1', 'e2>e3', 'e3<e2', 'e3>e1', 'e1<e3', 'e1>e4', 'e4>e1', 'e2>e4', 'e4>e2', 'e3>e4', 'e4>e3',
        'e1>w1', 'e2<w1', 'e3<w1', 'e2>n1', 'e3>n2', 'e1<n3', 'e4<xe1', 'e4<xe2',
        '?w3>w4', 's1<xs1', 's2<xs2', 's3<xs3', 's4<xs4', 'w2<xw2', ...north,
      ]),
      // D84, with the clubs behind the division winners at different records (`spread`), cutting the ties among them
      // left to the unknowable steps, every way of which the check runs. e1, n1 and s1 win their divisions at 7-3,
      // level at conference record; e1 is first at common games over the four NFC East clubs all three played, though
      // n1 is ahead over the six e1 and n1 played, and at strength of victory. A version without the three clubs'
      // common games ruled e1 out.
      fullScenario([
        'e1>e2', 'e1>e3', 'e1>e4', 'e1>xe1', 'e1>xe2', 'e1>xe3', 'e1<xe4', 'e1<xn1', 'e1<xn2', 'e1>xw1',
        'n1>n2', 'n1>n3', 'n1>n4', 'n1>xe1', 'n1>xe2', 'n1<xe3', 'n1<xe4', 'n1>xn1', 'n1>xn2', 'n1<xs1',
        's1>s2', 's1>s3', 's1>s4', 's1>xe1', 's1>xe2', 's1<xe3', 's1<xe4', 's1>xs2', 's1>xs3', 's1<xs4',
        'w1>w2', 'w1>w3', 'w1>w4', 'w1<xw2', 'w1<xw3', 'w1<xw4', 'w1<xn3', 'w1<xn4', 'w1<xs1', 'xn1>xs2', 'xn2>xs3',
        ...spread, 'w2>w4', 'w3>w4', 's2<xs3', 's2<xs4', '?w2>w3',
      ]),
      // The four division winners at 9-5: e1 first at common games over the NFC East clubs all four played, though n1 is
      // ahead of it over the two's common opponents and over those of either three with both, and at strength of
      // victory. A version without four clubs' common games ruled e1 out.
      fullScenario([
        'e1>e2', 'e1>e3', 'e1>e4', 'e1>xe1', 'e1>xe2', 'e1>xe3', 'e1<xe4', 'e1<xs1', 'e1<xs2', 'e1<xw1', 'e1<xw2', 'e1>xn1', 'e1>xn2', 'e1>xn3',
        'n1>n2', 'n1>n3', 'n1>n4', 'n1>xe1', 'n1>xe2', 'n1<xe3', 'n1<xe4', 'n1>xs1', 'n1>xs2', 'n1>xw1', 'n1>xw2', 'n1<xn4', 'n1<xn4', 'n1<xs3',
        's1>s2', 's1>s3', 's1>s4', 's1>xe1', 's1>xe2', 's1<xe3', 's1<xe4', 's1>xs1', 's1<xs2', 's1>xs4', 's1>xs4', 's1>xw3', 's1<xw3', 's1<xw3',
        'w1>w2', 'w1>w3', 'w1>w4', 'w1>xe1', 'w1>xe2', 'w1<xe3', 'w1<xe4', 'w1>xw1', 'w1<xw2', 'w1>xw4', 'w1>xw4', 'w1>xw4', 'w1<xw4', 'w1<xw4',
        ...spread, 'w2>w4', 's2<xs3', 's2<xs4', 'e2<xw4', '?w3>w4',
      ]),
      // e2, n2 and s2 at 7-3 for the last wild card: e2 beat n2, and s2 beats it too, so n2 is swept, and e2 beats s2
      // at common games, though n2 is ahead of both over the opponents the three played. A version not relaxing that
      // row by the game that sweeps ruled e2 out.
      fullScenario([
        'e1>e2', 'e1>e3', 'e1>e4', 'e1>xw1', 'e1>xw2', 'e1>xw3', 'e1>xw4', 'e1>xs1',
        'e2>n2', 'e2>xe1', 'e2>xe2', 'e2>xe3', 'e2<xe4', 'e2>xn1', 'e2>xn2', 'e2>xn3', 'e2<xn4',
        'n1>n2', 'n1>n3', 'n1>n4', 'n1>xw1', 'n1>xw2', 'n1>xw3', 'n1>xw4', 'n1>xs1', 'n2>n3', 'n2>n4', 'n2>w4', 'n2>xe1', 'n2>xe2', 'n2>xe3', 'n2>xe4',
        's1>s2', 's1>s3', 's1>s4', 's1>xw1', 's1>xw2', 's1>xw3', 's1>xw4', 's1>xs1', 's2>xe1', 's2>xe2', 's2<xe3', 's2<xe4', 's2>xs1', 's2>xs2', 's2>xs3', 's2>xs4',
        'w1>w2', 'w1>w3', 'w1>w4', 'w1>xw1', 'w1>xw2', 'w1>xw3', 'w1>xw4', 'w1>xs1', 'w1>xs2',
        ...['xw1', 'xw2', 'xw3'].flatMap((x) => [`w2>${x}`, `w2>${x}`, `w2>${x}`]), ...Array.from({ length: 9 }, () => 'w3>xw4'), '?s2>n2',
      ]),
      // e1 at 5-1 and n1 at 4-0-2, level when n1 wins one of its two open games and ties the other; e1 ahead at
      // strength of victory. A version counting n1's open games in its strength of victory as one win fewer, or without
      // the products' exact bounds, ruled e1 out.
      fullScenario([
        'e1>e2', 'e1>xe1', 'e1>xe2', 'e1>xe3', 'e1>xe4', 'e1<xs4', 'n1>n2', 'n1>xn1', 'n1>xn2', 'n1=xn3', '?n1>xw1', '?n1>xw2',
        'xe1>xs1', 'xe2>xs2', 'xe3>xs3', 'xe4<xs4', 'xn1>xs1', 'xn2>xs2', 'xw1<xs3', 'xw1<xs4', 'xw2<xs3', 'xw2<xs4',
        's1>s2', 's1<xs1', 's1<xs2', 'w1>w2', 'w1<xs1', 'w1<xs2', 'e3<xs1', 'e4<xs2', 'n3<xs3', 'n4<xs1', 's3<xs2', 's4<xs3', 'w3<xs3', 'w4<xs4',
      ]),
      // e2, n2 and s2 at 6-3; n2 takes the wild card before e2 at conference record, and e2 the next one from n3 and s2
      // at strength of victory, though s2 is ahead of it at common games. A version keeping n3 out of that tie while n2
      // is the North's first club, even once picked, ruled e2 out (as did versions without the wild-card tie's flags).
      fullScenario([
        'e1>e2', 'e1>e3', 'e1>e4', 'e1>xs1', 'e1>xs2', 'e1>xn1', 'e1>xn2', 'e1>xe1', 'e2>xe1', 'e2>xe2', 'e2<xe3', 'e2<xe4', 'e2>xw1', 'e2>xw2', 'e2>xw3', 'e2>xw4',
        'n1>n2', 'n1>n3', 'n1>n4', 'n1>xs3', 'n1>xs4', 'n1>xe2', 'n1>xe3', 'n1>xe4', 'n2>n3', 'n2>n4', 'n2>s4', 'n2>xs1', 'n2>xs2', 'n2>xs3', 'n2<xn3', 'n2<xn4',
        'n3>xn1', 'n3>xn1', 'n3>xn2', 'n3>xn2', 'n3>xs1', 'n3>xs2', 'n3<xn3',
        's1>s2', 's1>s3', 's1>s4', 's1>xw1', 's1>xw2', 's1>xw3', 's1>xw4', 's1>xe1', 's2>xe1', 's2>xe2', 's2>xe3', 's2>xe4', 's2>xs3', 's2>xs4', 's2<xn3', 's2<xn4',
        'w1>w2', 'w1>w3', 'w1>w4', 'w1>xn1', 'w1>xn2', 'w1>xn3', 'w1>xn4', 'w1>xs1', 'w2>xs1', 'w2>xs2', 'w2>xs3', 'w2>xs4', 'w2>xn1', 'w2>xn2', 'w2>xe1', 'w2>xe2',
        'xw1>e3', 'xw1>e4', 'xw2>n4', 'xw2>s3', 'xw3>s4', 'xw3>w3', 'xw4>w4', 'xw4>e3', '?w3>w4',
      ]),
      // e1, n1 and s1 at 6-2; s1, behind at conference record, drops out, and e1 beats n1 at common games, though both
      // are behind at strength of victory. Versions without the two clubs' common games, or giving s1's row to every
      // level division winner whatever its conference record, ruled e1 out.
      fullScenario([
        'e1>e2', 'e1>e3', 'e1>e4', 'e1>xe1', 'e1>xe2', 'e1>xe3', 'e1<xe4', 'e1<xw1', 'n1>n2', 'n1>n3', 'n1>n4', 'n1>xe1', 'n1>xe2', 'n1<xe3', 'n1<xe4', 'n1>xn1',
        'xn1>xn2', 'xn1>xn3', 'xn1>xn4', 's1>s2', 's1<s3', 's1<s4', 's1>xs1', 's1>xs2', 's1>xs3', 's1>xs4', 's1>xw3', 'xs1>xn2', 'xs2>xn3', 'xs3>xn4', 'xs4>xw3',
        'w1>w2', 'w1<xw2', 'w1<xw3', 'n2<xw4', 'w3<xw4', 'w4<xw4', 's3<xs1', 's3<xs2', 's4<xs3', 's4<xs4', '?xw2>xw3',
      ]),
      // e1 and n1 at 5-1, e1 ahead at strength of victory only when xe1, which it beat, wins its open game with xs1,
      // outside the conference. A version without columns for the open games of the team's opponents ruled e1 out.
      fullScenario([
        'e1>e2', 'e1>e3', 'e1>e4', 'e1>xe1', 'e1>xe2', 'e1<xs4', 'n1>n2', 'n1>n3', 'n1>n4', 'n1>xn1', 'n1>xn2', 'n1<xs4',
        'xe1>xs2', '?xe1>xs1', 'xe2>xs3', 'xn1>xs2', 'xn1>xs3', 'xn2>xs1', 'xn2<xs3', 's1>s2', 's1<xs3', 'w1>w2', 'w1<xs3', 's3<xs2', 's4<xs2', 'w3<xs2', 'w4<xs2', '?w3>w4',
      ]),
      // e2 and s2 at 4-1 for the last wild card: e2 ahead at conference record, s2 at strength of victory. A version
      // giving s2's row to its division's club in the tie whatever its conference record ruled e2 out.
      fullScenario([
        'e1>e2', 'e1>e3', 'e1>e4', 'e1>xw1', 'e1>xw2', 'e1>xw3', 'e1>xw4', 'e1>xs1', 'e2>e3', 'e2>xe1', 'e2>xe2', 'e2>xe3',
        'n1>n2', 'n1>n3', 'n1>n4', 'n1>xw1', 'n1>xw2', 'n1>xw3', 'n1>xw4', 'n1>xs1', 's1>s2', 's1>s3', 's1>s4', 's1>xw1', 's1>xw2', 's1>xw3', 's1>xw4', 's1>xs2',
        's2>xn1', 's2>xn2', 's2>xn3', 's2>xn4', 'xn1>xs3', 'xn2>xs3', 'xn3>xs4', 'xn4>xs4', 'xn1>xs1', 'xn2>xs2',
        'w1>w2', 'w1>w3', 'w1>w4', 'w1>xw1', 'w1>xw2', 'w1>xw3', 'w1>xw4', 'w1>xs1', 'w1>xs2',
        ...['w2', 'w3'].flatMap((w) => [`${w}>xs1`, `${w}>xs2`, `${w}>xs3`, `${w}>xs4`, `${w}>xe4`, `${w}>xe4`]), '?n2>n3',
      ]),
    ];
    for (const input of seasons) {
      const { idx, baseline, rules } = prepareSeason(input);
      const s = new SeasonState(idx);
      s.copyFrom(baseline);
      const open = idx.gameIds.map((_, g) => g).filter((g) => s.result[g] === 0);
      const afc = idx.confTeams[idx.conferenceNames.indexOf('AFC')]!;
      const samples = new Map<string, Outcome[][]>();
      const keep = (key: string) => {
        const list = samples.get(key) ?? [];
        if (list.length < 3) list.push(open.map((g) => s.result[g] as Outcome));
        samples.set(key, list);
      };
      const play = (k: number): void => {
        if (k < open.length) {
          for (const o of [HOME_WIN, AWAY_WIN, TIE] as const) {
            s.apply(open[k]!, o);
            play(k + 1);
            s.unapply(open[k]!);
          }
          return;
        }
        // Every way the unknowable steps could go, once for all teams.
        const made = new Set<string>();
        const missed = new Set<string>();
        const choices: { pick: number; arity: number }[] = [];
        for (;;) {
          let depth = 0;
          const resolver: TieResolver = {
            decide(clubs) {
              if (depth === choices.length) choices.push({ pick: 0, arity: clubs.length });
              return clubs[choices[depth++]!.pick]!;
            },
          };
          const { seeds, divisionWinner } = computeSeeding(s, rules, resolver, null, false);
          for (const team of afc) {
            const conf = seeds[idx.confOf[team]!]!;
            for (const target of CLINCH_TARGETS) {
              const reached = target === 'playoffs' ? conf.includes(team) : target === 'division' ? divisionWinner[team] === 1 : conf[0] === team;
              (reached ? made : missed).add(`${team}|${target}`);
            }
          }
          choices.length = depth;
          while (choices.length > 0 && choices.at(-1)!.pick === choices.at(-1)!.arity - 1) choices.pop();
          if (choices.length === 0) break;
          choices.at(-1)!.pick++;
        }
        for (const team of afc) {
          const own = idx.teamGames[team]!.filter((g) => open.includes(g));
          const wonOut = own.every((g) => s.gameResultFor(g, team) === 1);
          const lostOut = own.every((g) => s.gameResultFor(g, team) === -1);
          for (const target of CLINCH_TARGETS) {
            if (wonOut && target !== 'division' && made.has(`${team}|${target}`)) keep(`${team}|${target}|make`);
            if (lostOut && missed.has(`${team}|${target}`)) keep(`${team}|${target}|miss`);
          }
        }
      };
      play(0);
      for (const [key, list] of samples) {
        const [t, target, question] = key.split('|') as [string, ClinchTarget, string];
        const team = Number(t);
        // The elimination program in both sizes, without and with strength of victory: the smaller one is asked first,
        // and has rows of its own (D83, D84).
        const programs = question === 'make'
          ? [false, true].flatMap((withSov) => [true, false].map((full) => eliminationModel(idx, baseline, rules, team, target, full, withSov)))
          : [clinchModel(idx, baseline, rules, team, target)];
        for (const [p, model] of programs.entries()) {
          const label = `${idx.teamIds[team]} ${target} ${question}${p % 2 === 1 ? ' (smaller program)' : ''}${p >= 2 ? ' (strength of victory)' : ''}`;
          expect(model?.kind, `${label}: a completion exists`).not.toBe('impossible');
          if (model?.kind !== 'model') continue;
          for (const completion of list) {
            const letter = (g: number) => (completion[open.indexOf(g)] === HOME_WIN ? 'h' : completion[open.indexOf(g)] === AWAY_WIN ? 'a' : 't');
            const fixed = model.games.map((g, k) => ` fix${k}: ${letter(g)}${k} = 1`).join('\n');
            const status = highs.solve(model.lp.replace('\nBounds\n', `\n${fixed}\nBounds\n`), { output_flag: false, presolve: 'off' }).Status;
            expect(status, `${label}: ${completion.join('')}`).not.toBe('Infeasible');
            checked++;
          }
        }
      }
    }
    expect(checked).toBeGreaterThan(200);
  }, 120_000);

  it('exercised claims only tiebreakers can make, strength-of-victory refinement and its conditions, and the solver', () => {
    expect(totals.tiebreakOnly).toBeGreaterThan(10);
    expect(totals.refinements).toBeGreaterThan(0);
    expect(totals.impossible).toBeGreaterThan(0);
    expect(totals.impossibleAllTies).toBeGreaterThan(0);
    expect(totals.realized).toBeGreaterThan(0);
    expect(solverAnswers.infeasible).toBeGreaterThan(20);
    expect(solverAnswers.candidate).toBeGreaterThan(20);
    expect(clinchSolverAnswers.infeasible).toBeGreaterThan(20);
    expect(clinchSolverAnswers.candidate).toBeGreaterThan(20);
    expect(fallbackAnswers).toBeGreaterThan(500);
    expect(witnesses).toBeGreaterThan(500);
  });

  it('skips conference record for the bounds when a club that can be level has no conference games', () => {
    // s1, e1 and n1 can all finish 3-1 as division winners. n1 has no conference games, so conference record
    // doesn't apply to their tie and s1 can take the top seed on strength of victory, though e1 is sure of the
    // better conference record and s1 never beat it (found in a review, seed 7077 of a random sweep).
    const input = scenario([
      's1>s2', 'w1>s1', 's1>xn1', 's1>xe1',
      'e1>e2', 'e1>n2', 'e1>w2', 'xe2>e1',
      '?n1>xn2', 'n1>xs1', 'n1>xw1', 'xe2>n1',
      's2>e2', 's2>n2', 's2>w2',
      'xn1>xn2', 'xn1>xs1', 'xn1>xw1',
      'xe1>xn2', 'xe1>xs1', 'xe1>xw1',
      'e2>w1', 'n2>w1', 'w2>w1',
    ]);
    const { idx, baseline, rules } = prepareSeason(input);
    const s1 = idx.teamIndex.get('s1')!;
    expect(oracle(input).get(`${s1}|top_seed`)!.make).toBe(true);
    expect(exactSearch(idx, baseline, rules, s1, 'top_seed', 'eliminated').found).toBe(true);
    expect(computeClinch(input, { destiny: false }).statuses.find((st) => st.team === 's1' && st.target === 'top_seed')!.status).toBe('alive');
  });

  it('settles no tie within a division of more level clubs than it checks', () => {
    // Found in a review: 32 level rivals made the sets of clubs to check 2^32, which overflowed to none, so every tie
    // read as settled and both searches found no witness. All 33 clubs are 1-0 and a coin toss decides the division.
    const clubs = Array.from({ length: 33 }, (_, i) => ({ id: `a${i}`, conference: 'AFC', division: 'AFC East' }));
    const input: StandingsInput = {
      league: 'nfl',
      season: 2026,
      teams: [...clubs, { id: 'x', conference: 'NFC', division: 'NFC East' }],
      games: clubs.map((c, i) => ({ id: `g${i}`, season_type: 'regular', home: c.id, away: 'x', status: 'final', home_score: 20, away_score: 10 })),
    };
    const { idx, baseline, rules } = prepareSeason(input);
    const a0 = idx.teamIndex.get('a0')!;
    expect(exactSearch(idx, baseline, rules, a0, 'division', 'clinched').found).toBe(true);
    expect(exactSearch(idx, baseline, rules, a0, 'division', 'eliminated').found).toBe(true);
  });

  it('follows a level strength of victory into the restart it causes (D82)', () => {
    // From Codex's round 6: e1, n1 and s1 lead their divisions at 2-2 and beat each other in a cycle, so their tie for
    // the top seed reaches strength of victory, where e1 can at best draw level with n1 (on the open game of xe1, a club
    // e1 beat). Then s1 drops out, the two restart, and n1 beat e1. Taken as "e1 at least level with n1", e1's way
    // through the step could be met but never gave it the top seed, which only branching on the game showed.
    const input = scenario(['n1>e1', 'e1>s1', 's1>n1', 'e1>xe1', 'e1<xe2', 'n1>xn1', 'n1<xn2', 's1>xs1', 's1<xs2', 'xn1>xw2', 'xs1<xw2', '?xe1>xw1']);
    const { idx, baseline, rules } = prepareSeason(input);
    const e1 = idx.teamIndex.get('e1')!;
    expect(oracle(input).get(`${e1}|top_seed`)!.make).toBe(false);
    for (const fallback of [false, true]) {
      const r = exactSearch(idx, baseline, rules, e1, 'top_seed', 'eliminated', { refineDepth: 0, fallback });
      expect(r.found, `fallback ${fallback}`).toBe(false);
      expect(r.needs, `fallback ${fallback}: no branching on the game`).toBe(0);
    }
  });

  it('settles division ties in the order the rules give', () => {
    // Found in a review (D66): e1 and e2 split and have the same division record; e1 beat their one common opponent and
    // e2 has the better conference record. The NFL's order (common games first) gives e1 the division. With conference
    // record first e2 wins it, which a settlement in the NFL's order rather than the rules' got wrong.
    const input = scenario(['e1>e2', 'e2>e1', 'e1>xe1', 'xe1>e2', 'n1>e1', 'e2>s1']);
    const { idx, baseline, rules } = prepareSeason(input);
    const swap = (steps: Step[]) => {
      const common = steps.find((step) => step.id === 'common_games')!;
      const conference = steps.find((step) => step.id === 'conference_record')!;
      return steps.map((step) => (step === common ? conference : step === conference ? common : step));
    };
    const conferenceFirst: RulesModule = { ...rules, division: { ...rules.division, twoClub: swap(rules.division.twoClub), multiClub: swap(rules.division.multiClub) } };
    const e2 = idx.teamIndex.get('e2')!;
    // Every game is played, so a completion in which e2 wins the division is the season as it stands.
    expect(exactSearch(idx, baseline, rules, e2, 'division', 'eliminated').found).toBe(false);
    expect(exactSearch(idx, baseline, conferenceFirst, e2, 'division', 'eliminated').found).toBe(true);
  });

  it('keeps the restarts within their share of a node budget', () => {
    // Found in a review (D67): the last restart took its whole Luby length past the restarts' third of the budget, so
    // the search in its own order ran out before its proof (found null). Capped, it proves it in 2,641 nodes.
    const { idx, baseline, rules } = prepareSeason(divisionalSeason(200169, 6, 12, 0.02, 0));
    const n1 = idx.teamIndex.get('n1')!;
    expect(exactSearch(idx, baseline, rules, n1, 'playoffs', 'eliminated', { maxNodes: 3024 }).found).toBe(false);
  });

  it('reads the room a rival has left after the results forced before it (D72)', () => {
    // Found by the cross-engine check of 2026 week 12 lists: a version that forced tight rivals' results with the room
    // they had at the start of the pass proved the Saints and the Bucs out of the top seed after these results in one
    // node, though a completion gets each of them the top seed.
    const input = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/2026-week12.input.json', import.meta.url)), 'utf8')) as StandingsInput;
    const { idx, baseline, rules } = prepareSeason(input);
    const id = (ab: string) => idx.teamIndex.get(`nfl-${ab}`)!;
    const cases: [string, string[]][] = [
      ['no', ['no@cin cin', 'gb@lar lar', 'chi@det chi', 'nyg@ind tie']],
      ['tb', ['car@tb car', 'gb@lar lar', 'chi@det chi', 'nyg@ind tie']],
    ];
    for (const [team, results] of cases) {
      const s = new SeasonState(idx);
      s.copyFrom(baseline);
      for (const result of results) {
        const [, away, home, winner] = /^(\w+)@(\w+) (\w+)$/.exec(result)!;
        const g = idx.teamGames[id(home!)]!.find((x) => s.result[x] === 0 && idx.away[x] === id(away!))!;
        s.apply(g, winner === 'tie' ? TIE : winner === home ? HOME_WIN : AWAY_WIN);
      }
      const r = exactSearch(idx, s, rules, id(team), 'top_seed', 'eliminated', { witness: true, maxNodes: 50_000 });
      expect(r.found, `${team} top seed`).toBe(true);
      expect(waysUnder(idx, s, rules, r.witness!, id(team), 'top_seed'), `${team} witness`).toContain(true);
    }
  });

  it('proves the Saints and Bucs out of the top seed as playoffstatus.com does, by the steps after head-to-head (D75)', () => {
    // playoffstatus.com's Saints case 6 and Bucs case 5 for 2026 week 12. The NFC West ends three ways level at
    // head-to-head, and division record makes the Seahawks its winner; without that step the integer program has a
    // solution that fails at once, and the search ran past 60 s.
    const input = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/2026-week12.input.json', import.meta.url)), 'utf8')) as StandingsInput;
    const { idx, baseline, rules } = prepareSeason(input);
    const id = (ab: string) => idx.teamIndex.get(`nfl-${ab}`)!;
    const cases: [string, string[]][] = [
      ['no', ['no@cin cin', 'wsh@ari ari', 'gb@lar lar', 'nyg@ind tie']],
      ['tb', ['car@tb car', 'wsh@ari ari', 'gb@lar lar', 'nyg@ind tie']],
    ];
    for (const [team, results] of cases) {
      const s = new SeasonState(idx);
      s.copyFrom(baseline);
      for (const result of results) {
        const [, away, home, winner] = /^(\w+)@(\w+) (\w+)$/.exec(result)!;
        const g = idx.teamGames[id(home!)]!.find((x) => s.result[x] === 0 && idx.away[x] === id(away!))!;
        s.apply(g, winner === 'tie' ? TIE : winner === home ? HOME_WIN : AWAY_WIN);
      }
      const r = exactSearch(idx, s, rules, id(team), 'top_seed', 'eliminated', { solver: highs, solverFirst: true, maxNodes: 2_000 });
      expect(r.found, `${team} top seed`).toBe(false);
      expect(r.solver, `${team} proof`).toBe('infeasible');
    }
  });

  it('proves the 2025 Giants out of the playoffs and the Commanders out of the top seed in week 12 as their lists need (D83)', () => {
    // Combinations the two lists waited on past 10 s. The Giants': every solution of the full program fails once the
    // NFC East goes on to common games after head-to-head and division record, which it now carries a tie of three or
    // more to. The Commanders': the full program has no solution, but HiGHS takes about 5 s each way to say so; the
    // smaller one, now with the row a third club's open game relaxes, says so in about 1 s and 2 s.
    const full = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/golden/2025.input.json', import.meta.url)), 'utf8')) as StandingsInput;
    const opener = Math.min(...full.games.map((g) => Date.parse(g.start!)));
    const input: StandingsInput = {
      ...full,
      games: full.games.map((g) => (weekOf(opener, Date.parse(g.start!)) < 12 ? g : { ...g, status: 'scheduled' as const, home_score: null, away_score: null })),
    };
    const { idx, baseline, rules } = prepareSeason(input);
    const id = (ab: string) => idx.teamIndex.get(`nfl-${ab}`)!;
    // Which program, on its own, has no solution: the full one for the Giants, the smaller one for the Commanders.
    const cases: [string, ClinchTarget, boolean, string[]][] = [
      ['nyg', 'playoffs', true, ['nyg@det det', 'min@gb gb', 'sea@ten ten', 'phi@dal dal', 'atl@no no']],
      ['wsh', 'top_seed', false, ['pit@chi tie', 'nyg@det det', 'min@gb gb', 'sea@ten tie', 'phi@dal dal', 'atl@no atl', 'tb@lar tb', 'car@sf sf']],
    ];
    for (const [team, target, fullProgram, results] of cases) {
      const s = new SeasonState(idx);
      s.copyFrom(baseline);
      for (const result of results) {
        const [, away, home, winner] = /^(\w+)@(\w+) (\w+)$/.exec(result)!;
        const g = idx.teamGames[id(home!)]!.find((x) => s.result[x] === 0 && idx.away[x] === id(away!))!;
        s.apply(g, winner === 'tie' ? TIE : winner === home ? HOME_WIN : AWAY_WIN);
      }
      const model = eliminationModel(idx, s, rules, id(team), target, fullProgram);
      expect(model?.kind === 'model' && highs.solve(model.lp, { output_flag: false }).Status, `${team} ${fullProgram ? 'full' : 'smaller'} program`).toBe('Infeasible');
      const r = exactSearch(idx, s, rules, id(team), target, 'eliminated', { solver: highs, solverFirst: true, maxNodes: 2_000 });
      expect(r.found, `${team} ${target}`).toBe(false);
      expect(r.solver, `${team} proof`).toBe('infeasible');
    }
  }, 60_000);

  it("proves the 2023 Chargers out of the top seed and the 2025 Jets out of the playoffs by strength of victory, for a deep search and a list's first one (D84, D85)", () => {
    // Combinations the two lists waited on past 10 s: both programs without strength of victory have solutions, each
    // failing on it (the Chargers' in the seeding tie of division winners, the Jets' in their wild-card tie); the
    // smaller program with it has none (the Jets' only with the wild-card tie's flags and common games narrowed too).
    const cases: [number, number, string, ClinchTarget, string[]][] = [
      [2023, 14, 'lac', 'top_seed', ['ne@pit pit', 'tb@atl atl', 'det@chi det', 'ind@cin cin', 'jax@cle tie', 'car@no no', 'hou@nyj hou', 'lar@bal lar', 'min@lv tie', 'buf@kc kc', 'den@lac tie', 'ten@mia ten']],
      [2025, 13, 'nyj', 'playoffs', ['kc@dal kc', 'cin@bal cin', 'sf@cle tie', 'jax@ten ten', 'hou@ind ind', 'no@mia mia', 'atl@nyj atl', 'min@sea min', 'buf@pit tie', 'lv@lac lac', 'nyg@ne tie']],
    ];
    for (const [season, week, team, target, results] of cases) {
      const full = JSON.parse(readFileSync(fileURLToPath(new URL(`../fixtures/nfl/golden/${season}.input.json`, import.meta.url)), 'utf8')) as StandingsInput;
      const opener = Math.min(...full.games.map((g) => Date.parse(g.start!)));
      const input: StandingsInput = {
        ...full,
        games: full.games.map((g) => (weekOf(opener, Date.parse(g.start!)) < week ? g : { ...g, status: 'scheduled' as const, home_score: null, away_score: null })),
      };
      const { idx, baseline, rules } = prepareSeason(input);
      const id = (ab: string) => idx.teamIndex.get(`nfl-${ab}`)!;
      const s = new SeasonState(idx);
      s.copyFrom(baseline);
      for (const result of results) {
        const [, away, home, winner] = /^(\w+)@(\w+) (\w+)$/.exec(result)!;
        const g = idx.teamGames[id(home!)]!.find((x) => s.result[x] === 0 && idx.away[x] === id(away!))!;
        s.apply(g, winner === 'tie' ? TIE : winner === home ? HOME_WIN : AWAY_WIN);
      }
      const status = (fullProgram: boolean, withSov: boolean) => {
        const model = eliminationModel(idx, s, rules, id(team), target, fullProgram, withSov);
        return model?.kind === 'model' ? highs.solve(model.lp, { output_flag: false }).Status : model?.kind;
      };
      expect(status(true, false), `${team}: the full program`).toBe('Optimal');
      expect(status(false, true), `${team}: the smaller program with strength of victory`).toBe('Infeasible');
      // A search asks those programs only when it refines deeply, is a list's first search on a cube (D85) or asks the
      // program first, and the first two only after the others and the first round of turns: 40,000 nodes run out in
      // that round (Codex's D84 review: a version asking them straight after the others passed the earlier form of this
      // test).
      const asked: boolean[] = [];
      const recording: IntegerSolver = {
        solve(lp, options) {
          asked.push(/\n (ts|wc)sov_/.test(lp));
          return highs.solve(lp, options);
        },
      };
      const search = (maxNodes: number, opts: { refineDepth?: number; strengthOfVictory?: boolean } = {}) => {
        asked.length = 0;
        return exactSearch(idx, s, rules, id(team), target, 'eliminated', { solver: recording, maxNodes, ...opts });
      };
      expect(search(100_000).found, `${team}: a shallow search, past its first round of turns`).not.toBe(false);
      expect(asked.length > 0 && !asked.some((x) => x), `${team}: a shallow search asks the others only`).toBe(true);
      for (const [way, opts] of [
        ['a deep search', { refineDepth: 64 }],
        ["a list's first search", { strengthOfVictory: true }],
      ] as const) {
        expect(search(40_000, opts).found, `${team}: ${way} within its first round of turns`).toBe(null);
        expect(asked.length > 0 && !asked.some((x) => x), `${team}: ${way}, the first round of turns before strength of victory`).toBe(true);
        const r = search(200_000, opts);
        expect(r.found, `${team}: ${way}`).toBe(false);
        expect(r.solver, `${team}: ${way}, proof`).toBe('infeasible');
        const first = asked.indexOf(true);
        expect(first > 0 && asked.every((x, k) => x === k >= first), `${team}: ${way}, the others, then strength of victory (${asked.join(' ')})`).toBe(true);
      }
    }
  }, 120_000);

  it('gives the check with presolve off time of its own once presolve on finds no solution, within the deadline (D83)', () => {
    // On a simulated clock, with solves that take all the time they're given (presolve on: up to 1.8 s), each saying
    // there is no solution.
    let now = 0;
    const clock = vi.spyOn(performance, 'now').mockImplementation(() => now);
    try {
      const calls: { presolve: string; limit: number; at: number }[] = [];
      const solver: IntegerSolver = {
        solve(_lp, options) {
          const limit = Number(options!.time_limit);
          calls.push({ presolve: String(options!.presolve), limit, at: now });
          now += (options!.presolve === 'on' ? Math.min(1.8, limit) : limit) * 1000;
          return { Status: 'Infeasible' };
        },
      };
      // Room to spare: the check gets its 5 s, not the 0.2 s its share of 2 s leaves.
      expect(solveModel(solver, { lp: '', games: [] }, 2, { seconds: 5, until: 60_000 })).toBe('infeasible');
      expect(calls.map((c) => c.limit)).toEqual([2, 5]);
      // Little room: never past `until`, nor less than its share.
      calls.length = 0;
      now = 0;
      expect(solveModel(solver, { lp: '', games: [] }, 2, { seconds: 5, until: 2900 })).toBe('infeasible');
      expect(calls[1]!.limit).toBeCloseTo(1.1);
      now = 0;
      calls.length = 0;
      expect(solveModel(solver, { lp: '', games: [] }, 2, { seconds: 5, until: 1000 })).toBe('infeasible');
      expect(calls[1]!.limit).toBeCloseTo(0.2);
      // The search passes its deadline (Codex's D83 review: a version granting the check time worked out before the
      // first solve ran 1.7 s past a 3 s deadline here).
      const { idx, baseline, rules } = prepareSeason(levelSeason(72, 6));
      now = 0;
      calls.length = 0;
      const r = exactSearch(idx, baseline, rules, idx.teamIndex.get('e1')!, 'playoffs', 'eliminated', { deadline: 3000, solverFirst: true, maxNodes: 2_000, solver });
      expect(r.solver).toBe('infeasible');
      expect(calls).toHaveLength(2);
      expect(now).toBeLessThanOrEqual(3000);
    } finally {
      clock.mockRestore();
    }
  });

  it('settles 2026 week-12 combinations the classic search leaves open, by the status-first search (D80)', () => {
    // Two of the combinations a week-12 scenario list waited on (Gemini's round 5): the Raiders out of the top seed,
    // and the Bucs still able to take it. Within 20,000 nodes the classic search alone settles neither (the Raiders'
    // takes it 350,000 nodes, the Bucs' over a million); the status-first search, taking turns with it, settles both.
    // At the depth a list refines a combination to once the default depth leaves its witness unverified: at the default
    // depth the exact outcomes (D82) bring the classic search to an unverified Raiders witness in 2,500 nodes.
    const input = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/2026-week12.input.json', import.meta.url)), 'utf8')) as StandingsInput;
    const { idx, baseline, rules } = prepareSeason(input);
    const id = (ab: string) => idx.teamIndex.get(`nfl-${ab}`)!;
    const cases: [string, string[], boolean][] = [
      ['lv', ['gb@lar lar', 'chi@det det', 'phi@dal dal', 'kc@buf kc', 'den@pit pit', 'nyj@mia nyj', 'no@cin cin', 'nyg@ind tie', 'ten@jax jax', 'bal@hou bal', 'ne@lac tie', 'lv@cle cle'], false],
      ['tb', ['gb@lar lar', 'chi@det chi', 'phi@dal tie', 'nyj@mia mia', 'no@cin cin', 'nyg@ind tie', 'ten@jax ten', 'bal@hou hou', 'atl@min atl', 'wsh@ari wsh', 'sea@sf sea', 'car@tb car'], true],
    ];
    for (const [team, results, reachable] of cases) {
      const s = new SeasonState(idx);
      s.copyFrom(baseline);
      for (const result of results) {
        const [, away, home, winner] = /^(\w+)@(\w+) (\w+)$/.exec(result)!;
        const g = idx.teamGames[id(home!)]!.find((x) => s.result[x] === 0 && idx.away[x] === id(away!))!;
        s.apply(g, winner === 'tie' ? TIE : winner === home ? HOME_WIN : AWAY_WIN);
      }
      const classic = exactSearch(idx, s, rules, id(team), 'top_seed', 'eliminated', { maxNodes: 20_000, fallback: false, refineDepth: 64 });
      expect(classic.found, `${team}: the classic search alone`).toBe(null);
      const r = exactSearch(idx, s, rules, id(team), 'top_seed', 'eliminated', { maxNodes: 20_000, witness: true, refineDepth: 64 });
      expect(r.found, `${team} top seed`).toBe(reachable);
      expect(r.byFallback, `${team}: by the status-first search`).toBe(true);
      if (reachable) {
        expect(r.unverified, `${team}: a real witness`).toBeFalsy();
        expect(waysUnder(idx, s, rules, r.witness!, id(team), 'top_seed'), `${team} witness`).toContain(true);
      }
    }
  }, 30_000);

  it('limits only rivals by the room they have (D72)', () => {
    // From the D72 review: e2's open game is against xe1, an NFC club. Read as if xe1 also had to stay below e1, both
    // had one point of room, so the search tried only a tie, and e1, which takes the division when xe1 wins, was
    // called eliminated.
    const input = fullScenario([
      'e1<xe1', 'e1>e3', 'e1<xs1', 'e1=xw1',
      'e2>xe2', 'e2<xn2', 'e2<xs2', '?e2>xe1',
      'e3<xe1', 'e3>xn3', 'e3=xs3',
      'xe1=xw2', 'xe1<xn2', 'xe1<xs2', 'xe1<xe2', 'xe1<xw3',
    ]);
    const { idx, baseline, rules } = prepareSeason(input);
    expect(exactSearch(idx, baseline, rules, idx.teamIndex.get('e1')!, 'division', 'eliminated').found).toBe(true);
    // xe1 winning: e1 and e3 end 1-2-1, and e1 beat e3.
    const played: StandingsInput = { ...input, games: input.games.map((g) => (g.status === 'final' ? g : { ...g, status: 'final', home_score: 10, away_score: 20 })) };
    expect(computeStandings(played).teams.find((t) => t.id === 'e1')!.division_winner).toBe(true);
  });

  it('decides every team and target once the season is over', () => {
    for (const season of [2020, 2021, 2022, 2023, 2024, 2025]) {
      const full = JSON.parse(readFileSync(fileURLToPath(new URL(`../fixtures/nfl/golden/${season}.input.json`, import.meta.url)), 'utf8')) as StandingsInput;
      const final = computeStandings(full);
      const out = computeClinch(full);
      for (const st of out.statuses) {
        const team = final.teams.find((t) => t.id === st.team)!;
        const seeds = final.seeds[team.conference]!;
        const reached = (target: ClinchTarget) => (target === 'playoffs' ? seeds.includes(st.team) : target === 'division' ? team.division_winner : seeds[0] === st.team);
        expect(st.status, `${season} ${st.team} ${st.target}`).toBe(reached(st.target) ? 'clinched' : 'eliminated');
      }
    }
  });
});

/** What the points-only check proves on its own. */
function computeConservative(idx: SeasonIndex, s: SeasonState, rules: RulesModule, team: number, target: ClinchTarget) {
  return {
    clinched: branchAndBound(buildProblem(idx, s, rules, team, target, 'clinched')).found === false,
    eliminated: branchAndBound(buildProblem(idx, s, rules, team, target, 'eliminated')).found === false,
  };
}

describe('strength of victory with games pending', () => {
  // e1 beat xe1 and n1 beat xn1. xe1 finishes 2-1 (beat xe2 and xw1). xn1 is 1-1 with a game left against xs1,
  // so n1's strength of victory ends below e1's or, if xn1 wins, level with it.
  const input = scenario(['e1>xe1', 'n1>xn1', 'xe1>xe2', 'xe1>xw1', 'xn1>xs2', '?xn1>xs1']);
  const { idx, baseline: s } = prepareSeason(input);
  const [e1, n1] = ['e1', 'n1'].map((id) => idx.teamIndex.get(id)!);
  const pending = idx.gameIndex.get(input.games.at(-1)!.id)!;
  const context = (refine: boolean, decided: number[][]): TieContext => {
    const projection: Projection = { open: true, irrelevant: () => false, refine: () => refine };
    return {
      idx, s, trace: null, label: 'test', kind: 'wild_card', divisionRank: () => 0, projection,
      resolver: {
        decide(clubs, reason) {
          expect(reason).toBe('open_games');
          decided.push(clubs);
          return clubs[0]!;
        },
      },
    };
  };

  it('asks for the game that can make the clubs level', () => {
    let thrown: unknown;
    try {
      strengthOfVictory.apply!([e1!, n1!], context(true, []));
    } catch (e) {
      thrown = e;
    }
    expect(thrown).toBeInstanceOf(NeedGames);
    expect((thrown as NeedGames).games).toEqual([pending]);
  });

  it('leaves both clubs to the resolver when not refining', () => {
    const decided: number[][] = [];
    strengthOfVictory.apply!([e1!, n1!], context(false, decided));
    expect(decided).toEqual([[e1, n1]]);
  });

  it('offers the outcomes the game allows, with what each needs, when the search chooses them (D82)', () => {
    // e1 can come out ahead alone or level with n1, never behind it; level needs xn1 to win.
    const offered: number[][][] = [];
    let asked: OpenStep | undefined;
    const projection: Projection = {
      open: true,
      irrelevant: () => false,
      refine: (_, step) => {
        asked = step;
        return false;
      },
      chooseSet: (sets) => {
        offered.push(sets);
        return sets.findIndex((set) => set.length === 2);
      },
    };
    expect(strengthOfVictory.apply!([e1!, n1!], { ...context(false, []), projection })).toEqual([e1, n1]);
    expect(offered).toEqual([[[e1], [e1, n1]]]);
    const [level, ...rest] = asked!.conditionsForSet!(1);
    expect(rest).toEqual([]);
    expect(level!.games).toEqual([pending]);
    // Met by xn1's home win (2 points), not by a tie or a loss.
    expect([0, 1, 2].map((x) => level!.coef[0]! * x >= level!.rhs)).toEqual([false, false, true]);
  });

  it('decides once the game is played', () => {
    for (const [outcome, survivors] of [[HOME_WIN, [e1, n1]], [AWAY_WIN, [e1]]] as const) {
      s.apply(pending, outcome);
      expect(strengthOfVictory.apply!([e1!, n1!], context(true, []))).toEqual(survivors);
      s.unapply(pending);
    }
  });
});
