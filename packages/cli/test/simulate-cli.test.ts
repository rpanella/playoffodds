// The simulate CLI's paired mode (features/13 §2, D88): flags parsed, sims split across worker threads and merged
// exactly as one process runs them, and a game that isn't still to play refused.
import { execFileSync } from 'node:child_process';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { beforeAll, describe, expect, it } from 'vitest';
import { simulatePaired } from '@playoffodds/engine';
import { simInputFrom } from '../../engine/test/helpers';

const repo = fileURLToPath(new URL('../../../', import.meta.url));
const cli = join(repo, 'packages/cli/dist/simulate.mjs');

describe('the simulate command, paired', () => {
  beforeAll(() => {
    execFileSync(process.execPath, [join(repo, 'packages/cli/build.mjs')], { stdio: 'pipe' });
  });

  const input = simInputFrom(2024, { unplayed: 32, sims: 500 });
  const ids = input.games.filter((g) => g.status === 'scheduled').slice(0, 3).map((g) => g.id);
  const run = (args: string[]) => execFileSync(process.execPath, [cli, ...args], { input: JSON.stringify(input), stdio: 'pipe' }).toString();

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
