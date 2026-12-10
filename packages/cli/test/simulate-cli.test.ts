// The simulate CLI's paired mode (features/13 §2, D88) and clinch weeks (features/14 §9, D89): flags parsed, sims split
// across worker threads and merged exactly as one process runs them, and bad requests refused.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { simulateClinchWeeks, simulatePaired, type SimInput } from '@playoffodds/engine';
import { simInputFrom } from '../../engine/test/helpers';

const repo = fileURLToPath(new URL('../../../', import.meta.url));
const dir = mkdtempSync(join(tmpdir(), 'podds-simulate-cli-'));
const cli = join(dir, 'simulate.mjs');
const runWith = (input: SimInput, args: string[]) => execFileSync(process.execPath, [cli, ...args], { input: JSON.stringify(input), stdio: 'pipe' }).toString();

// The simulate command alone, bundled as packages/cli/build.mjs bundles it, into a directory of its own: the build
// script also compiles the native standings engine where cargo is, which these tests don't use.
beforeAll(async () => {
  await build({
    entryPoints: [join(repo, 'packages/cli/src/simulate.ts')],
    outfile: cli,
    bundle: true,
    platform: 'node',
    format: 'esm',
    target: 'node20',
    external: ['highs'],
    logLevel: 'silent',
  });
}, 60_000);

afterAll(() => rmSync(dir, { recursive: true, force: true }));

describe('the simulate command, paired', () => {
  const input = simInputFrom(2024, { unplayed: 32, sims: 500 });
  const ids = input.games.filter((g) => g.status === 'scheduled').slice(0, 3).map((g) => g.id);
  const run = (args: string[]) => runWith(input, args);

  it('splits the sims across threads and gives what one process does', () => {
    const { runtime_ms: runtime, ...out } = JSON.parse(run(['--threads=3', `--paired-games=${ids.join(',')}`, '--paired-sims=2500']));

    expect(runtime).toBeGreaterThan(0);
    expect(out).toEqual(simulatePaired(input, ids, 2500));
  });

  it('refuses a game that is not still to play, and a bad count', () => {
    const final = input.games.find((g) => g.status === 'final')!.id;
    expect(() => run([`--paired-games=${final}`])).toThrow(/not a game still to play/);
    expect(() => run([`--paired-games=${ids[0]}`, '--paired-sims=0'])).toThrow(/paired sims must be an integer in 1\.\.10,000,000/);
    expect(() => run([`--paired-games=${ids[0]}`, '--paired-sims=1.5'])).toThrow(/bad paired sim count/);
  });
});

describe('the simulate command, clinch weeks', () => {
  const input = simInputFrom(2024, { unplayed: 48, sims: 500 });
  const run = (args: string[]) => runWith(input, args);

  it('splits the sims across threads, however few, and gives what one process does', () => {
    const { runtime_ms: runtime, ...out } = JSON.parse(run(['--threads=3', '--clinch-weeks=40']));
    const one = simulateClinchWeeks(input, 40);

    expect(runtime).toBeGreaterThan(0);
    // Every third sim per thread; the stripes say which sims each did.
    expect(out.diagnostics.stripes).toEqual([{ from: 0, step: 3, sims: 14 }, { from: 1, step: 3, sims: 13 }, { from: 2, step: 3, sims: 13 }]);
    expect({ ...out, diagnostics: { ...out.diagnostics, stripes: [] } }).toEqual({ ...one, diagnostics: { ...one.diagnostics, stripes: [] } });
  });

  it('stops at its time limit with the sims it did, and refuses bad requests', () => {
    const out = JSON.parse(run(['--threads=2', '--clinch-weeks=40', '--clinch-weeks-ms=1']));
    expect(out).toMatchObject({ sims: 0, requested: 40, diagnostics: { stopped: true } });
    expect(() => run(['--clinch-weeks=0'])).toThrow(/clinch weeks sims must be an integer in 1\.\.500, the main run's sims/);
    expect(() => run(['--clinch-weeks=501'])).toThrow(/in 1\.\.500/);
    expect(() => run(['--clinch-weeks=many'])).toThrow(/bad clinch weeks sim count/);
    expect(() => run(['--clinch-weeks=40', '--clinch-search-ms=-5'])).toThrow(/bad --clinch-search-ms/);
  });
});
