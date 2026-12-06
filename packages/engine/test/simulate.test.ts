import { AWAY_WIN, computeStandings, HOME_WIN, InputError, STANDINGS_VERSION, TIE } from '@playoffodds/standings';
import { describe, expect, it } from 'vitest';
import {
  DRIFT_MODELS,
  drawWalks,
  ENGINE_VERSION,
  KeyedRng,
  mergePairedTallies,
  mergeTallies,
  pairedGames,
  prepareRun,
  simulate,
  simulatePaired,
  simulatePairedRange,
  simulateRange,
  stepScales,
  summarize,
  summarizePaired,
} from '../src';
import { outcomeFor } from '../src/simulate';
import { goldenSeeds, goldenStandings, simInputFrom } from './helpers';

describe('all games final', () => {
  it.each([2020, 2023, 2025])('%i: every seed has probability 1 and matches the official seeds', (season) => {
    const out = simulate(simInputFrom(season, { sims: 200 }));
    const seeds = goldenSeeds(season);
    for (const conference of Object.values(seeds)) {
      conference.forEach((team, i) => {
        expect(out.teams[team]!.p_seed[i], `${team} seed ${i + 1}`).toBe(1);
      });
    }
    const inPlayoffs = Object.values(out.teams).filter((t) => t.p_playoffs === 1).length;
    expect(inPlayoffs).toBe(14);
    expect(Object.values(out.teams).every((t) => t.p_playoffs === 0 || t.p_playoffs === 1)).toBe(true);
  });
});

describe('a season with games left', () => {
  const input = simInputFrom(2024, { unplayed: 48, sims: 3000 });
  const out = simulate(input);
  const teams = Object.entries(out.teams);
  const conferenceOf = new Map(input.teams.map((t) => [t.id, t.conference]));
  const divisionOf = new Map(input.teams.map((t) => [t.id, t.division]));
  const close = (a: number, b: number) => expect(Math.abs(a - b)).toBeLessThan(1e-9);

  it('is deterministic for the same input and seed', () => {
    expect(simulate(input)).toEqual(out);
  });

  it('gives identical output however the sims are split (thread ranges)', () => {
    const run = prepareRun(input);
    const merged = mergeTallies(
      mergeTallies(simulateRange(run, 0, 700), simulateRange(run, 700, 1900)),
      simulateRange(run, 1900, input.params.sims),
    );
    expect(summarize(run, merged)).toEqual(out);
  });

  it('changes with the seed', () => {
    expect(simulate({ ...input, params: { ...input.params, seed: 'other' } })).not.toEqual(out);
  });

  it('a team’s seed probabilities sum to its playoff probability', () => {
    for (const [, t] of teams) close(t.p_seed.reduce((a, b) => a + b, 0), t.p_playoffs);
  });

  it('each seed is assigned exactly once per conference, and each division has one winner', () => {
    for (const conf of ['AFC', 'NFC']) {
      for (let k = 0; k < 7; k++) {
        close(teams.filter(([id]) => conferenceOf.get(id) === conf).reduce((s, [, t]) => s + t.p_seed[k]!, 0), 1);
      }
    }
    for (const div of new Set(divisionOf.values())) {
      close(teams.filter(([id]) => divisionOf.get(id) === div).reduce((s, [, t]) => s + t.p_division, 0), 1);
    }
  });

  it('round probabilities never increase, and there is one champion per sim', () => {
    for (const [, t] of teams) {
      const r = t.p_round;
      expect(t.p_playoffs).toBeGreaterThanOrEqual(r.divisional!);
      expect(r.divisional!).toBeGreaterThanOrEqual(r.conference!);
      expect(r.conference!).toBeGreaterThanOrEqual(r.super_bowl!);
      expect(r.super_bowl!).toBeGreaterThanOrEqual(r.champion!);
    }
    close(teams.reduce((s, [, t]) => s + t.p_round.champion!, 0), 1);
    close(teams.reduce((s, [, t]) => s + t.p_round.super_bowl!, 0), 2);
  });

  it('reports diagnostics', () => {
    expect(out.rules_id).toBe('nfl@2020');
    expect(out.drift_id).toBe('nfl-line-drift@v2');
    expect(out.diagnostics.warnings).toEqual([]);
  });
});

describe('outcome sampling', () => {
  it('ties take tie_rate from both sides and keep the expected home credit', () => {
    const m = 0.62, tieRate = 0.00373, n = 400_000;
    const counts = { [HOME_WIN]: 0, [TIE]: 0, [AWAY_WIN]: 0 };
    for (let i = 0; i < n; i++) counts[outcomeFor(m, tieRate, (i + 0.5) / n)]++;
    expect(counts[TIE] / n).toBeCloseTo(tieRate, 4);
    expect((counts[HOME_WIN] + counts[TIE] / 2) / n).toBeCloseTo(m, 4);
  });

  it('near-certain games cap the tie so no probability goes negative', () => {
    // m = 0.999: tau = 2(1 - m) = 0.002, so home 0.998, tie 0.002, away 0.
    expect(outcomeFor(0.999, 0.00373, 0.9979)).toBe(HOME_WIN);
    expect(outcomeFor(0.999, 0.00373, 0.9985)).toBe(TIE);
    expect(outcomeFor(0.999, 0.00373, 0.99999)).toBe(TIE);
  });
});

describe('drift (PoolCrunch team walk)', () => {
  it('walk variance at each horizon matches the measured curve', () => {
    const params = DRIFT_MODELS['nfl-line-drift@v2']!;
    const maxH = 20;
    const scales = stepScales(params, maxH);
    const rng = new KeyedRng('drift-variance');
    const sims = 20_000;
    const teams = 4;
    const walks = new Float64Array(teams * (maxH + 1));
    const sq = new Float64Array(maxH + 1);
    for (let sim = 0; sim < sims; sim++) {
      drawWalks(rng, sim, teams, maxH, params, scales, walks);
      for (let t = 0; t < teams; t++) for (let h = 0; h <= maxH; h++) sq[h]! += walks[t * (maxH + 1) + h]! ** 2;
    }
    const inc = (k: number) => params.team_increment_var[Math.min(k, params.max_horizon)]!;
    for (const h of [1, 2, 4, 8, 12, 17, 20]) {
      let expected = 0;
      for (let k = 1; k <= h; k++) expected += inc(k);
      const observed = sq[h]! / (sims * teams);
      expect(Math.abs(observed / expected - 1), `h=${h}: ${observed} vs ${expected}`).toBeLessThan(0.04);
    }
    // About 0.40 log-odds standard deviation per team eight weeks out (01 §4).
    expect(Math.sqrt(sq[8]! / (sims * teams))).toBeCloseTo(0.40, 1);
  });
});

describe('validation', () => {
  it('rejects a scheduled game without a probability', () => {
    const input = simInputFrom(2024, { unplayed: 16, sims: 10 });
    delete input.games[input.games.length - 1]!.p_home;
    expect(() => simulate(input)).toThrow(InputError);
  });

  it('rejects an incomplete matchup matrix', () => {
    const input = simInputFrom(2024, { unplayed: 16, sims: 10 });
    input.matchups.home[0]![1] = null;
    expect(() => simulate(input)).toThrow(/matchups.home/);
  });

  it('rejects an alignment the bracket cannot seed', () => {
    // One division per conference would give 4 qualifiers each, not 7.
    const oneDivision = simInputFrom(2024, { sims: 10 });
    oneDivision.teams = oneDivision.teams.map((t) => ({ ...t, division: t.conference }));
    expect(() => simulate(oneDivision)).toThrow(/AFC has 1 divisions; 7 seeds with 3 wild cards need 4/);

    // Buffalo listed in the AFC North: 3 teams in the East, 5 in the North.
    const moved = simInputFrom(2024, { sims: 10 });
    moved.teams = moved.teams.map((t) => (t.id === 'nfl-buf' ? { ...t, division: 'AFC North' } : t));
    expect(() => simulate(moved)).toThrow(/AFC East has 3 teams; nfl divisions have 4/);

    // 31 teams: the Jets, their games and their matrix row and column removed.
    const missing = simInputFrom(2024, { sims: 10 });
    const keep = missing.matchups.teams.map((id) => id !== 'nfl-nyj');
    const trim = (grid: (number | null)[][]) => grid.filter((_, i) => keep[i]).map((row) => row.filter((_, j) => keep[j]));
    missing.teams = missing.teams.filter((t) => t.id !== 'nfl-nyj');
    missing.games = missing.games.filter((g) => g.home !== 'nfl-nyj' && g.away !== 'nfl-nyj');
    missing.matchups = { ...missing.matchups, teams: missing.matchups.teams.filter((_, i) => keep[i]), home: trim(missing.matchups.home), neutral: trim(missing.matchups.neutral) };
    expect(() => simulate(missing)).toThrow(/AFC East has 3 teams/);

    const oneConference = simInputFrom(2024, { sims: 10 });
    oneConference.teams = oneConference.teams.map((t) => ({ ...t, conference: 'AFC', division: `AFC ${t.division}` }));
    expect(() => simulate(oneConference)).toThrow(/needs 2 conferences/);
  });

  it('rejects a scheduled game after the last regular-season week', () => {
    const input = simInputFrom(2020, { unplayed: 16, sims: 10 });
    input.games[input.games.length - 1]!.week = 18; // 2020 ended in week 17
    expect(() => simulate(input)).toThrow(/integer week in 1\.\.17/);
  });
});

describe('odds by each remaining game’s result', () => {
  const input = simInputFrom(2024, { unplayed: 48, sims: 3000 });
  const out = simulate(input);
  const scheduled = input.games.filter((g) => g.status === 'scheduled').map((g) => g.id);

  it('cover every game still to play, each sim counted under the result it had', () => {
    expect(Object.keys(out.conditionals).sort()).toEqual([...scheduled].sort());
    for (const [id, game] of Object.entries(out.conditionals)) {
      expect(game.sims[0] + game.sims[1] + game.sims[2], id).toBe(out.sims);
      expect(game.sims[0], id).toBeGreaterThan(0);
      expect(game.sims[1], id).toBeGreaterThan(0);
    }
  });

  it('add up over the results to each team’s odds, and leave out only teams that never reach a target', () => {
    for (const [id, game] of Object.entries(out.conditionals)) {
      for (const [team, odds] of Object.entries(out.teams)) {
        const counts = game.teams[team];
        const total = (target: 'playoffs' | 'division' | 'top_seed') => (counts ? counts[target][0] + counts[target][1] + counts[target][2] : 0) / out.sims;
        expect(total('playoffs'), `${id} ${team}`).toBe(odds.p_playoffs);
        expect(total('division'), `${id} ${team}`).toBe(odds.p_division);
        expect(total('top_seed'), `${id} ${team}`).toBe(odds.p_seed[0]);
        if (counts === undefined) expect(odds.p_playoffs + odds.p_division).toBe(0);
      }
    }
  });

  it('under the result the season’s last game had, give the official seeds and division winners', () => {
    const last = simInputFrom(2024, { unplayed: 1, sims: 400 });
    const game = last.games.find((g) => g.status === 'scheduled')!;
    const played = goldenStandings(2024).games.find((g) => g.id === game.id)!;
    const result = played.home_score! > played.away_score! ? 0 : played.home_score! < played.away_score! ? 1 : 2;
    const byResult = simulate(last).conditionals[game.id]!;
    const sims = byResult.sims[result]!;
    expect(sims).toBeGreaterThan(0);

    const seeds = goldenSeeds(2024);
    const official = new Set(Object.values(seeds).flat());
    const topSeeds = new Set(Object.values(seeds).map((c) => c[0]!));
    const divisionWinners = new Set(Object.values(seeds).flatMap((c) => c.slice(0, 4)));
    for (const t of last.teams) {
      const counts = byResult.teams[t.id];
      expect(counts?.playoffs[result] ?? 0, t.id).toBe(official.has(t.id) ? sims : 0);
      expect(counts?.top_seed[result] ?? 0, t.id).toBe(topSeeds.has(t.id) ? sims : 0);
      expect(counts?.division[result] ?? 0, t.id).toBe(divisionWinners.has(t.id) ? sims : 0);
    }
  });

  it('count each result under that result: with one game left, every bucket gives the seeds that result leads to', () => {
    const scores: [number, number][] = [[24, 17], [17, 24], [20, 20]]; // home win, away win, tie
    /** What the counts see of seeds: who makes it, who wins a division, who is No. 1. */
    const counted = (seeds: Record<string, string[]>) => {
      const c = Object.values(seeds);
      return JSON.stringify([c.flat().sort(), c.flatMap((s) => s.slice(0, 4)).sort(), c.map((s) => s[0]).sort()]);
    };
    const seasons = [2020, 2021, 2022, 2023, 2024, 2025].map((season) => {
      const base = goldenStandings(season);
      const week = simInputFrom(season, { unplayed: 16, sims: 600, pHome: 0.5 });
      const games = week.games.filter((g) => g.status === 'scheduled').map((game) => {
        const outcomes = scores.map(([home, away]) =>
          computeStandings({ ...base, games: base.games.map((g) => (g.id === game.id ? { ...g, home_score: home, away_score: away } : g)) }));
        return { id: game.id, outcomes, seen: outcomes.map((o) => counted(o.seeds)) };
      }).filter((g) => g.outcomes.every((o) => o.unresolved.length === 0));
      return { base, week, games };
    });
    // Two final-week games: one where a tie leads elsewhere than a home win, one where it leads elsewhere than an away
    // win, and between them home and away wins apart, so no two buckets can be confused.
    const find = (differ: (seen: string[]) => boolean) => {
      for (const s of seasons) {
        const game = s.games.find((g) => differ(g.seen));
        if (game) return { ...s, game };
      }
      throw new Error('no such game in the golden seasons');
    };
    const cases = [find((x) => x[2] !== x[0] && x[0] !== x[1]), find((x) => x[2] !== x[1] && x[0] !== x[1])];

    for (const { base, week, game } of cases) {
      const played = new Map(base.games.map((g) => [g.id, g]));
      const input = {
        ...week,
        games: week.games.map((g) => (g.status === 'scheduled' && g.id !== game.id ? { ...played.get(g.id)!, week: undefined } : g)),
        params: { ...week.params, tie_rate: 0.05 }, // enough ties to fill the tie bucket
      };
      const conditionals = simulate(input).conditionals;
      expect(Object.keys(conditionals)).toEqual([game.id]);
      const byResult = conditionals[game.id]!;
      game.outcomes.forEach((outcome, r) => {
        const sims = byResult.sims[r]!;
        expect(sims, `${game.id} result ${r}`).toBeGreaterThan(0);
        const seeds = Object.values(outcome.seeds);
        const inPlayoffs = new Set(seeds.flat());
        const topSeeds = new Set(seeds.map((c) => c[0]!));
        const divisionWinners = new Set(seeds.flatMap((c) => c.slice(0, 4)));
        for (const t of input.teams) {
          const counts = byResult.teams[t.id];
          expect(counts?.playoffs[r] ?? 0, `${game.id} ${t.id} result ${r}`).toBe(inPlayoffs.has(t.id) ? sims : 0);
          expect(counts?.top_seed[r] ?? 0, `${game.id} ${t.id} result ${r}`).toBe(topSeeds.has(t.id) ? sims : 0);
          expect(counts?.division[r] ?? 0, `${game.id} ${t.id} result ${r}`).toBe(divisionWinners.has(t.id) ? sims : 0);
        }
      });
    }
  });

  it('are empty once every game is final', () => {
    expect(simulate(simInputFrom(2024, { sims: 50 })).conditionals).toEqual({});
  });
});

describe('paired runs (each game forced both ways on the same sims)', () => {
  const input = simInputFrom(2024, { unplayed: 32, sims: 1000 });
  const ids = input.games.filter((g) => g.status === 'scheduled').slice(0, 4).map((g) => g.id);
  const out = simulatePaired(input, ids, 400);

  it("cover the games asked, each team's disagreements at least its difference", () => {
    expect(Object.keys(out.games)).toEqual(ids);
    expect(out.sims).toBe(400);
    for (const game of Object.values(out.games)) {
      for (const counts of Object.values(game.teams)) {
        for (const [home, away, discordant] of [counts.playoffs, counts.division, counts.top_seed]) {
          expect(discordant).toBeGreaterThanOrEqual(Math.abs(home - away));
          expect(discordant).toBeLessThanOrEqual(Math.min(home + away, 2 * 400 - home - away));
          expect((discordant - Math.abs(home - away)) % 2).toBe(0);
        }
      }
    }
  });

  it('give identical counts however the sims are split, and change with the seed', () => {
    const run = prepareRun(input);
    const games = pairedGames(run, ids);
    const merged = mergePairedTallies(simulatePairedRange(run, games, 0, 150), simulatePairedRange(run, games, 150, 400));
    expect(summarizePaired(run, games, merged)).toEqual(out);
    expect(simulatePaired({ ...input, params: { ...input.params, seed: 'other' } }, ids, 400)).not.toEqual(out);
  });

  it("with one game left, count each forced result's seeds in every sim", () => {
    for (const season of [2020, 2024]) {
      const base = goldenStandings(season);
      const week = simInputFrom(season, { unplayed: 16, sims: 50 });
      const game = week.games.find((g) => g.status === 'scheduled')!;
      const played = new Map(base.games.map((g) => [g.id, g]));
      const one = { ...week, games: week.games.map((g) => (g.status === 'scheduled' && g.id !== game.id ? { ...played.get(g.id)!, week: undefined } : g)) };
      const seedsWith = ([home, away]: [number, number]) => Object.values(
        computeStandings({ ...base, games: base.games.map((g) => (g.id === game.id ? { ...g, home_score: home, away_score: away } : g)) }).seeds,
      );
      const [homeSeeds, awaySeeds] = [seedsWith([24, 17]), seedsWith([17, 24])];
      const reach = (seeds: string[][], team: string) => ({
        playoffs: seeds.flat().includes(team),
        division: seeds.some((c) => c.slice(0, 4).includes(team)),
        top_seed: seeds.some((c) => c[0] === team),
      });
      const paired = simulatePaired(one, [game.id]).games[game.id]!;
      for (const t of one.teams) {
        const [h, a] = [reach(homeSeeds, t.id), reach(awaySeeds, t.id)];
        for (const x of ['playoffs', 'division', 'top_seed'] as const) {
          expect(paired.teams[t.id]?.[x] ?? [0, 0, 0], `${season} ${t.id} ${x}`).toEqual([h[x] ? 50 : 0, a[x] ? 50 : 0, h[x] !== a[x] ? 50 : 0]);
        }
      }
    }
  });

  it("draw an unchanged tie the same way in both forced worlds, whatever ties the forced game changes elsewhere", () => {
    // Two games in all: every NFC club is 0-0, so its ties go to draws that nothing forced in the AFC can change.
    const base = simInputFrom(2024, { sims: 300 });
    const kcBal = base.games.find((g) => g.id === 'sc-1')!;
    const input = {
      ...base,
      current_week: 1,
      games: [
        { ...kcBal, week: undefined },
        { id: 'x-1', week: 1, start: '2024-09-12T17:00:00Z', home: 'nfl-buf', away: 'nfl-bal', season_type: 'regular' as const, status: 'scheduled' as const, p_home: 0.5, p_source: 'market' as const },
      ],
      params: { ...base.params, tie_rate: 0 },
    };
    const paired = simulatePaired(input, ['x-1']).games['x-1']!;
    const nfc = new Set(input.teams.filter((t) => t.conference === 'NFC').map((t) => t.id));
    let afcDisagreements = 0;
    for (const [team, counts] of Object.entries(paired.teams)) {
      for (const x of ['playoffs', 'division', 'top_seed'] as const) {
        if (nfc.has(team)) expect(counts[x][2], `${team} ${x}`).toBe(0);
        else afcDisagreements += counts[x][2];
      }
    }
    expect(afcDisagreements).toBeGreaterThan(0);
  });

  it("refuse a game that is not still to play, and a sim count outside params.sims's range", () => {
    const final = input.games.find((g) => g.status === 'final')!;
    expect(() => simulatePaired(input, [final.id], 10)).toThrow(InputError);
    for (const sims of [0, 1.5, -3, Number.NaN, 10_000_001]) expect(() => simulatePaired(input, ids, sims)).toThrow(InputError);
  });
});

describe('output identity', () => {
  it('records the engine, standings and rules versions', () => {
    const out = simulate(simInputFrom(2024, { sims: 10 }));
    expect(out).toMatchObject({ engine_version: ENGINE_VERSION, standings_version: STANDINGS_VERSION, rules_id: 'nfl@2020' });
  });
});
