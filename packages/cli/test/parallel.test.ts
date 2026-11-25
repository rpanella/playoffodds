// The parallel scenario run (D77) splits a week by team; merged, its lists must be what one run gives.
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { computeScenarios, type StandingsInput } from '@playoffodds/standings';
import { randomSeason } from '../../standings/test/helpers';
import { mergeOutputs, runJobs, type ScenarioJob } from '../src/parallel';

/** A random season with `now` of its open games this week (week 2) and the rest later (week 3). */
function season(seed: number, perTeam: number, unplayed: number, now: number): StandingsInput {
  const input = randomSeason(seed, perTeam, unplayed, 0, 0.75);
  let k = 0;
  for (const g of input.games) g.week = g.status === 'final' ? 1 : k++ < now ? 2 : 3;
  return input;
}

describe('a week split by team', () => {
  it.each([7001, 7003, 7005])('merges into the lists one run gives (season %i)', (seed) => {
    const input = season(seed, 10, 7, 4);
    const opts = { maxNodes: 1_000_000 };
    const whole = computeScenarios(input, opts);
    const parts = input.teams.map((t) => computeScenarios(input, { ...opts, teams: [t.id] }));
    expect(parts.every((p) => p.scenarios.every((s) => s.team === input.teams[parts.indexOf(p)]!.id))).toBe(true);
    const merged = mergeOutputs(input, parts, 0)!;
    const strip = (o: typeof whole) => o.scenarios.map(({ runtime_ms: _ms, ...rest }) => rest);
    expect(strip(merged)).toEqual(strip(whole));
    expect({ ...merged, scenarios: [], runtime_ms: 0 }).toEqual({ ...whole, scenarios: [], runtime_ms: 0 });
  });

  it('has no merged output when a part is missing', () => {
    const input = season(7001, 10, 7, 4);
    expect(mergeOutputs(input, [computeScenarios(input, { maxNodes: 1_000_000, teams: [input.teams[0]!.id] }), null], 0)).toBeNull();
  });
});

describe('the worker pool', () => {
  const script = fileURLToPath(new URL('./fake-worker.mjs', import.meta.url));
  const input = { teams: [], games: [] } as unknown as StandingsInput;
  const job = (team: string, extra: Partial<ScenarioJob> = {}): ScenarioJob => ({ id: team, inputKey: 'week', input, teams: [team], options: {}, ...extra });

  it('reports every job once, replacing a worker that dies mid-job', async () => {
    const teams = ['a', 'b', 'crash', 'c', 'd', 'e', 'f', 'g'];
    const seen: string[] = [];
    const results = await runJobs(teams.map((t) => job(t)), { workers: 3, script, execArgv: [], onResult: (r) => seen.push(r.id) });
    expect(results.map((r) => r.id).sort()).toEqual([...teams].sort());
    expect(seen.sort()).toEqual([...teams].sort());
    const crash = results.find((r) => r.id === 'crash')!;
    expect(crash.output).toBeNull();
    expect(crash.error).toMatch(/worker exited/);
    for (const r of results.filter((x) => x.id !== 'crash')) expect((r.output as unknown as { team: string }).team).toBe(r.id);
  });

  it('stops at the end of the run, reporting what was running and what never started', async () => {
    const results = await runJobs([job('hang'), job('later')], { workers: 1, script, execArgv: [], killAt: Date.now() + 1500 });
    expect(results.map((r) => [r.id, r.error])).toEqual([
      ['hang', "stopped at the run's end"],
      ['later', 'not started: the run stopped'],
    ]);
  });

  it('turns a deadline into the time left, and skips a job whose time is up', async () => {
    const results = await runJobs([job('a', { deadline: Date.now() + 60_000 }), job('b', { deadline: Date.now() - 1 })], { workers: 1, script, execArgv: [] });
    const a = results.find((r) => r.id === 'a')!.output as unknown as { total: number };
    expect(a.total).toBeGreaterThan(50_000);
    expect(a.total).toBeLessThanOrEqual(60_000);
    expect(results.find((r) => r.id === 'b')).toMatchObject({ error: 'not started: its time was up', unstarted: true });
  });

  it('reports every job unstarted when no worker can be started', async () => {
    const results = await runJobs([job('a'), job('b')], { workers: 2, script: 42 as unknown as string, execArgv: [] });
    expect(results.map((r) => [r.id, r.unstarted])).toEqual([
      ['a', true],
      ['b', true],
    ]);
  });

  it('marks a job that failed on its input', async () => {
    const [r] = await runJobs([job('invalid')], { workers: 1, script, execArgv: [] });
    expect(r).toMatchObject({ output: null, error: 'bad input', invalid: true });
  });

  it('needs a whole number of workers', () => {
    expect(() => runJobs([job('a')], { workers: Number.NaN, script })).toThrow(/whole number/);
    expect(() => runJobs([job('a')], { workers: 0, script })).toThrow(/whole number/);
  });
});
