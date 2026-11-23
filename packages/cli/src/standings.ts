// node standings.mjs standings [--trace] < standings-input.json > standings-output.json
// node standings.mjs clinch < standings-input.json > clinch-output.json
// node standings.mjs scenarios < standings-input.json (with week on each game, and clinch_statuses) > scenarios-output.json
import { computeClinch, computeScenarios, computeStandings, InputError, type ClinchStatus, type StandingsInput } from '@playoffodds/standings';
import { readStdinJson, run } from './io';

const [command, ...flags] = process.argv.slice(2);

await run(async () => {
  if (command === 'standings') return computeStandings(await readStdinJson<StandingsInput>(), { trace: flags.includes('--trace') });
  if (command === 'clinch') return computeClinch(await readStdinJson<StandingsInput>());
  if (command === 'scenarios') {
    // The statuses from `clinch` for the same input: targets already settled get no scenarios.
    const input = await readStdinJson<StandingsInput & { clinch_statuses?: ClinchStatus[] }>();
    return computeScenarios(input, { statuses: input.clinch_statuses });
  }
  throw new InputError(`unknown command: ${command ?? '(none)'}; expected "standings", "clinch" or "scenarios"`);
});
