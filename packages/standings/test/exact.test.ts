// The exact clinch search (D58, features/14 §3) against an unreduced oracle: on random seasons with a few games
// left, every completion of every open game, run through the full NFL procedure with every way the unknowable
// steps (points in simulated games, coin tosses) could break. With unlimited refinement the search must match
// the oracle exactly; with none or the default refinement every claim it makes must still hold, and so must every
// status computeClinch reports.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { computeClinch, computeStandings, prepareSeason, SeasonState, type RulesModule, type SeasonIndex, type StandingsInput } from '../src';
import { exactSearch } from '../src/clinch/exact';
import { buildProblem, CLINCH_TARGETS, type ClinchTarget } from '../src/clinch/problem';
import { branchAndBound } from '../src/clinch/solvers';
import { NeedGames, type Projection, type TieContext, type TieResolver } from '../src/core/context';
import { computeSeeding } from '../src/core/seeding';
import { strengthOfVictory } from '../src/core/steps';
import { AWAY_WIN, HOME_WIN, TIE, type Outcome } from '../src/types';
import { randomSeason, scenario } from './helpers';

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
// The last four are short seasons with many clubs level: seed 5000 is one where a team could be pruned for a level
// division rival, which the clinch-side "tiebreaks known in advance" rule must allow for.
const SEASONS = [
  ...Array.from({ length: 10 }, (_, i) => ({ seed: 2000 + i, perTeam: 9 + (i % 4), unplayed: 5 + (i % 3), nfc: 0, same: 0.75 })),
  ...Array.from({ length: 6 }, (_, i) => ({ seed: 3000 + i, perTeam: 4 + (i % 2), unplayed: 5, nfc: 4, same: 0.15 })),
  ...Array.from({ length: 4 }, (_, i) => ({ seed: 5000 + i, perTeam: 6, unplayed: 6, nfc: 0, same: 0.6 })),
];
// Across all seasons: claims the points-only check can't make, and branchings asked for by strength of victory or schedule.
const totals = { tiebreakOnly: 0, refinements: 0 };
let witnesses = 0;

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

describe('exact clinch search', () => {
  it.each(SEASONS)('matches the unreduced oracle (seed $seed, $unplayed AFC and $nfc NFC open games)', ({ seed, perTeam, unplayed, nfc, same }) => {
    const input = randomSeason(seed, perTeam, unplayed, nfc, same);
    const { idx, baseline, rules } = prepareSeason(input);
    const possible = oracle(input);
    for (const team of idx.confTeams[idx.conferenceNames.indexOf('AFC')]!) {
      for (const target of CLINCH_TARGETS) {
        const p = possible.get(`${team}|${target}`)!;
        const label = `${idx.teamIds[team]} ${target} (seed ${seed})`;
        const search = (question: 'clinched' | 'eliminated', winsOut = false, refineDepth = Infinity) => {
          const r = exactSearch(idx, baseline, rules, team, target, question, { winsOut, refineDepth });
          totals.refinements += r.needs;
          return r.found;
        };
        expect(search('clinched'), `${label}: a world where it misses`).toBe(p.miss);
        expect(search('eliminated'), `${label}: a world where it makes it`).toBe(p.make);
        expect(search('clinched', true), `${label}: a miss while winning out`).toBe(p.missWinningOut);
        // Every way the unknowable steps go (clinching scenarios rule cubes out with this).
        const sure = (question: 'clinched' | 'eliminated') => exactSearch(idx, baseline, rules, team, target, question, { refineDepth: Infinity, allTies: true }).found;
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
  });

  it('exercised claims only tiebreakers can make, and strength-of-victory refinement', () => {
    expect(totals.tiebreakOnly).toBeGreaterThan(10);
    expect(totals.refinements).toBeGreaterThan(0);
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

  it('decides once the game is played', () => {
    for (const [outcome, survivors] of [[HOME_WIN, [e1, n1]], [AWAY_WIN, [e1]]] as const) {
      s.apply(pending, outcome);
      expect(strengthOfVictory.apply!([e1!, n1!], context(true, []))).toEqual(survivors);
      s.unapply(pending);
    }
  });
});
