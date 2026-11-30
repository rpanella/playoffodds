// node standings.mjs standings [--trace] < standings-input.json > standings-output.json
// node standings.mjs clinch < standings-input.json > clinch-output.json
// node standings.mjs scenarios [--workers N] [--uncapped] [--total-ms MS] < standings-input.json (with week on each game, clinch_statuses, and
//   optionally earlier_scenarios: earlier runs whose ways are carried in, D86, each its input and output or the files
//   holding them, `input_file` and `output_file`, gzipped if named .gz) > scenarios-output.json
// node standings.mjs reprove < standings-input.json (with claims, and optional time limits) > reprove-output.json
// node standings.mjs scenarios-worker: a worker for `scenarios --workers`, forked by it (D77)
// Any command reads its input from `--in FILE` instead of stdin, and writes its output to `--out FILE` instead of stdout;
// `scenarios` then prints a summary of it (its week, lists, incomplete lists, lists resting on the solver, runtime and
// what became of the earlier runs).
import {
  computeClinch,
  computeScenarios,
  computeStandings,
  InputError,
  prepareSeason,
  reproveClaims,
  type ClinchStatus,
  type EarlierReport,
  type EarlierScenarios,
  type IntegerSolver,
  type ScenariosOutput,
  type ReproveClaim,
  type StandingsInput,
} from '@playoffodds/standings';
import { readInputJson, readJsonFile, run } from './io';
import { mergeOutputs, runJobs, serveJobs } from './parallel';

const [command, ...flags] = process.argv.slice(2);
/** A flag's whole-number value (`--name value`, at least 1), or `fallback` without the flag. */
const count = (name: string, fallback: number): number => {
  const i = flags.indexOf(name);
  if (i < 0) return fallback;
  const value = Number(flags[i + 1]);
  if (!Number.isSafeInteger(value) || value < 1) throw new InputError(`${name} needs a whole number, at least 1 (got ${flags[i + 1] ?? 'nothing'})`);
  return value;
};
/** A flag's value (`--name value`), or undefined without the flag or its value. */
const text = (name: string): string | undefined => {
  const i = flags.indexOf(name);
  const value = i < 0 ? undefined : flags[i + 1];
  return value === undefined || value.startsWith('--') ? undefined : value;
};
const inPath = text('--in');

/** An earlier run for `scenarios` (D86): its input and output, or the files holding them, and optionally its `id`. */
type EarlierSource = Partial<EarlierScenarios> & { input_file?: string; output_file?: string };
const loadEarlier = (e: EarlierSource): EarlierScenarios => {
  const input = e.input ?? (e.input_file !== undefined ? readJsonFile<StandingsInput>(e.input_file) : undefined);
  const output = e.output ?? (e.output_file !== undefined ? readJsonFile<ScenariosOutput>(e.output_file) : undefined);
  if (input === undefined || output === undefined) throw new InputError('each of earlier_scenarios needs an input and an output, or their files');
  return { ...(e.id === undefined ? {} : { id: e.id }), input, output };
};
/** What a caller of a long `scenarios` run needs from it without reading its output. */
const scenariosSummary = (o: ScenariosOutput) => ({
  week: o.week,
  games: o.games.length,
  lists: o.scenarios.length,
  incomplete: o.scenarios.filter((sc) => !sc.complete).length,
  by_solver: o.scenarios.filter((sc) => sc.by_solver).length,
  runtime_ms: o.runtime_ms,
  earlier: o.earlier ?? [],
});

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

if (command === 'scenarios-worker') await serveJobs(solver);
else await run(async () => {
  if (command === 'standings') return computeStandings(await readInputJson<StandingsInput>(inPath), { trace: flags.includes('--trace') });
  if (command === 'clinch') {
    const input = await readInputJson<StandingsInput>(inPath);
    const highs = await solver();
    return computeClinch(input, highs ? { solver: highs } : {});
  }
  if (command === 'scenarios') {
    // The statuses from `clinch` for the same input: targets already settled get no scenarios.
    const input = await readInputJson<StandingsInput & { clinch_statuses?: ClinchStatus[]; earlier_scenarios?: EarlierSource[] }>(inPath);
    // Earlier runs this week whose ways still hold (D86). One whose files can't be read is left out, as one that doesn't
    // qualify is, and the output says why: it only saves searching.
    const unread: EarlierReport[] = [];
    const loaded = (input.earlier_scenarios ?? []).flatMap((e) => {
      try {
        return [loadEarlier(e)];
      } catch (err) {
        unread.push({ ...(e.id === undefined ? {} : { id: e.id }), as_of: null, used: false, reason: (err as Error).message, ways: 0 });
        return [];
      }
    });
    const earlier = input.earlier_scenarios === undefined ? {} : { earlier: loaded };
    const reported = (o: ScenariosOutput): ScenariosOutput => (unread.length === 0 ? o : { ...o, earlier: [...unread, ...(o.earlier ?? [])] });
    // A run given hours to make every list complete (D76, D77): no caps, the week's teams across worker processes.
    const workers = count('--workers', 1);
    const totalMs = count('--total-ms', 240_000);
    const uncapped = flags.includes('--uncapped');
    const one = async () => {
      const highs = await solver();
      return computeScenarios(input, { statuses: input.clinch_statuses, uncapped, totalTimeLimitMs: totalMs, ...earlier, ...(highs ? { solver: highs } : {}) });
    };
    if (workers === 1) return reported(await one());
    prepareSeason(input); // bad input fails here, as in one run, before any worker starts
    // A team with every target settled has no lists; any other may (a target with no status is searched).
    const settled = (team: string) =>
      (['playoffs', 'division', 'top_seed'] as const).every((target) => input.clinch_statuses?.some((st) => st.team === team && st.target === target && st.status !== 'alive'));
    const teams = input.teams.map((t) => t.id).filter((id) => !settled(id));
    if (teams.length === 0) return reported(await one());
    const started = Date.now();
    // Stopped by a signal, the workers go too (on exit).
    for (const signal of ['SIGINT', 'SIGTERM'] as const) process.once(signal, () => process.exit(1));
    const results = await runJobs(
      teams.map((team) => ({ id: team, inputKey: 'week', input, teams: [team], options: { statuses: input.clinch_statuses, uncapped, ...earlier }, deadline: started + totalMs })),
      { workers, script: process.argv[1]! },
    );
    const failed = results.find((r) => r.output === null && !r.unstarted);
    if (failed) throw failed.invalid ? new InputError(failed.error ?? 'invalid input') : new Error(`scenarios for ${failed.id}: ${failed.error}`);
    // A team the time ran out before gets its lists unsearched and incomplete, as in one run that runs out of time.
    const highs = results.some((r) => r.unstarted) ? await solver() : undefined;
    const byTeam = new Map(results.map((r) => [r.id, r.output ?? computeScenarios(input, { statuses: input.clinch_statuses, teams: [r.id], totalTimeLimitMs: 1, ...earlier, ...(highs ? { solver: highs } : {}) })]));
    const merged = mergeOutputs(input, teams.map((team) => byTeam.get(team)!), Date.now() - started);
    return merged === null ? null : reported(merged);
  }
  if (command === 'reprove') {
    // The solver's eliminations, searched again without it (D73).
    const input = await readInputJson<StandingsInput & { claims?: ReproveClaim[]; search_time_limit_ms?: number; total_time_limit_ms?: number }>(inPath);
    if (!Array.isArray(input.claims)) throw new InputError('reprove needs "claims"');
    return reproveClaims(input, input.claims, {
      ...(input.search_time_limit_ms !== undefined ? { searchTimeLimitMs: input.search_time_limit_ms } : {}),
      ...(input.total_time_limit_ms !== undefined ? { totalTimeLimitMs: input.total_time_limit_ms } : {}),
    });
  }
  throw new InputError(`unknown command: ${command ?? '(none)'}; expected "standings", "clinch", "scenarios" or "reprove"`);
}, text('--out'), (result) => (command === 'scenarios' ? scenariosSummary(result as ScenariosOutput) : {}));
