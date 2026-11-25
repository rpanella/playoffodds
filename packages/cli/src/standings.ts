// node standings.mjs standings [--trace] < standings-input.json > standings-output.json
// node standings.mjs clinch < standings-input.json > clinch-output.json
// node standings.mjs scenarios < standings-input.json (with week on each game, and clinch_statuses) > scenarios-output.json
// node standings.mjs reprove < standings-input.json (with claims, and optional time limits) > reprove-output.json
import {
  computeClinch,
  computeScenarios,
  computeStandings,
  InputError,
  reproveEliminations,
  type ClinchStatus,
  type IntegerSolver,
  type ReproveClaim,
  type StandingsInput,
} from '@playoffodds/standings';
import { readStdinJson, run } from './io';

const [command, ...flags] = process.argv.slice(2);

/**
 * HiGHS for the eliminations the exact search can't settle (D73). It runs only here, in the clinch job: the standings
 * package doesn't depend on it. Without it (not installed, or it fails to load) the searches run on their own, and
 * the output says so (`solver: false`).
 */
async function solver(): Promise<IntegerSolver | undefined> {
  try {
    const { default: load } = await import('highs');
    return (await load()) as unknown as IntegerSolver;
  } catch {
    return undefined;
  }
}

await run(async () => {
  if (command === 'standings') return computeStandings(await readStdinJson<StandingsInput>(), { trace: flags.includes('--trace') });
  if (command === 'clinch') {
    const input = await readStdinJson<StandingsInput>();
    const highs = await solver();
    return computeClinch(input, highs ? { solver: highs } : {});
  }
  if (command === 'scenarios') {
    // The statuses from `clinch` for the same input: targets already settled get no scenarios.
    const input = await readStdinJson<StandingsInput & { clinch_statuses?: ClinchStatus[] }>();
    const highs = await solver();
    return computeScenarios(input, { statuses: input.clinch_statuses, ...(highs ? { solver: highs } : {}) });
  }
  if (command === 'reprove') {
    // The solver's eliminations, searched again without it (D73).
    const input = await readStdinJson<StandingsInput & { claims?: ReproveClaim[]; search_time_limit_ms?: number; total_time_limit_ms?: number }>();
    if (!Array.isArray(input.claims)) throw new InputError('reprove needs "claims"');
    return reproveEliminations(input, input.claims, {
      ...(input.search_time_limit_ms !== undefined ? { searchTimeLimitMs: input.search_time_limit_ms } : {}),
      ...(input.total_time_limit_ms !== undefined ? { totalTimeLimitMs: input.total_time_limit_ms } : {}),
    });
  }
  throw new InputError(`unknown command: ${command ?? '(none)'}; expected "standings", "clinch", "scenarios" or "reprove"`);
});
