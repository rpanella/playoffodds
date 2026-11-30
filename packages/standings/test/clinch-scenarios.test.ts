// Clinching scenarios (features/14 §5) against an unreduced oracle: on random seasons with a few games this week
// and a few later, every combination of this week's results, each judged over every completion of the later games
// and every way the unknowable steps could break. Every alternative must decide what it claims, a complete list
// must cover every combination that does, and no alternative may be wider or shorter and still decide it.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import highsLoader from 'highs';
import { describe, expect, it } from 'vitest';
import { computeClinch, computeScenarios, InputError, prepareSeason, SeasonState, weekOf, type Scenario, type ScenariosOutput, type StandingsInput } from '../src';
import { ANY, covers, irredundant, primeImplicants, type Cube } from '../src/clinch/implicants';
import type { IntegerSolver } from '../src/clinch/milp';
import { CLINCH_TARGETS, type ClinchTarget } from '../src/clinch/problem';
import type { TieResolver } from '../src/core/context';
import { computeSeeding } from '../src/core/seeding';
import { AWAY_WIN, HOME_WIN, TIE, type Outcome } from '../src/types';
import { randomSeason } from './helpers';

/**
 * A random season with `now` of its open games this week (week 2) and the rest later (week 3). With two or fewer
 * this week, the scenarios are week 3's, over every open game (those of week 2 carried).
 */
function season(seed: number, perTeam: number, unplayed: number, nfc: number, same: number, now: number): StandingsInput {
  const input = randomSeason(seed, perTeam, unplayed, nfc, same);
  let k = 0;
  for (const g of input.games) g.week = g.status === 'final' ? 1 : k++ < now ? 2 : 3;
  return input;
}

/**
 * Per team and target, per combination of this week's results (base 3 over `week`, in the scenarios' order):
 * whether it reaches the target in every completion and every way the unknowable steps go (it clinches), and
 * whether it misses in every one (it's eliminated).
 */
function oracle(input: StandingsInput, week: readonly string[]) {
  const { idx, baseline, rules } = prepareSeason(input);
  const s = new SeasonState(idx);
  s.copyFrom(baseline);
  const now = week.map((id) => idx.gameIndex.get(id)!);
  const later: number[] = [];
  for (let g = 0; g < idx.gameIds.length; g++) if (s.result[g] === 0 && !now.includes(g)) later.push(g);
  const combos = 3 ** now.length;
  // everReached / everMissed per team, target and combination.
  const reached = new Map<string, Uint8Array>();
  const missed = new Map<string, Uint8Array>();
  for (let t = 0; t < s.n; t++) {
    for (const target of CLINCH_TARGETS) {
      reached.set(`${t}|${target}`, new Uint8Array(combos));
      missed.set(`${t}|${target}`, new Uint8Array(combos));
    }
  }
  const judge = (combo: number) => {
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
      for (let t = 0; t < s.n; t++) {
        const conf = seeds[idx.confOf[t]!]!;
        for (const target of CLINCH_TARGETS) {
          const yes = target === 'playoffs' ? conf.includes(t) : target === 'division' ? divisionWinner[t] === 1 : conf[0] === t;
          (yes ? reached : missed).get(`${t}|${target}`)![combo] = 1;
        }
      }
      choices.length = depth;
      while (choices.length > 0 && choices.at(-1)!.pick === choices.at(-1)!.arity - 1) choices.pop();
      if (choices.length === 0) return;
      choices.at(-1)!.pick++;
    }
  };
  const outcomes: Outcome[] = [HOME_WIN, AWAY_WIN, TIE];
  const rec = (games: number[], k: number, done: () => void) => {
    if (k === games.length) return done();
    for (const o of outcomes) {
      s.apply(games[k]!, o);
      rec(games, k + 1, done);
      s.unapply(games[k]!);
    }
  };
  // Combination index: digit v (base 3) is game v's result (0 home, 1 away, 2 tie).
  const comboOf = () => now.reduce((n, g, v) => n + (s.result[g]! - 1) * 3 ** v, 0);
  rec(now, 0, () => {
    const combo = comboOf();
    rec(later, 0, () => judge(combo));
  });
  return {
    idx,
    decides: (team: number, target: ClinchTarget, outcome: 'clinch' | 'eliminate', combo: number) =>
      outcome === 'clinch' ? missed.get(`${team}|${target}`)![combo] === 0 : reached.get(`${team}|${target}`)![combo] === 0,
    open: (team: number, target: ClinchTarget) => missed.get(`${team}|${target}`)!.some((x) => x === 1) && reached.get(`${team}|${target}`)!.some((x) => x === 1),
    combos,
  };
}

/** A list's alternatives as cubes over this week's games (bit 1 home, 2 away, 4 tie). */
function cubesOf(sc: Scenario, week: readonly string[]): Cube[] {
  const bit = { home: 1, away: 2, tie: 4 } as const;
  return sc.alternatives.map((alt) => {
    const c = new Uint8Array(week.length).fill(ANY);
    for (const cond of alt) c[week.indexOf(cond.game)] = cond.results.reduce((m, r) => m | bit[r], 0);
    return c;
  });
}

const inCube = (c: Cube, combo: number) => c.every((m, v) => (m >> (Math.floor(combo / 3 ** v) % 3)) & 1);

const SEASONS = [
  ...Array.from({ length: 8 }, (_, i) => ({ seed: 7000 + i, perTeam: 9 + (i % 4), unplayed: 6 + (i % 2), nfc: 0, same: 0.75, now: 3 + (i % 2) })),
  ...Array.from({ length: 4 }, (_, i) => ({ seed: 7100 + i, perTeam: 4 + (i % 2), unplayed: 5, nfc: 3, same: 0.15, now: 4 })),
  ...Array.from({ length: 4 }, (_, i) => ({ seed: 7200 + i, perTeam: 6, unplayed: 7, nfc: 0, same: 0.6, now: 4 })),
  ...Array.from({ length: 3 }, (_, i) => ({ seed: 7300 + i, perTeam: 8 + i, unplayed: 6, nfc: 0, same: 0.75, now: 1 + (i % 2) })),
];
const totals = { lists: 0, alternatives: 0, widened: 0, borrowed: 0 };

describe('clinching scenarios', () => {
  it.each(SEASONS)('match the unreduced oracle (seed $seed, $now of $unplayed open games in week 2)', ({ seed, perTeam, unplayed, nfc, same, now }) => {
    const input = season(seed, perTeam, unplayed, nfc, same, now);
    const out = computeScenarios(input, { maxNodes: 1_000_000, maxCubes: 100_000, diagnostics: true });
    const week = out.games;
    expect(week.length).toBe(now <= 2 ? unplayed : now);
    expect(out.carried.length).toBe(now <= 2 ? now : 0);
    for (const sc of out.scenarios) totals.borrowed += sc.borrowed!;
    const o = oracle(input, week);
    const listed = new Set(out.scenarios.map((sc) => `${sc.team}|${sc.target}|${sc.outcome}`));
    for (let team = 0; team < o.idx.teamIds.length; team++) {
      for (const target of CLINCH_TARGETS) {
        if (!o.open(team, target)) continue;
        for (const outcome of ['clinch', 'eliminate'] as const) expect(listed.has(`${o.idx.teamIds[team]}|${target}|${outcome}`), `${o.idx.teamIds[team]} ${target} listed`).toBe(true);
      }
    }
    for (const sc of out.scenarios) {
      const team = o.idx.teamIndex.get(sc.team)!;
      const label = `${sc.team} ${sc.target} ${sc.outcome} (seed ${seed})`;
      const decides = (combo: number) => o.decides(team, sc.target, sc.outcome, combo);
      const cubes = cubesOf(sc, week);
      expect(sc.complete, `${label} complete`).toBe(true);
      totals.lists++;
      totals.alternatives += cubes.length;
      for (const [k, c] of cubes.entries()) {
        for (let combo = 0; combo < o.combos; combo++) {
          if (inCube(c, combo)) expect(decides(combo), `${label}: alternative ${k} includes combination ${combo}`).toBe(true);
        }
        // Prime: widening any condition by a result (or dropping it) takes in a combination that doesn't decide it.
        for (let v = 0; v < c.length; v++) {
          for (const bit of [1, 2, 4]) {
            if (c[v]! & bit) continue;
            const wider = Uint8Array.from(c);
            wider[v] = c[v]! | bit;
            totals.widened++;
            expect([...Array(o.combos).keys()].some((combo) => inCube(wider, combo) && !decides(combo)), `${label}: alternative ${k} widens at game ${v}`).toBe(true);
          }
        }
      }
      for (let combo = 0; combo < o.combos; combo++) {
        if (decides(combo)) expect(cubes.some((c) => inCube(c, combo)), `${label}: combination ${combo} not covered`).toBe(true);
      }
      // Minimal (D70): each alternative holds a combination no other one does.
      for (const [k, c] of cubes.entries()) {
        const own = [...Array(o.combos).keys()].some((combo) => inCube(c, combo) && !cubes.some((d, j) => j !== k && inCube(d, combo)));
        expect(own, `${label}: alternative ${k} is covered by the others`).toBe(true);
      }
      // Each condition's wording matches its results.
      for (const cond of sc.alternatives.flat()) {
        const gi = input.games.find((g) => g.id === cond.game)!;
        const side = cond.team === gi.home ? 'home' : cond.team === gi.away ? 'away' : null;
        expect(side, `${label}: ${cond.team} plays in ${cond.game}`).not.toBeNull();
        const win = cond.results.includes(side!), loss = cond.results.includes(side === 'home' ? 'away' : 'home'), tie = cond.results.includes('tie');
        expect(cond.result).toBe(win && tie ? 'win_or_tie' : loss && tie ? 'loss_or_tie' : win && loss ? 'win_or_loss' : win ? 'win' : loss ? 'loss' : 'tie');
      }
    }
  });

  it('exercised lists with alternatives, some kept from a stronger list', () => {
    expect(totals.lists).toBeGreaterThan(100);
    expect(totals.alternatives).toBeGreaterThan(50);
    expect(totals.widened).toBeGreaterThan(100);
    expect(totals.borrowed).toBeGreaterThan(0);
  });

  it('drops every condition an alternative can do without, even when the list runs out first', () => {
    // A list cut short can't merge its cubes into the shortest alternatives, so each kept cube is widened as it's
    // kept. Twenty cubes per list leaves many lists incomplete, and without widening some alternatives would keep a
    // condition they can do without.
    let incomplete = 0;
    let conditions = 0;
    for (const { seed, perTeam, unplayed, nfc, same, now } of SEASONS.slice(0, 8)) {
      const input = season(seed, perTeam, unplayed, nfc, same, now);
      const out = computeScenarios(input, { maxNodes: 1_000_000, maxCubes: 20 });
      const o = oracle(input, out.games);
      for (const sc of out.scenarios) {
        if (!sc.complete) incomplete++;
        const team = o.idx.teamIndex.get(sc.team)!;
        for (const [k, c] of cubesOf(sc, out.games).entries()) {
          for (let v = 0; v < c.length; v++) {
            if (c[v] === ANY) continue;
            const wider = Uint8Array.from(c);
            wider[v] = ANY;
            conditions++;
            const label = `${sc.team} ${sc.target} ${sc.outcome} (seed ${seed}): alternative ${k} without game ${v}`;
            expect([...Array(o.combos).keys()].some((combo) => inCube(wider, combo) && !o.decides(team, sc.target, sc.outcome, combo)), label).toBe(true);
          }
        }
      }
    }
    expect(incomplete).toBeGreaterThan(10);
    expect(conditions).toBeGreaterThan(50);
  });

  it('marks a list cut short incomplete, keeping only alternatives that hold', () => {
    const input = season(7001, 10, 7, 0, 0.75, 4);
    const full = computeScenarios(input, { maxNodes: 1_000_000 });
    const cut = computeScenarios(input, { maxNodes: 1_000_000, maxCubes: 20 });
    const o = oracle(input, full.games);
    let incomplete = 0;
    for (const sc of cut.scenarios) {
      if (sc.complete) continue;
      incomplete++;
      const team = o.idx.teamIndex.get(sc.team)!;
      for (const c of cubesOf(sc, full.games)) {
        for (let combo = 0; combo < o.combos; combo++) if (inCube(c, combo)) expect(o.decides(team, sc.target, sc.outcome, combo)).toBe(true);
      }
    }
    expect(incomplete).toBeGreaterThan(0);
  });

  it('lifts the caps for a run given the time to make every list complete (D76)', () => {
    const input = season(7001, 10, 7, 0, 0.75, 4);
    const lists = (out: ReturnType<typeof computeScenarios>) => out.scenarios.map((sc) => ({ team: sc.team, target: sc.target, outcome: sc.outcome, complete: sc.complete, alternatives: sc.alternatives }));
    const full = computeScenarios(input, { maxNodes: 1_000_000 });
    const capped = computeScenarios(input, { maxNodes: 1_000_000, maxAlternatives: 1 });
    const uncapped = computeScenarios(input, { maxNodes: 1_000_000, maxAlternatives: 1, uncapped: true });
    expect(full.scenarios.some((sc) => sc.alternatives.length > 1)).toBe(true);
    expect(capped.scenarios.some((sc) => !sc.complete)).toBe(true);
    expect(lists(uncapped)).toEqual(lists(full));
  });

  it('skips targets the statuses already settle', () => {
    const input = season(7002, 11, 6, 0, 0.75, 3);
    const all = computeScenarios(input, { maxNodes: 1_000_000 });
    const { team, target } = all.scenarios[0]!;
    const out = computeScenarios(input, { maxNodes: 1_000_000, statuses: [{ team, target, status: 'clinched' }] });
    expect(out.scenarios.some((sc) => sc.team === team && sc.target === target)).toBe(false);
  });

  it('searches a target whose status timed out only on controls-own-destiny', () => {
    // Found in a review: with a 3-node budget, w4's playoff status is settled as alive but its destiny search runs
    // out, so the status reads timed_out. Its scenarios are simple: a win with an n3 win clinches, a loss or tie
    // eliminates.
    const input = randomSeason(8101, 4, 6, 0, 0.7);
    let k = 0;
    for (const g of input.games) g.week = g.status === 'final' ? 1 : k++ < 4 ? 2 : 3;
    const w4 = (statuses: { team: string; target: string }[]) => statuses.find((st) => st.team === 'w4' && st.target === 'playoffs');
    expect(w4(computeClinch(input, { maxNodes: 3, destiny: false }).statuses)).toMatchObject({ status: 'alive', timed_out: false });
    const statuses = computeClinch(input, { maxNodes: 3 }).statuses;
    expect(w4(statuses)).toMatchObject({ status: 'alive', timed_out: true });
    const out = computeScenarios(input, { maxNodes: 1_000_000, statuses });
    const words = (outcome: 'clinch' | 'eliminate') => out.scenarios.find((sc) => sc.team === 'w4' && sc.target === 'playoffs' && sc.outcome === outcome)!;
    expect(words('clinch')).toMatchObject({ complete: true, alternatives: [[{ team: 'w4', result: 'win' }, { team: 'n3', result: 'win' }]] });
    expect(words('eliminate')).toMatchObject({ complete: true, alternatives: [[{ team: 'w4', result: 'loss_or_tie' }]] });
  });

  it('takes the earliest week with a game to play, by kickoff, and needs a week on every open game', () => {
    const input = season(7003, 10, 6, 0, 0.75, 3);
    const open = input.games.filter((g) => g.status === 'scheduled');
    open.forEach((g, i) => (g.start = `2026-10-${String(10 + i).padStart(2, '0')}T17:00:00Z`));
    open[0]!.week = 3;
    open.at(-1)!.week = 2;
    open.at(-1)!.start = '2026-10-01T17:00:00Z';
    const out = computeScenarios(input, { maxNodes: 1_000_000, statuses: [] });
    expect(out.week).toBe(2);
    expect(out.games[0]).toBe(open.at(-1)!.id);
    expect(out.games).not.toContain(open[0]!.id);
    delete open[1]!.week;
    expect(() => computeScenarios(input)).toThrow(InputError);
    const over = { ...input, games: input.games.filter((g) => g.status === 'final') };
    expect(computeScenarios(over)).toMatchObject({ week: null, games: [], carried: [], scenarios: [] });
  });

  it('carries a week down to its last two games into the next one, and the last week stays alone', () => {
    const input = season(7004, 10, 6, 0, 0.75, 3);
    const open = input.games.filter((g) => g.status === 'scheduled');
    open.forEach((g, i) => (g.start = `2026-10-${String(10 + i).padStart(2, '0')}T17:00:00Z`));
    const run = () => computeScenarios(input, { maxNodes: 1_000_000, statuses: [] });
    // Three left in week 2: week 2 alone.
    expect(run()).toMatchObject({ week: 2, games: open.slice(0, 3).map((g) => g.id), carried: [] });
    // Two left (Sunday and Monday night): week 3's scenarios, those two among the games, by kickoff.
    open[0]!.week = 4;
    expect(run()).toMatchObject({ week: 3, games: open.slice(1).map((g) => g.id), carried: [open[1]!.id, open[2]!.id] });
    // Two left in the last week: nothing to carry them into.
    for (const g of open.slice(3)) g.week = 2;
    for (const g of open.slice(0, 4)) Object.assign(g, { status: 'final', home_score: 20, away_score: 17 });
    expect(run()).toMatchObject({ week: 2, games: open.slice(4).map((g) => g.id), carried: [] });
  });

  it('lists the 2024 week 18 races as the league did', () => {
    // NFL, Jan 2025: Denver clinches a playoff berth with a win or tie, or Miami and Cincinnati losses or ties;
    // Baltimore clinches the AFC North with a win or tie, or a Pittsburgh loss or tie.
    const full = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/golden/2024.input.json', import.meta.url)), 'utf8')) as StandingsInput;
    const opener = Math.min(...full.games.map((g) => Date.parse(g.start!)));
    const games = full.games.map((g) => ({ ...g, week: weekOf(opener, Date.parse(g.start!)) }));
    const input = { ...full, games: games.map((g) => (g.week < 18 ? g : { ...g, status: 'scheduled' as const, home_score: null, away_score: null })) };
    const out = computeScenarios(input, { maxNodes: 1_000_000 });
    const words = (team: string, target: ClinchTarget, outcome: 'clinch' | 'eliminate') =>
      out.scenarios.find((sc) => sc.team === team && sc.target === target && sc.outcome === outcome)!.alternatives.map((alt) => alt.map((c) => `${c.team} ${c.result}`));
    expect(words('nfl-den', 'playoffs', 'clinch')).toEqual([['nfl-den win_or_tie'], ['nfl-cin loss_or_tie', 'nfl-mia loss_or_tie']]);
    expect(words('nfl-bal', 'division', 'clinch')).toEqual([['nfl-bal win_or_tie'], ['nfl-pit loss_or_tie']]);
    expect(words('nfl-den', 'playoffs', 'eliminate')).toEqual([['nfl-den loss', 'nfl-cin win'], ['nfl-den loss', 'nfl-mia win']]);
    expect(out.scenarios.every((sc) => sc.complete)).toBe(true);
  });

  it('lists the 2025 Jets out of the playoffs if Kansas City wins, which only strength of victory proves (D85)', async () => {
    // Week 13 with all but three games played as in a combination the Jets' list waited on past 10 s (D84). In each of
    // the nine combinations with Kansas City winning at Dallas, the Jets are out only by strength of victory. A list
    // has its first search on each cube ask the programs with it; without them, this list ends incomplete.
    const highs = (await highsLoader()) as unknown as IntegerSolver;
    const full = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/golden/2025.input.json', import.meta.url)), 'utf8')) as StandingsInput;
    const opener = Math.min(...full.games.map((g) => Date.parse(g.start!)));
    const played = ['cin@bal cin', 'chi@phi phi', 'sf@cle tie', 'jax@ten ten', 'hou@ind ind', 'no@mia mia', 'atl@nyj atl', 'lar@car car', 'min@sea min', 'buf@pit tie', 'lv@lac lac', 'den@wsh den', 'nyg@ne tie'];
    const games = full.games.map((g) => {
      const week = weekOf(opener, Date.parse(g.start!));
      if (week < 13) return { ...g, week };
      const home = g.home.slice(4);
      const winner = week === 13 ? played.find((r) => r.startsWith(`${g.away.slice(4)}@${home} `))?.split(' ')[1] : undefined;
      if (winner === undefined) return { ...g, week, status: 'scheduled' as const, home_score: null, away_score: null };
      return { ...g, week, status: 'final' as const, home_score: winner === 'tie' ? 17 : winner === home ? 20 : 10, away_score: winner === 'tie' ? 17 : winner === home ? 10 : 20 };
    });
    const out = computeScenarios({ ...full, games }, { teams: ['nfl-nyj'], maxNodes: 200_000, solver: highs });
    expect(out.games).toHaveLength(3);
    const sc = out.scenarios.find((x) => x.target === 'playoffs' && x.outcome === 'eliminate')!;
    expect(sc.complete).toBe(true);
    expect(sc.by_solver).toBe(true);
    expect(sc.alternatives.map((alt) => alt.map((c) => `${c.team} ${c.result}`))).toEqual([['nfl-kc win']]);
  }, 120_000);
});

describe('earlier runs carried in (D86)', () => {
  /** The input with game `id` final: a home win, an away win or a tie by `kind`. */
  const play = (input: StandingsInput, id: string, kind: number): StandingsInput => ({
    ...input,
    games: input.games.map((g) =>
      g.id !== id ? g : { ...g, status: 'final' as const, home_score: kind % 3 === 2 ? 17 : kind % 3 === 0 ? 20 : 10, away_score: kind % 3 === 2 ? 17 : kind % 3 === 0 ? 10 : 20 },
    ),
  });
  const lists = (out: ReturnType<typeof computeScenarios>) => out.scenarios.map((sc) => ({ team: sc.team, target: sc.target, outcome: sc.outcome, complete: sc.complete, alternatives: sc.alternatives }));
  const opts = { maxNodes: 1_000_000, maxCubes: 100_000 };

  it.each(SEASONS.slice(0, 12))('give the lists a fresh run gives once a game is played (seed $seed)', ({ seed, perTeam, unplayed, nfc, same, now }) => {
    const before = season(seed, perTeam, unplayed, nfc, same, now);
    const earlier = computeScenarios(before, opts);
    // Also from a run cut short: what it listed still holds.
    const short = computeScenarios(before, { maxNodes: 1_000_000, maxCubes: 2 });
    expect(short.scenarios.some((sc) => !sc.complete)).toBe(true);
    const input = play(before, earlier.games[seed % earlier.games.length]!, seed);
    const fresh = computeScenarios(input, opts);
    expect(fresh.scenarios.every((sc) => sc.complete)).toBe(true);
    for (const from of [earlier, short]) {
      const carried = computeScenarios(input, { ...opts, earlier: [{ input: before, output: from }] });
      expect(carried.earlier).toEqual([{ as_of: null, used: true, ways: expect.any(Number) }]);
      expect(lists(carried)).toEqual(lists(fresh));
    }
  });

  it('keep every way of a complete list carried in, past the cap on the length of a list', () => {
    const before = season(7001, 10, 7, 0, 0.75, 4);
    const earlier = computeScenarios(before, { ...opts, uncapped: true });
    const input = play(before, earlier.games[0]!, 1);
    const fresh = computeScenarios(input, { ...opts, uncapped: true });
    const long = fresh.scenarios.filter((sc) => sc.alternatives.length > 1);
    expect(long.length).toBeGreaterThan(0);
    // Capped at one way, a fresh run cuts those lists; one carrying the earlier ways keeps them complete.
    expect(computeScenarios(input, { ...opts, maxAlternatives: 1 }).scenarios.filter((sc) => !sc.complete).length).toBeGreaterThanOrEqual(long.length);
    const carried = computeScenarios(input, { ...opts, maxAlternatives: 1, earlier: [{ input: before, output: earlier }] });
    const carriedLong = carried.scenarios.filter((sc) => (sc.earlier_ways ?? 0) > 0 && sc.alternatives.length > 1);
    expect(carriedLong.length).toBeGreaterThan(0);
    const byKey = new Map(lists(fresh).map((l) => [`${l.team}|${l.target}|${l.outcome}`, l]));
    for (const sc of carriedLong) expect({ complete: sc.complete, alternatives: sc.alternatives }).toEqual({ complete: true, alternatives: byKey.get(`${sc.team}|${sc.target}|${sc.outcome}`)!.alternatives });
    // A run cut short before it settles the rest still lists every way carried in.
    const short = computeScenarios(input, { maxNodes: 1_000_000, maxCubes: 1, maxAlternatives: 1, earlier: [{ id: 'long', input: before, output: earlier }] });
    expect(short.earlier).toEqual([{ id: 'long', as_of: null, used: true, ways: expect.any(Number) }]);
    for (const sc of short.scenarios.filter((x) => (x.earlier_ways ?? 0) > 1)) {
      const all = byKey.get(`${sc.team}|${sc.target}|${sc.outcome}`)!.alternatives;
      expect(sc.alternatives.length, `${sc.team} ${sc.target} ${sc.outcome}`).toBeGreaterThanOrEqual(Math.min(all.length, sc.earlier_ways!));
      expect(sc.alternatives.length).toBeGreaterThan(1);
    }
    expect(short.scenarios.some((x) => (x.earlier_ways ?? 0) > 1 && !x.complete)).toBe(true);
  });

  it('carry the 2024 week 18 lists past its first game', () => {
    const full = JSON.parse(readFileSync(fileURLToPath(new URL('../fixtures/nfl/golden/2024.input.json', import.meta.url)), 'utf8')) as StandingsInput;
    const opener = Math.min(...full.games.map((g) => Date.parse(g.start!)));
    const games = full.games.map((g) => ({ ...g, week: weekOf(opener, Date.parse(g.start!)) }));
    const before = { ...full, games: games.map((g) => (g.week < 18 ? g : { ...g, status: 'scheduled' as const, home_score: null, away_score: null })) };
    const earlier = computeScenarios(before, { maxNodes: 1_000_000 });
    // The week's first game as it ended.
    const first = earlier.games[0]!;
    const input = { ...before, games: before.games.map((g) => (g.id === first ? games.find((x) => x.id === first)! : g)) };
    const fresh = computeScenarios(input, { maxNodes: 1_000_000 });
    const carried = computeScenarios(input, { maxNodes: 1_000_000, earlier: [{ input: before, output: earlier }] });
    expect(carried.games).toEqual(earlier.games.slice(1));
    expect(lists(carried)).toEqual(lists(fresh));
    expect(carried.scenarios.some((sc) => (sc.earlier_ways ?? 0) > 0)).toBe(true);
    expect(fresh.scenarios.every((sc) => sc.complete)).toBe(true);
    // A list whose earlier ways rest on the integer program does too, so they are searched again without it.
    const solved = { ...earlier, scenarios: earlier.scenarios.map((sc) => ({ ...sc, by_solver: true })) };
    const resting = computeScenarios(input, { maxNodes: 1_000_000, earlier: [{ input: before, output: solved }] });
    expect(resting.scenarios.filter((sc) => (sc.earlier_ways ?? 0) > 0).every((sc) => sc.by_solver)).toBe(true);
    expect(carried.scenarios.some((sc) => sc.by_solver)).toBe(false);
  });

  it('leave out an earlier run unless results were only added, by this engine', () => {
    const before = season(7000, 9, 6, 0, 0.75, 3);
    const earlier = computeScenarios(before, opts);
    const input = play(before, earlier.games[0]!, 0);
    const fresh = lists(computeScenarios(input, opts));
    const final = before.games.find((g) => g.status === 'final')!;
    const rescored = { ...before, games: before.games.map((g) => (g === final ? { ...g, home_score: g.home_score! + 1 } : g)) };
    const moved = { ...before, games: before.games.filter((g) => g.id !== before.games.find((x) => x.status === 'scheduled' && !earlier.games.includes(x.id))!.id) };
    // A result the earlier run had that this input doesn't.
    const ahead = play(before, earlier.games[1]!, 0);
    const cases: [string, StandingsInput, ScenariosOutput][] = [
      ['changed', rescored, earlier],
      ['another schedule', moved, earlier],
      ['changed', ahead, earlier],
      ['another engine', before, { ...earlier, engine_version: '0.0.0' }],
      ['another league or season', { ...before, season: before.season - 1 }, { ...earlier, season: before.season - 1 }],
    ];
    for (const [reason, from, output] of cases) {
      // Each the other way round from `input`: `from` is what the earlier run was given.
      const out = computeScenarios(input, { ...opts, earlier: [{ input: from, output }] });
      expect(out.earlier, reason).toEqual([{ as_of: null, used: false, reason: expect.stringContaining(reason), ways: 0 }]);
      expect(lists(out)).toEqual(fresh);
    }
  });

  it('drop a way a result since then breaks, and the conditions results meet', () => {
    const before = season(7004, 10, 6, 0, 0.75, 3);
    const earlier = computeScenarios(before, opts);
    // A list with a way that sets the first game, and its result against that way.
    const g = earlier.games[0]!;
    const sc = earlier.scenarios.find((x) => x.alternatives.some((alt) => alt.some((c) => c.game === g && c.results.length === 1)))!;
    expect(sc).toBeDefined();
    const way = sc.alternatives.find((alt) => alt.some((c) => c.game === g && c.results.length === 1))!;
    const against = (['home', 'away', 'tie'] as const).find((r) => r !== way.find((c) => c.game === g)!.results[0])!;
    const input = play(before, g, against === 'home' ? 0 : against === 'away' ? 1 : 2);
    const carried = computeScenarios(input, { ...opts, earlier: [{ input: before, output: earlier }] });
    expect(lists(carried)).toEqual(lists(computeScenarios(input, opts)));
    // No way names a game already played.
    expect(carried.scenarios.every((x) => x.alternatives.every((alt) => alt.every((c) => c.game !== g)))).toBe(true);
  });
});

describe('prime implicants', () => {
  it('match brute force on random functions', () => {
    let r = 99;
    const rand = () => ((r = (Math.imul(r, 1103515245) + 12345) >>> 0) / 2 ** 32);
    for (let trial = 0; trial < 300; trial++) {
      const n = 1 + (trial % 4);
      const size = 3 ** n;
      const p = rand();
      const f = Array.from({ length: size }, () => rand() < p);
      const minterms: Cube[] = [];
      for (let k = 0; k < size; k++) if (f[k]) minterms.push(Uint8Array.from({ length: n }, (_, v) => 1 << (Math.floor(k / 3 ** v) % 3)));
      const implicant = (c: Cube) => [...Array(size).keys()].every((k) => !inCube(c, k) || f[k]);
      const all: Cube[] = [];
      for (let k = 0; k < 7 ** n; k++) {
        const c = Uint8Array.from({ length: n }, (_, v) => (Math.floor(k / 7 ** v) % 7) + 1);
        if (implicant(c)) all.push(c);
      }
      const primes = all.filter((c) => !all.some((d) => d !== c && covers(d, c)));
      const key = (c: Cube) => c.join(',');
      expect(new Set(primeImplicants(minterms)!.map(key)), `trial ${trial}`).toEqual(new Set(primes.map(key)));
    }
  });

  it('match brute force on more games, from combinations or from wider cubes, splitting on a game past 20 cubes (D81)', () => {
    let r = 4321;
    const rand = () => ((r = (Math.imul(r, 1103515245) + 12345) >>> 0) / 2 ** 32);
    let split = 0;
    for (let trial = 0; trial < 60; trial++) {
      const n = 5 + (trial % 3);
      const size = 3 ** n;
      // Half the trials list combinations, half a union of random cubes (as the scenarios' kept cubes are).
      let given: Cube[];
      if (trial % 2 === 0) {
        const p = 0.2 + 0.6 * rand();
        given = [];
        for (let k = 0; k < size; k++) if (rand() < p) given.push(Uint8Array.from({ length: n }, (_, v) => 1 << (Math.floor(k / 3 ** v) % 3)));
      } else {
        given = Array.from({ length: 15 + Math.floor(rand() * 50) }, () => Uint8Array.from({ length: n }, () => (rand() < 0.3 ? ANY : 1 + Math.floor(rand() * 6))));
      }
      // Those left once the cubes another contains go, which past 20 split on a game.
      const absorbed = given.filter((c, i) => !given.some((d, j) => j !== i && covers(d, c) && (j < i || !covers(c, d))));
      if (absorbed.length > 20) split++;
      const f = Array.from({ length: size }, (_, k) => given.some((c) => inCube(c, k)));
      // Whether each of the 7^n cubes is inside the function, with digit v of its index its mask on game v, less 1:
      // one allowing more than one result on a game is inside when each with one of those results is, and those
      // come earlier.
      const pow7 = Array.from({ length: n }, (_, v) => 7 ** v);
      const inside = new Uint8Array(7 ** n);
      const masks = new Array<number>(n).fill(1);
      const next = () => {
        for (let v = 0; v < n && ++masks[v]! > 7; v++) masks[v] = 1;
      };
      for (let i = 0; i < inside.length; i++, next()) {
        const v = masks.findIndex((m) => (m & (m - 1)) !== 0);
        if (v < 0) inside[i] = f[masks.reduceRight((combo, m) => combo * 3 + (m >> 1), 0)] ? 1 : 0;
        else inside[i] = [1, 2, 4].every((bit) => !(masks[v]! & bit) || inside[i - (masks[v]! - bit) * pow7[v]!]) ? 1 : 0;
      }
      // The primes: no one more result on one game stays inside.
      const primes: string[] = [];
      masks.fill(1);
      for (let i = 0; i < inside.length; i++, next()) {
        if (inside[i] && !masks.some((m, v) => [1, 2, 4].some((bit) => !(m & bit) && inside[i + bit * pow7[v]!]))) primes.push(masks.join(','));
      }
      const found = primeImplicants(given, Infinity)!.map((c) => c.join(','));
      expect(found.length, `trial ${trial}: each prime once`).toBe(new Set(found).size);
      expect(new Set(found), `trial ${trial}`).toEqual(new Set(primes));
    }
    expect(split).toBeGreaterThan(40);
  }, 60_000);

  it('keep the same cubes whatever order they come in (D81)', () => {
    let r = 11;
    const rand = () => ((r = (Math.imul(r, 1103515245) + 12345) >>> 0) / 2 ** 32);
    let differ = 0;
    let cut = 0;
    for (let trial = 0; trial < 100; trial++) {
      const n = 3 + (trial % 3);
      const given = Array.from({ length: 10 + Math.floor(rand() * 30) }, () => Uint8Array.from({ length: n }, () => (rand() < 0.3 ? ANY : 1 + Math.floor(rand() * 6))));
      const primes = primeImplicants(given, Infinity)!;
      const shuffled = [...primes];
      for (let i = shuffled.length - 1; i > 0; i--) {
        const j = Math.floor(rand() * (i + 1));
        [shuffled[i], shuffled[j]] = [shuffled[j]!, shuffled[i]!];
      }
      const key = (cubes: Cube[]) => cubes.map((c) => c.join(',')).sort();
      const kept = key(irredundant(primes));
      expect(key(irredundant(shuffled)), `trial ${trial}`).toEqual(kept);
      if (kept.length < primes.length) differ++;
      // Also when the checks run out of splits part way.
      const steps = trial % 8;
      const short = key(irredundant(primes, steps));
      expect(key(irredundant(shuffled, steps)), `trial ${trial}, ${steps} steps`).toEqual(short);
      if (short.length > kept.length) cut++;
    }
    expect(differ).toBeGreaterThan(20);
    expect(cut).toBeGreaterThan(5);
  });

  it('give up early when an intersection of the parts has more primes than the limit (D81)', () => {
    // Codex's case: a first game picks one of two blocks of n games, each with the combinations whose results (0, 1, 2)
    // sum to a multiple of 3, every one its own prime. Both blocks at once have 243 x 243 = 59,049 primes with six
    // games (more than the limit), and 729 x 729 intersections to compare with seven (more than 50 times the limit).
    for (const n of [6, 7]) {
      const cubes: Cube[] = [];
      for (let k = 0; k < 3 ** n; k++) {
        const digits = Array.from({ length: n }, (_, v) => Math.floor(k / 3 ** v) % 3);
        if (digits.reduce((a, b) => a + b, 0) % 3 !== 0) continue;
        for (const block of [0, 1]) {
          const c = new Uint8Array(1 + 2 * n).fill(ANY);
          c[0] = block === 0 ? 1 : 2;
          digits.forEach((d, v) => (c[1 + n * block + v] = 1 << d));
          cubes.push(c);
        }
      }
      const start = performance.now();
      expect(primeImplicants(cubes, 2000), `${n} games`).toBeNull();
      expect(performance.now() - start, `${n} games`).toBeLessThan(5000); // 11 s with six before the limit
    }
    expect(primeImplicants([Uint8Array.of(1)], 0)).toBeNull();
  });

  it('leave out the ones the others cover, keeping every combination covered', () => {
    // D70: the overlap of two ways (the 2026 Cardinals' third prime implicant) goes; a way only it covers stays.
    let r = 7;
    const rand = () => ((r = (Math.imul(r, 1103515245) + 12345) >>> 0) / 2 ** 32);
    let dropped = 0;
    for (let trial = 0; trial < 300; trial++) {
      const n = 1 + (trial % 4);
      const size = 3 ** n;
      const p = rand();
      const f = Array.from({ length: size }, () => rand() < p);
      const minterms: Cube[] = [];
      for (let k = 0; k < size; k++) if (f[k]) minterms.push(Uint8Array.from({ length: n }, (_, v) => 1 << (Math.floor(k / 3 ** v) % 3)));
      const primes = primeImplicants(minterms)!;
      const kept = irredundant(primes);
      dropped += primes.length - kept.length;
      for (let k = 0; k < size; k++) expect(kept.some((c) => inCube(c, k)), `trial ${trial}: combination ${k}`).toBe(f[k]);
      for (const [i, c] of kept.entries()) {
        const own = [...Array(size).keys()].some((k) => inCube(c, k) && !kept.some((d, j) => j !== i && inCube(d, k)));
        expect(own, `trial ${trial}: cube ${i} covered by the others`).toBe(true);
      }
    }
    expect(dropped).toBeGreaterThan(50);
    // The Cardinals' three ways over (SEA–SF, LAR–GB, DET–CHI), from the first club's side: 1 win, 2 loss, 4 tie.
    const way1 = Uint8Array.from([1 | 4, 1, 4]);
    const way2 = Uint8Array.from([1, 4, 1 | 4]);
    const overlap = Uint8Array.from([1, 1 | 4, 4]);
    expect(irredundant([way1, way2, overlap])).toEqual([way1, way2]);
  });
});
