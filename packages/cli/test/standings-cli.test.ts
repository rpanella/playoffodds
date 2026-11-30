// The standings CLI's files for a long scenarios run (D86): input from `--in`, output to `--out` with a summary on stdout,
// and earlier runs read from their (gzipped) files, one that can't be read left out and reported.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';
import { describe, expect, it } from 'vitest';
import { computeScenarios, type ScenariosOutput, type StandingsInput } from '@playoffodds/standings';
import { randomSeason } from '../../standings/test/helpers';

const repo = fileURLToPath(new URL('../../../', import.meta.url));

describe('the scenarios command with files', () => {
  it('reads --in, writes --out with a summary, and carries earlier runs from their files', () => {
    const before = randomSeason(7001, 10, 7, 0, 0.75);
    let k = 0;
    for (const g of before.games) g.week = g.status === 'final' ? 1 : k++ < 4 ? 2 : 3;
    const earlier = computeScenarios(before, { totalTimeLimitMs: 20_000 });
    const first = before.games.find((g) => g.id === earlier.games[0])!;
    const input: StandingsInput = { ...before, games: before.games.map((g) => (g === first ? { ...g, status: 'final', home_score: 20, away_score: 10 } : g)) };

    const dir = mkdtempSync(join(tmpdir(), 'podds-cli-'));
    writeFileSync(join(dir, 'before.json.gz'), gzipSync(JSON.stringify(before)));
    writeFileSync(join(dir, 'earlier.json.gz'), gzipSync(JSON.stringify(earlier)));
    const missing = join(dir, 'gone.json.gz');
    writeFileSync(
      join(dir, 'in.json'),
      JSON.stringify({
        ...input,
        earlier_scenarios: [
          { id: 'gone', input_file: join(dir, 'before.json.gz'), output_file: missing },
          { id: 'kept', input_file: join(dir, 'before.json.gz'), output_file: join(dir, 'earlier.json.gz') },
        ],
      }),
    );
    const stdout = execFileSync(
      process.execPath,
      [join(repo, 'node_modules/tsx/dist/cli.mjs'), join(repo, 'packages/cli/src/standings.ts'), 'scenarios', '--total-ms', '20000', '--in', join(dir, 'in.json'), '--out', join(dir, 'out.json')],
      { encoding: 'utf8' },
    );
    const summary = JSON.parse(stdout);
    const output = JSON.parse(readFileSync(join(dir, 'out.json'), 'utf8')) as ScenariosOutput;

    expect(output.scenarios.length).toBeGreaterThan(0);
    expect(summary).toEqual({
      week: output.week,
      games: output.games.length,
      lists: output.scenarios.length,
      incomplete: output.scenarios.filter((sc) => !sc.complete).length,
      by_solver: output.scenarios.filter((sc) => sc.by_solver).length,
      runtime_ms: output.runtime_ms,
      earlier: output.earlier,
    });
    expect(output.earlier).toEqual([
      { id: 'gone', as_of: null, used: false, reason: expect.stringContaining(`can't read ${missing}`), ways: 0 },
      { id: 'kept', as_of: null, used: true, ways: expect.any(Number) },
    ]);
    expect(output.scenarios.some((sc) => (sc.earlier_ways ?? 0) > 0)).toBe(true);
  }, 60_000);
});
