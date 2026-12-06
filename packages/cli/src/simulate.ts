// node simulate.mjs [--threads=N] < sim-input.json > sim-output.json
// node simulate.mjs --paired-games=ID,ID,... [--paired-sims=N] [--threads=N] < sim-input.json > paired-output.json
//
// Splits sims across worker threads. Draws are keyed per sim, so the output is identical for
// any thread count. Default threads: PODDS_SIM_THREADS, else min(available cores, 8).
//
// With --paired-games, paired runs instead (features/13 §2): each of those games forced both ways on the same sims,
// N of them (default: the input's params.sims).
import { availableParallelism } from 'node:os';
import { isMainThread, parentPort, Worker, workerData } from 'node:worker_threads';
import { InputError } from '@playoffodds/standings';
import {
  emptyPairedTallies,
  emptyTallies,
  mergePairedTallies,
  mergeTallies,
  pairedGames,
  prepareRun,
  simulatePairedRange,
  simulateRange,
  summarize,
  summarizePaired,
  validatePairedSims,
  type PairedTallies,
  type SimInput,
  type Tallies,
} from '@playoffodds/engine';
import { readInputJson, run } from './io';

interface Job {
  input: SimInput;
  from: number;
  to: number;
  /** For paired runs: the games' IDs. */
  paired?: string[];
}

function flag(name: string): string | undefined {
  return process.argv.find((a) => a.startsWith(`--${name}=`))?.slice(name.length + 3);
}

function threadCount(): number {
  const value = flag('threads') ?? process.env.PODDS_SIM_THREADS;
  if (value === undefined) return Math.min(availableParallelism(), 8);
  const n = Number(value);
  if (!Number.isInteger(n) || n < 1) throw new InputError(`bad thread count: ${value}`);
  return n;
}

function pairedSims(input: SimInput): number {
  const value = flag('paired-sims');
  if (value === undefined) return input.params.sims;
  const n = Number(value);
  if (!Number.isInteger(n)) throw new InputError(`bad paired sim count: ${value}`);
  validatePairedSims(n);
  return n;
}

function runInWorker<T>(job: Job): Promise<T> {
  return new Promise((resolve, reject) => {
    const worker = new Worker(new URL(import.meta.url), { workerData: job });
    worker.once('message', resolve);
    worker.once('error', reject);
    worker.once('exit', (code) => {
      if (code !== 0) reject(new Error(`simulation worker exited with code ${code}`));
    });
  });
}

/** Ranges of [0, sims) for the threads, at least 1,000 sims each. */
function ranges(sims: number, threads: number): [number, number][] {
  const parts = Math.min(threads, Math.ceil(sims / 1000));
  const size = Math.ceil(sims / Math.max(parts, 1));
  const out: [number, number][] = [];
  for (let from = 0; from < sims; from += size) out.push([from, Math.min(sims, from + size)]);
  return out;
}

if (isMainThread) {
  await run(async () => {
    const input = await readInputJson<SimInput>();
    const threads = threadCount();
    const started = performance.now();
    const prepared = prepareRun(input); // validates before any worker starts
    const pairedIds = flag('paired-games')?.split(',').filter((id) => id !== '');

    if (pairedIds !== undefined) {
      const games = pairedGames(prepared, pairedIds);
      const sims = pairedSims(input);
      const parts = ranges(sims, threads);
      const tallies = parts.length <= 1
        ? simulatePairedRange(prepared, games, 0, sims)
        : (await Promise.all(parts.map(([from, to]) => runInWorker<PairedTallies>({ input, from, to, paired: pairedIds }))))
            .reduce(mergePairedTallies, emptyPairedTallies(prepared, games));
      return { ...summarizePaired(prepared, games, tallies), runtime_ms: Math.round(performance.now() - started) };
    }

    const sims = input.params.sims;
    const parts = ranges(sims, threads);
    const tallies = parts.length <= 1
      ? simulateRange(prepared, 0, sims)
      : (await Promise.all(parts.map(([from, to]) => runInWorker<Tallies>({ input, from, to })))).reduce(mergeTallies, emptyTallies(prepared));
    return { ...summarize(prepared, tallies), runtime_ms: Math.round(performance.now() - started) };
  });
} else {
  const job = workerData as Job;
  const prepared = prepareRun(job.input);
  parentPort!.postMessage(
    job.paired === undefined
      ? simulateRange(prepared, job.from, job.to)
      : simulatePairedRange(prepared, pairedGames(prepared, job.paired), job.from, job.to),
  );
}
