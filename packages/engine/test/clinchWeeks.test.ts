// When each team clinches (features/14 §9, D89): the main run's sims replayed, each claim counted in the first week
// after which the clinch search proves it.
import { exactSearch, InputError, SeasonState, type ClinchQuestion, type ClinchTarget, type Outcome } from '@playoffodds/standings';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  CLINCH_WEEK_TARGETS,
  clinchWeeksPlan,
  clinchWeeksRange,
  emptyClinchWeeksTallies,
  firstProvedWeek,
  KeyedRng,
  mergeClinchWeeksTallies,
  prepareRun,
  simulate,
  simulateClinchWeeks,
  type SimInput,
} from '../src';
import { replayDrawer } from '../src/simulate';
import { simInputFrom } from './helpers';

/** A node budget instead of time, so every machine gets the same answers. */
const NODES = { maxNodes: 30_000 };

/** Summed over the weeks (all sims when decided before), each team's counts are the sims the main run has it reach the target in. */
function expectMainRunReaches(input: SimInput, out: ReturnType<typeof simulateClinchWeeks>): void {
  const main = simulate(input);
  const sims = input.params.sims;
  expect(out.sims).toBe(sims);
  for (const [id, odds] of Object.entries(main.teams)) {
    const reached = { playoffs: odds.p_playoffs, division: odds.p_division, top_seed: odds.p_seed[0]!, eliminated: 1 - odds.p_playoffs };
    for (const target of CLINCH_WEEK_TARGETS) {
      const counted = (out.teams[id]?.[target] ?? []).reduce((a, b) => a + b, 0);
      const decided = out.decided[id]?.includes(target) ?? false;
      expect(decided ? sims : counted, `${id} ${target}`).toBe(Math.round(reached[target] * sims));
      if (decided) expect(counted, `${id} ${target} decided before`).toBe(0);
    }
  }
}

describe('clinch weeks', () => {
  const input = simInputFrom(2024, { unplayed: 48, sims: 240 });
  const out = simulateClinchWeeks(input, 240, NODES);
  const run = prepareRun(input);
  const plan = clinchWeeksPlan(run, NODES);
  const X = CLINCH_WEEK_TARGETS.length;

  it('counts, summed over the weeks, the sims in which the main run has each team reach each target', () => {
    expect(out.weeks).toEqual([16, 17, 18]);
    expect(out.diagnostics.timed_out).toBe(0);
    expect(Object.keys(out.decided).length).toBeGreaterThan(0);
    expectMainRunReaches(input, out);
  });

  it("ends each sim's season as the main run does, ties its draws settle included, and counts those in the last week", () => {
    // Two games in all: every other club is 0-0, so nearly every place comes from a draw no search can prove.
    const base = simInputFrom(2024, { sims: 300 });
    const kcBal = base.games.find((g) => g.id === 'sc-1')!;
    const twoGames: SimInput = {
      ...base,
      current_week: 1,
      games: [
        { ...kcBal, week: undefined },
        { id: 'x-1', week: 1, start: '2024-09-12T17:00:00Z', home: 'nfl-buf', away: 'nfl-bal', season_type: 'regular', status: 'scheduled', p_home: 0.5, p_source: 'market' },
      ],
    };
    const drawn = simulateClinchWeeks(twoGames, 300, NODES);
    expect(drawn.weeks).toEqual([1]);
    expect(drawn.diagnostics.on_tiebreak).toBeGreaterThan(300);
    expectMainRunReaches(twoGames, drawn);
  });

  it('puts each claim in the first week after which the search proves it, checked week by week', () => {
    const { index: idx, remaining, rules, baseline } = run.evaluator;
    const W = plan.weeks.length;
    const draw = replayDrawer(run);
    const rng = new KeyedRng(input.params.seed);
    const outcomes: Outcome[] = new Array(remaining.length);
    let checked = 0;
    for (let sim = 0; sim < 12; sim++) {
      const one = clinchWeeksRange(run, plan, sim, sim + 1, NODES);
      draw(rng, sim, outcomes);
      const states = plan.weeks.map((_, w) => {
        const s = new SeasonState(idx);
        s.copyFrom(baseline);
        remaining.forEach((g, k) => {
          if (plan.gameWeek[k]! <= w) s.apply(g, outcomes[k]!);
        });
        return s;
      });
      idx.teamIds.forEach((id, t) => {
        CLINCH_WEEK_TARGETS.forEach((target, x) => {
          const counts = Array.from(one.counts.subarray((t * X + x) * W, (t * X + x + 1) * W));
          const at = counts.indexOf(1);
          if (at < 0) return; // not reached in this sim, or decided before
          const [searched, question]: [ClinchTarget, ClinchQuestion] = target === 'eliminated' ? ['playoffs', 'eliminated'] : [target, 'clinched'];
          const holds = states.map((s) => exactSearch(idx, s, rules, t, searched, question, NODES).found === false);
          const first = holds.indexOf(true);
          // Never proved: only the last week's tiebreakers decide it, so it counts in the last week.
          expect(at, `sim ${sim} ${id} ${target}`).toBe(first < 0 ? W - 1 : first);
          if (first >= 0) expect(holds.slice(first).every(Boolean), `sim ${sim} ${id} ${target} stays proved`).toBe(true);
          checked++;
        });
      });
    }
    expect(checked).toBeGreaterThan(100);
  });

  it('gives the same counts however the sims are split, in ranges or every few', () => {
    const whole = clinchWeeksRange(run, plan, 0, 60, NODES);
    const merged = (parts: ReturnType<typeof clinchWeeksRange>[]) => {
      const { stripes, ...rest } = parts.reduce(mergeClinchWeeksTallies, emptyClinchWeeksTallies(run, plan));
      expect(stripes.reduce((a, x) => a + x.sims, 0)).toBe(60);
      return rest;
    };
    const { stripes, ...rest } = whole;
    expect(stripes).toEqual([{ from: 0, step: 1, sims: 60 }]);
    expect(merged([clinchWeeksRange(run, plan, 0, 25, NODES), clinchWeeksRange(run, plan, 25, 60, NODES)])).toEqual(rest);
    expect(merged([0, 1, 2].map((j) => clinchWeeksRange(run, plan, j, 60, NODES, 3)))).toEqual(rest);
    expect(() => clinchWeeksRange(run, plan, 0, 60, NODES, 0)).toThrow(InputError);
  });

  it('starts no sim after its time limit, and says so', () => {
    const tallies = clinchWeeksRange(run, plan, 0, 50, { ...NODES, stopAt: Date.now() - 1 });
    expect(tallies.sims).toBe(0);
    expect(tallies.stopped).toBe(true);
    expect(tallies.counts.every((c) => c === 0)).toBe(true);
  });

  it('refuses a bad sim count, and has nothing to count once every game is played', () => {
    expect(() => simulateClinchWeeks(input, 0)).toThrow(InputError);
    expect(() => simulateClinchWeeks(input, 1.5)).toThrow(/clinch weeks sims must be an integer/);
    // Only the main run's sims can be replayed.
    expect(() => simulateClinchWeeks(input, 241)).toThrow(/in 1..240, the main run's sims/);
    const over = simulateClinchWeeks(simInputFrom(2024, { sims: 10 }), 10, NODES);
    expect(over.weeks).toEqual([]);
    expect(over.teams).toEqual({});
    expect(over.sims).toBe(10);
  });
});

describe('searches that run out', () => {
  // Week indices 0..6; `truth` is the first week the claim holds, `slow` the weeks whose search runs out.
  const prover = (truth: number, slow: number[] = [], witnessAtEnd = false) => {
    const asked: number[] = [];
    const prove = (w: number) => {
      asked.push(w);
      if (slow.includes(w)) return null;
      if (w === 6 && witnessAtEnd) return false;
      return w >= truth;
    };
    return { prove, asked };
  };

  it('find the first week proved by a binary search, and around a search that ran out', () => {
    const plain = prover(2);
    expect(firstProvedWeek(plain.prove, 6, false)).toEqual({ week: 2, end: 'proved' });
    expect(plain.asked.length).toBeLessThanOrEqual(4);
    // A search that ran out in the middle says nothing about the weeks before it.
    expect(firstProvedWeek(prover(1, [3]).prove, 6, false)).toEqual({ week: 1, end: 'proved' });
    // Nor does one that ran out after the last week.
    expect(firstProvedWeek(prover(4, [6]).prove, 6, false)).toEqual({ week: 4, end: 'proved' });
    // Proved only in a later week than the truth: the first week a search finished.
    expect(firstProvedWeek(prover(1, [1, 2, 3]).prove, 6, false)).toEqual({ week: 4, end: 'proved' });
  });

  it('tell a claim only tiebreakers decide from one never proved in time, and skip a week a stronger claim proved', () => {
    expect(firstProvedWeek(prover(9, [], true).prove, 6, false)).toEqual({ week: 6, end: 'tiebreak' });
    expect(firstProvedWeek(prover(0, [0, 1, 2, 3, 4, 5, 6]).prove, 6, false)).toEqual({ week: 6, end: 'unproved' });
    const bounded = prover(1);
    expect(firstProvedWeek(bounded.prove, 3, true)).toEqual({ week: 1, end: 'proved' });
    expect(bounded.asked).not.toContain(3);
  });

  it('never put a claim already decided before any game into a later week', () => {
    // The last week left: with a tiny budget some of these searches run out.
    const input = simInputFrom(2024, { unplayed: 16, sims: 40 });
    const full = simulateClinchWeeks(input, 40, NODES);
    const tiny = simulateClinchWeeks(input, 40, { maxNodes: 1 });
    expect(Object.keys(tiny.undecided).length).toBeGreaterThan(0);
    // At 3 nodes the Rams' division is proved but their playoff spot isn't, on its own.
    for (const out of [full, tiny, simulateClinchWeeks(input, 40, { maxNodes: 3 })]) {
      for (const targets of Object.values(out.decided)) {
        // The targets nest: the division decided is a playoff spot decided.
        if (targets.includes('division')) expect(targets).toContain('playoffs');
      }
    }
    for (const [id, targets] of Object.entries(full.decided)) {
      for (const target of targets) {
        expect(tiny.teams[id]?.[target], `${id} ${target}`).toBeUndefined();
        expect([...(tiny.decided[id] ?? []), ...(tiny.undecided[id] ?? [])], `${id} ${target}`).toContain(target);
      }
    }
    // A last week's search that ran out is never taken for a tiebreak.
    expect(tiny.diagnostics.on_tiebreak).toBeLessThanOrEqual(full.diagnostics.on_tiebreak);
    expect(tiny.diagnostics.unproved).toBeGreaterThan(0);
  });
});

describe('time running out', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });
  // Two games in all: nearly every place comes from a draw, so nearly every claim is a last-week tiebreak.
  const base = simInputFrom(2024, { sims: 50 });
  const kcBal = base.games.find((g) => g.id === 'sc-1')!;
  const twoGames: SimInput = {
    ...base,
    current_week: 1,
    games: [
      { ...kcBal, week: undefined },
      { id: 'x-1', week: 1, start: '2024-09-12T17:00:00Z', home: 'nfl-buf', away: 'nfl-bal', season_type: 'regular', status: 'scheduled', p_home: 0.5, p_source: 'market' },
    ],
  };

  it('drops a sim still searching when the grace is over, with every count and claim of it', () => {
    const run = prepareRun(twoGames);
    const plan = clinchWeeksPlan(run, NODES);
    const t0 = Date.now();
    let calls = 0;
    vi.spyOn(Date, 'now').mockImplementation(() => (++calls < 20 ? t0 : t0 + 10 ** 9));
    const tallies = clinchWeeksRange(run, plan, 0, 50, { ...NODES, stopAt: t0 + 1, graceMs: 0 });
    expect(tallies).toMatchObject({ sims: 0, stopped: true, onTiebreak: 0, unproved: 0 });
    expect(tallies.counts.every((c) => c === 0)).toBe(true);
  });

  it('starts no search before any game once the grace is over, and counts none as run out', () => {
    const plan = clinchWeeksPlan(prepareRun(twoGames), { ...NODES, stopAt: Date.now() - 1, graceMs: 0 });
    expect(plan).toMatchObject({ searches: 0, timedOut: 0 });
    expect(plan.unknown.every((u) => u === 1)).toBe(true);
  });
});

describe('claims before any game', () => {
  it('take a completion that misses a weaker target as one that misses the stronger ones', () => {
    // 2022, the last week left: at 3 nodes Philadelphia's top-seed search runs out, but its division search finds a
    // completion without the division, so the top seed isn't clinched either and is counted.
    const input = simInputFrom(2022, { unplayed: 16, sims: 50 });
    const full = simulateClinchWeeks(input, 50, NODES);
    const tiny = simulateClinchWeeks(input, 50, { maxNodes: 3 });
    expect(tiny.undecided['nfl-phi'] ?? []).not.toContain('top_seed');
    expect(tiny.teams['nfl-phi']?.top_seed).toEqual(full.teams['nfl-phi']?.top_seed);
    expect(full.teams['nfl-phi']?.top_seed?.[0]).toBeGreaterThan(0);
  });
});
