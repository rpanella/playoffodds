// The clinch spike's correctness checks (features/14 §4): on random 32-team seasons with a few games left,
// the reduced searches (brute force, branch-and-bound, HiGHS) agree with an unreduced brute force over
// every remaining game, and every clinched or eliminated result holds under the real tiebreakers.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import highsLoader from 'highs';
import { beforeAll, describe, expect, it } from 'vitest';
import { CLINCH_METHOD, computeClinch, computeStandings, prepareSeason, replayClinches, reproveClaims, weekOf, type FirstClinch, type GameInput, type IntegerSolver, type StandingsInput } from '../src';
import { buildProblem, CLINCH_TARGETS, goal, type ClinchProblem, type ClinchQuestion, type ClinchTarget } from '../src/clinch/problem';
import { exactSearch } from '../src/clinch/exact';
import { branchAndBound, bruteForce, integerProgram, stayBelowTight, type LpSolver } from '../src/clinch/solvers';
import { divisionalSeason, levelSeason, randomSeason, rng } from './helpers';

let highs: LpSolver;
beforeAll(async () => {
  highs = (await highsLoader()) as unknown as LpSolver;
});

/**
 * Unreduced oracle: over every completion of every remaining game, does a witness exist? With `winsOut`,
 * the team's own games are fixed as wins first (controls its own destiny).
 */
function oracle(input: StandingsInput, team: number, target: ClinchTarget, question: ClinchQuestion, winsOut = false): boolean {
  const { idx, baseline: s, rules } = prepareSeason(input);
  const mode = question === 'clinched' ? 'miss' : 'make';
  const conf = idx.confOf[team]!;
  const others = idx.confTeams[conf]!.filter((i) => i !== team && (target !== 'division' || idx.divOf[i] === idx.divOf[team]));
  const divIds = [...new Set(others.map((i) => idx.divOf[i]!))];
  const points = idx.teamIds.map((_, i) => 2 * s.w[i]! + s.t[i]!);
  const ownGame = (g: number) => idx.home[g] === team || idx.away[g] === team;
  const open = idx.gameIds.map((_, g) => g).filter((g) => s.result[g] === 0 && !(winsOut && ownGame(g)));
  if (winsOut) points[team]! += 2 * idx.teamGames[team]!.filter((g) => s.result[g] === 0).length;
  const games = idx.teamIds.map((_, i) => idx.teamGames[i]!.length);
  const pr: ClinchProblem = {
    target, mode, levelCounts: mode === 'miss', wildCards: rules.format.wildCards, teamPoints: 0, teamGames: games[team]!,
    points: others.map(() => 0), games: others.map((i) => games[i]!), division: others.map((i) => divIds.indexOf(idx.divOf[i]!)),
    rival: others.map((i) => idx.divOf[i] === idx.divOf[team]), divisions: divIds.length, branch: [], teams: others,
  };
  const rec = (k: number): boolean => {
    if (k === open.length) {
      const y = others.map((i) => {
        const lhs = points[i]! * games[team]!;
        const rhs = points[team]! * games[i]!;
        return mode === 'miss' ? lhs >= rhs : lhs > rhs;
      });
      return goal(pr, y);
    }
    const g = open[k]!;
    const h = idx.home[g]!;
    const a = idx.away[g]!;
    for (const [dh, da] of [[2, 0], [0, 2], [1, 1]] as const) {
      points[h]! += dh;
      points[a]! += da;
      const hit = rec(k + 1);
      points[h]! -= dh;
      points[a]! -= da;
      if (hit) return true;
    }
    return false;
  };
  return rec(0);
}

/** A golden season as of the last kickoff slot of `week` (weeks as the replay counts them). */
function weekEnd(season: number, week: number): StandingsInput {
  const full = JSON.parse(readFileSync(fileURLToPath(new URL(`../fixtures/nfl/golden/${season}.input.json`, import.meta.url)), 'utf8')) as StandingsInput;
  const starts = full.games.map((g) => Date.parse(g.start!)).sort((a, b) => a - b);
  const t = starts.filter((x) => weekOf(starts[0]!, x) === week).at(-1)!;
  return { ...full, games: full.games.map((g) => (Date.parse(g.start!) <= t ? g : { ...g, status: 'scheduled' as const, home_score: null, away_score: null })) };
}

/** Node budget per exact search in the real-season replays: the same claims on any machine, in reasonable time. */
const EXACT_NODES = 30_000;
/** The real-season replays take tens of seconds each. */
const REPLAY_TIMEOUT = 300_000;

const SEASONS = Array.from({ length: 12 }, (_, i) => ({ seed: 1000 + i, perTeam: 10 + (i % 4), unplayed: 6 + (i % 4) }));

describe('clinch searches', () => {
  it.each(SEASONS)('agree with the unreduced brute force (seed $seed, $unplayed open games)', ({ seed, perTeam, unplayed }) => {
    const input = randomSeason(seed, perTeam, unplayed);
    const { idx, baseline: s, rules } = prepareSeason(input);
    let proven = 0;
    for (const team of idx.confTeams[idx.conferenceNames.indexOf('AFC')]!) {
      for (const target of CLINCH_TARGETS) {
        for (const question of ['clinched', 'eliminated'] as const) {
          const expected = oracle(input, team, target, question);
          const pr = buildProblem(idx, s, rules, team, target, question);
          const label = `${idx.teamIds[team]} ${target} ${question}`;
          expect(bruteForce(pr).found, `${label} reduced brute force`).toBe(expected);
          expect(branchAndBound(pr).found, `${label} branch-and-bound`).toBe(expected);
          expect(integerProgram(pr, highs).found, `${label} integer program`).toBe(expected);
          if (!expected) proven++;
          if (question === 'clinched') {
            const destiny = buildProblem(idx, s, rules, team, target, question, true);
            expect(branchAndBound(destiny).found, `${label} if it wins out`).toBe(oracle(input, team, target, question, true));
          }
        }
      }
    }
    expect(proven).toBeGreaterThan(0); // the seasons should produce some clinches or eliminations
  });

  it.each([2020, 2021, 2022, 2023, 2024, 2025])('%i, replayed week by week: every claim holds in the final standings', (season) => {
    const full = JSON.parse(readFileSync(fileURLToPath(new URL(`../fixtures/nfl/golden/${season}.input.json`, import.meta.url)), 'utf8')) as StandingsInput;
    const final = computeStandings(full);
    const finalSeeds = Object.values(final.seeds);
    const reached = (id: string, target: ClinchTarget) => target === 'playoffs'
      ? finalSeeds.some((s) => s.includes(id))
      : target === 'division' ? final.teams.find((t) => t.id === id)!.division_winner : finalSeeds.some((s) => s[0] === id);
    const starts = full.games.map((g) => Date.parse(g.start!)).sort((a, b) => a - b);
    let claims = 0;
    let exactClaims = 0;
    // One state per week, cut on the Wednesday after each week's games (six days after the Thursday opener).
    for (let cutoff = starts[0]! + 6 * 86_400_000; cutoff < starts.at(-1)!; cutoff += 7 * 86_400_000) {
      const input: StandingsInput = {
        ...full,
        games: full.games.map((g) => (Date.parse(g.start!) < cutoff ? g : { ...g, status: 'scheduled' as const, home_score: null, away_score: null })),
      };
      const { idx, baseline: s, rules } = prepareSeason(input);
      for (let team = 0; team < idx.teamIds.length; team++) {
        for (const target of CLINCH_TARGETS) {
          for (const question of ['clinched', 'eliminated'] as const) {
            if (branchAndBound(buildProblem(idx, s, rules, team, target, question)).found !== false) continue;
            claims++;
            const id = idx.teamIds[team]!;
            expect(reached(id, target), `${id} ${target} ${question} as of ${new Date(cutoff).toISOString().slice(0, 10)}`).toBe(question === 'clinched');
          }
        }
      }
      // The exact search's claims too, with a node budget so every machine checks the same claims.
      for (const st of computeClinch(input, { destiny: false, timeLimitMs: 1e9, totalTimeLimitMs: Infinity, maxNodes: EXACT_NODES }).statuses) {
        if (st.status === 'alive') continue;
        exactClaims++;
        expect(reached(st.team, st.target), `${st.team} ${st.target} ${st.status} (exact) as of ${new Date(cutoff).toISOString().slice(0, 10)}`).toBe(st.status === 'clinched');
      }
    }
    expect(claims).toBeGreaterThan(100);
    expect(exactClaims).toBeGreaterThan(claims);
  }, REPLAY_TIMEOUT);

  it('computeClinch reports 2020 after week 14 consistently', () => {
    const full = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/golden/2020.input.json', import.meta.url)), 'utf8')) as StandingsInput;
    const starts = full.games.map((g) => Date.parse(g.start!)).sort((a, b) => a - b);
    const cutoff = starts[0]! + (7 * 14 - 1) * 86_400_000; // the Wednesday after week 14
    const out = computeClinch({ ...full, games: full.games.map((g) => (Date.parse(g.start!) < cutoff ? g : { ...g, status: 'scheduled' as const, home_score: null, away_score: null })) });

    expect(out).toMatchObject({ schema: 'clinch-output/1', rules_id: 'nfl@2020', method: CLINCH_METHOD, targets: ['playoffs', 'division', 'top_seed'] });
    expect(out.statuses).toHaveLength(32 * 3);
    const status = (team: string, target: ClinchTarget) => out.statuses.find((x) => x.team === team && x.target === target)!;
    expect(status('nfl-kc', 'division').status).toBe('clinched');
    expect(status('nfl-gb', 'division').status).toBe('clinched');
    expect(status('nfl-no', 'playoffs').status).toBe('clinched');
    expect(status('nfl-nyj', 'playoffs').status).toBe('eliminated'); // 0-13
    for (const team of new Set(out.statuses.map((x) => x.team))) {
      const [po, div, top] = (['playoffs', 'division', 'top_seed'] as const).map((t) => status(team, t));
      if (div!.status === 'clinched' || top!.status === 'clinched') expect(po!.status).toBe('clinched');
      if (po!.status === 'eliminated') expect([div!.status, top!.status]).toEqual(['eliminated', 'eliminated']);
      // Winning out to the division wins out to the playoffs.
      if (div!.controls_destiny && po!.status === 'alive') expect(po!.controls_destiny, team).toBe(true);
      for (const x of [po!, div!, top!]) {
        // Destiny is reported for alive teams only, and only a timed-out search leaves it undecided.
        if (x.status !== 'alive') expect(x.controls_destiny, `${team} ${x.target} ${x.status}`).toBeNull();
        else if (x.controls_destiny === null) expect(x.timed_out, `${team} ${x.target}`).toBe(true);
      }
    }
    expect(out.statuses.some((x) => x.status === 'alive' && x.controls_destiny)).toBe(true);
  }, REPLAY_TIMEOUT);

  it('takes a playoff spot from a division title (2024 BUF after week 13)', () => {
    // The playoff search alone doesn't finish in 10 minutes (wild-card races all over the AFC); the division
    // search proves the title in 17 steps, and a division winner makes the playoffs.
    const out = computeClinch(weekEnd(2024, 13), { destiny: false, timeLimitMs: 1e9, totalTimeLimitMs: Infinity, maxNodes: EXACT_NODES });
    const buf = out.statuses.filter((x) => x.team === 'nfl-buf');
    expect(buf.find((x) => x.target === 'division')).toMatchObject({ status: 'clinched', timed_out: false });
    expect(buf.find((x) => x.target === 'playoffs')).toMatchObject({ status: 'clinched', timed_out: false });
  }, REPLAY_TIMEOUT);

  it('gives searches the first pass leaves open a second, longer one', () => {
    const input = weekEnd(2020, 14);
    // A first pass with no time stops every search after its first steps; alone it leaves statuses open.
    expect(computeClinch(input, { destiny: false, firstPassTimeLimitMs: 0, timeLimitMs: 0 }).statuses.some((x) => x.timed_out)).toBe(true);
    const twoPass = computeClinch(input, { destiny: false, firstPassTimeLimitMs: 0, timeLimitMs: 1e9, totalTimeLimitMs: Infinity });
    const unlimited = computeClinch(input, { destiny: false, timeLimitMs: 1e9, totalTimeLimitMs: Infinity, maxNodes: Infinity });
    expect(twoPass.statuses.some((x) => x.timed_out)).toBe(false);
    expect(twoPass.statuses).toEqual(unlimited.statuses);
  }, REPLAY_TIMEOUT);

  it('marks the clinches the integer program proved, which the search alone confirms (D78)', () => {
    // A season heavy on ties: playoff clinches the search's restarts leave open, proved by the integer program.
    const input = divisionalSeason(70002, 8, 8, 0.15, 0);
    const out = computeClinch(input, { destiny: false, solver: highs as unknown as IntegerSolver, maxNodes: 200 });
    const bySolver = out.statuses.filter((x) => x.by_solver);
    expect(bySolver.filter((x) => x.status === 'clinched').length).toBeGreaterThan(0);
    const question = (status: string) => (status === 'clinched' ? ('clinched' as const) : ('eliminated' as const));
    const checked = reproveClaims(input, bySolver.map((x) => ({ team: x.team, target: x.target, question: question(x.status) })));
    expect(checked.results.map((r) => r.answer)).toEqual(bySolver.map(() => 'confirmed'));
  });

  it('carries a solver clinch to the clinches it implies (D78)', () => {
    // A stand-in solver with no solution only for the top-seed clinch question, and searches of one node: each
    // top-seed clinch rests on it, and so does each division or playoff clinch it implies that the search alone
    // doesn't settle (one the search settles rests on the search).
    const topSeedOnly: IntegerSolver = { solve: (lp) => ({ Status: lp.includes('miss_top') ? 'Infeasible' : 'Time limit reached' }) };
    const input = divisionalSeason(90003, 10, 5, 0.02, 0);
    const out = computeClinch(input, { destiny: false, solver: topSeedOnly, maxNodes: 1 });
    const plain = computeClinch(input, { destiny: false, maxNodes: 1 });
    const of = (statuses: typeof out.statuses, team: string, target: string) => statuses.find((x) => x.team === team && x.target === target)!;
    const teams = out.statuses.filter((x) => x.target === 'top_seed' && x.status === 'clinched' && x.by_solver).map((x) => x.team);
    let carried = 0;
    for (const team of teams) {
      for (const target of ['division', 'playoffs']) {
        const own = of(plain.statuses, team, target).status === 'clinched';
        if (!own) carried++;
        expect(of(out.statuses, team, target), `${team} ${target}`).toMatchObject({ status: 'clinched', by_solver: !own });
      }
    }
    expect(carried).toBeGreaterThan(0);
    expect(carried).toBeLessThan(2 * teams.length);
  });

  it('marks the division eliminations the leaf integer program proved, and the top-seed eliminations they imply (D82)', () => {
    // From Codex's D82 review: n1, sure of a playoff spot, is out of its division by the integer program at a leaf of
    // the search. Before, only the playoff elimination's mark reached the division, as the main program doesn't answer
    // division questions; the search alone confirms the claim.
    const input = levelSeason(47, 5);
    const out = computeClinch(input, { destiny: false, solver: highs as unknown as IntegerSolver, maxNodes: 100_000 });
    const of = (target: string) => out.statuses.find((x) => x.team === 'n1' && x.target === target)!;
    expect(of('playoffs').status).toBe('clinched');
    expect(of('division')).toMatchObject({ status: 'eliminated', by_solver: true });
    expect(of('top_seed')).toMatchObject({ status: 'eliminated', by_solver: true });
    expect(reproveClaims(input, [{ team: 'n1', target: 'division', question: 'eliminated' }]).results[0]!.answer).toBe('confirmed');
  });

  it('leaves the leaf integer program out of "controls its own destiny" (D82)', () => {
    // From Codex's D82 review: a destiny answer carries no solver mark for the background proof to find, so the
    // program doesn't answer one (as the main program doesn't). Here it would have settled e1's playoff spot winning
    // out; the search alone does (every completion with e1 winning out puts it in, Codex's exhaustive check found).
    const input = levelSeason(72, 6);
    const { idx, baseline, rules } = prepareSeason(input);
    const e1 = idx.teamIndex.get('e1')!;
    const r = exactSearch(idx, baseline, rules, e1, 'playoffs', 'clinched', { winsOut: true, solver: highs as unknown as IntegerSolver, maxNodes: 100_000 });
    expect(r.found).toBe(false);
    expect(r.solver).toBeUndefined();
  });

  it('claims nothing once the run is out of time', () => {
    // Week 14 has plenty of clinched and eliminated teams; a search that never runs must not count as a proof.
    const out = computeClinch(weekEnd(2020, 14), { totalTimeLimitMs: 0 });
    expect(out.statuses.every((x) => x.status === 'alive' && x.timed_out && x.controls_destiny === null)).toBe(true);
  });

  it('is never ahead of the league, on official clinch dates for 2020-2025', () => {
    const official = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/clinch-official/2020-2025.json', import.meta.url)), 'utf8')) as {
      seasons: Record<string, { team_id: string; type: FirstClinch['type']; after_week: number }[]>;
    };
    let sameWeek = 0, total = 0, unproven = 0;
    for (const [season, list] of Object.entries(official.seasons)) {
      const full = JSON.parse(readFileSync(fileURLToPath(new URL(`../fixtures/nfl/golden/${season}.input.json`, import.meta.url)), 'utf8')) as StandingsInput;
      const ours = new Map(replayClinches(full, { timeLimitMs: 1e9, maxNodes: EXACT_NODES, weekly: true }).map((c) => [`${c.team}|${c.type}`, c]));
      const theirs = new Set(list.map((o) => `${o.team_id}|${o.type}`));
      for (const o of list) {
        const c = ours.get(`${o.team_id}|${o.type}`);
        total++;
        if (!c) {
          unproven++; // only possible if a coin toss or net touchdowns decided it
          continue;
        }
        expect(c.after_week, `${season} ${o.team_id} ${o.type}`).toBeGreaterThanOrEqual(o.after_week);
        if (c.after_week === o.after_week) sameWeek++;
      }
      for (const key of ours.keys()) expect(theirs.has(key), `${season} ${key} proven by us but not official`).toBe(true);
      // Clinched by the cancellation of BUF–CIN, which the league dates to the game's week; the slot says so.
      if (season === '2022') expect(ours.get('nfl-cin|division')).toMatchObject({ after_week: 17, after_games: ['nfl-buf@nfl-cin (canceled)'] });
    }
    // 2026-11-22 baseline with the test's node budget: 245 of 252 in the same week (178 before exact tiebreaks;
    // all 252 with production's time limits). A drop means the check got later; a rise is welcome.
    expect(sameWeek).toBeGreaterThanOrEqual(245);
    expect(total).toBe(252);
    expect(unproven).toBe(0);
  }, REPLAY_TIMEOUT);

  it('answers division and top-seed eliminations by flow, as brute force does', () => {
    // Random problems where no club may count, with ties either way and tiebreakers settled for some clubs.
    const r = rng(77);
    const int = (lo: number, hi: number) => lo + Math.floor(r() * (hi - lo + 1));
    const answers = new Set<boolean>();
    for (let trial = 0; trial < 2000; trial++) {
      const n = int(2, 7);
      const branch: [number, number][] = [];
      for (let g = int(0, 9); g > 0; g--) {
        const h = int(0, n - 1);
        const a = (h + int(1, n - 1)) % n;
        branch.push([h, a]);
      }
      const teamGames = int(14, 17);
      const pr: ClinchProblem = {
        target: r() < 0.5 ? 'division' : 'top_seed',
        mode: 'make',
        levelCounts: r() < 0.5,
        ...(r() < 0.3 ? { level: Array.from({ length: n }, () => r() < 0.5) } : {}),
        wildCards: 3,
        teamPoints: int(10, 24),
        teamGames,
        points: Array.from({ length: n }, () => int(4, 22)),
        games: Array.from({ length: n }, () => int(teamGames - 1, 17)),
        division: Array.from({ length: n }, () => 0),
        rival: Array.from({ length: n }, () => true),
        divisions: 1,
        branch,
        teams: Array.from({ length: n }, (_, k) => k),
      };
      const expected = bruteForce(pr).found;
      answers.add(expected!);
      expect(branchAndBound(pr).found, JSON.stringify(pr)).toBe(expected);
    }
    expect([...answers].sort()).toEqual([false, true]);
  });

  it('finds the clubs that end at their most in every way no club counts, as brute force does (D72)', () => {
    // Every way the branching games can end, keeping each club within its room: a club is tight when it ends at
    // exactly its most points in all of them; with none, some club must count and stayBelowTight returns null.
    const r = rng(72);
    const int = (lo: number, hi: number) => lo + Math.floor(r() * (hi - lo + 1));
    let tightSeen = 0;
    let looseSeen = 0;
    for (let trial = 0; trial < 2000; trial++) {
      const n = int(2, 6);
      const branch: [number, number][] = [];
      for (let g = int(1, 8); g > 0; g--) {
        const h = int(0, n - 1);
        branch.push([h, (h + int(1, n - 1)) % n]);
      }
      // Rooms of 0 to 4 points, so many problems are just feasible.
      const room = Array.from({ length: n }, () => int(0, 4));
      const pr: ClinchProblem = {
        target: 'top_seed',
        mode: 'make',
        levelCounts: false,
        wildCards: 3,
        teamPoints: 16,
        teamGames: 16,
        points: room.map((x) => 16 - x),
        games: Array.from({ length: n }, () => 16),
        division: Array.from({ length: n }, () => 0),
        rival: Array.from({ length: n }, () => true),
        divisions: 1,
        branch,
        teams: Array.from({ length: n }, (_, k) => k),
      };
      const always = Array.from({ length: n }, () => true);
      let feasible = false;
      const taken = new Int32Array(n);
      const rec = (g: number) => {
        if (g === branch.length) {
          feasible = true;
          for (let k = 0; k < n; k++) if (taken[k] !== room[k]) always[k] = false;
          return;
        }
        const [h, a] = branch[g]!;
        for (const [dh, da] of [[2, 0], [0, 2], [1, 1]] as const) {
          if (taken[h]! + dh > room[h]! || taken[a]! + da > room[a]!) continue;
          taken[h]! += dh;
          taken[a]! += da;
          rec(g + 1);
          taken[h]! -= dh;
          taken[a]! -= da;
        }
      };
      rec(0);
      const tight = stayBelowTight(pr);
      const label = JSON.stringify({ room, branch });
      expect(tight !== null, label).toBe(feasible);
      if (!tight) continue;
      expect([...tight].map((x) => x === 1), label).toEqual(always);
      tightSeen += tight.filter((x) => x === 1).length;
      looseSeen += tight.filter((x) => x === 0).length;
    }
    expect(tightSeen).toBeGreaterThan(500);
    expect(looseSeen).toBeGreaterThan(500);
  });

  it('answers every mode and target with games set by dominance, as brute force does', () => {
    // Random problems over several divisions (a division question's contenders are the team's rivals only). Giving a
    // settled club's opponent the wrong result, the one that hurts the search, fails here (D69).
    const r = rng(91);
    const int = (lo: number, hi: number) => lo + Math.floor(r() * (hi - lo + 1));
    const answers = new Set<string>();
    for (let trial = 0; trial < 3000; trial++) {
      const n = int(2, 9);
      const target = (['playoffs', 'division', 'top_seed'] as const)[int(0, 2)];
      const mode = r() < 0.5 ? 'miss' : 'make';
      const divisions = target === 'division' ? 1 : int(1, 4);
      const division = Array.from({ length: n }, () => int(0, divisions - 1));
      const branch: [number, number][] = [];
      for (let g = int(0, 9); g > 0; g--) {
        const h = int(0, n - 1);
        branch.push([h, (h + int(1, n - 1)) % n]);
      }
      const teamGames = int(14, 17);
      const pr: ClinchProblem = {
        target,
        mode,
        levelCounts: r() < 0.5,
        ...(r() < 0.3 ? { level: Array.from({ length: n }, () => r() < 0.5) } : {}),
        wildCards: int(1, 3),
        teamPoints: int(10, 24),
        teamGames,
        points: Array.from({ length: n }, () => int(4, 22)),
        games: Array.from({ length: n }, () => int(teamGames - 1, 17)),
        division,
        rival: division.map((d) => d === 0),
        divisions,
        branch,
        teams: Array.from({ length: n }, (_, k) => k),
      };
      const expected = bruteForce(pr).found;
      answers.add(`${mode} ${target} ${expected}`);
      expect(branchAndBound(pr).found, JSON.stringify(pr)).toBe(expected);
    }
    expect(answers.size).toBe(12);
  });

  it('never contradicts the real tiebreakers', () => {
    for (const { seed, perTeam, unplayed } of SEASONS) {
      const input = randomSeason(seed, perTeam, unplayed);
      const { idx, baseline: s, rules } = prepareSeason(input);
      const afc = idx.confTeams[idx.conferenceNames.indexOf('AFC')]!;
      const claims: { team: string; target: ClinchTarget; clinched: boolean }[] = [];
      for (const team of afc) {
        for (const target of CLINCH_TARGETS) {
          for (const question of ['clinched', 'eliminated'] as const) {
            if (branchAndBound(buildProblem(idx, s, rules, team, target, question)).found === false) {
              claims.push({ team: idx.teamIds[team]!, target, clinched: question === 'clinched' });
            }
          }
        }
      }
      // Random completions with random scores, through the full NFL procedure.
      const r = rng(seed * 7);
      for (let trial = 0; trial < 40; trial++) {
        const done: StandingsInput = {
          ...input,
          games: input.games.map((g) => {
            if (g.status !== 'scheduled') return g;
            const u = r();
            const [hs, as] = u < 0.05 ? [20, 20] : u < 0.5 ? [10 + Math.floor(r() * 30), 3 + Math.floor(r() * 7)] : [3 + Math.floor(r() * 7), 10 + Math.floor(r() * 30)];
            return { ...g, status: 'final' as const, home_score: hs, away_score: as };
          }),
        };
        const out = computeStandings(done);
        const seeds = out.seeds.AFC!;
        for (const c of claims) {
          const standing = out.teams.find((t) => t.id === c.team)!;
          const reached = c.target === 'playoffs' ? seeds.includes(c.team) : c.target === 'division' ? standing.division_winner : seeds[0] === c.team;
          expect(reached, `${c.team} ${c.target} ${c.clinched ? 'clinched' : 'eliminated'} (seed ${seed}, trial ${trial})`).toBe(c.clinched);
        }
      }
    }
  });
});
