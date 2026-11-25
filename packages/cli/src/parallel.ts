// Scenario lists spread over worker processes (D77). A run given hours to make every list complete splits a week by
// team (a team's lists share what they find, so a team is the unit) and hands the teams to workers, each a child
// process running this CLI's `scenarios-worker` command with HiGHS loaded once. Several weeks can share one pool.
import { fork, type ChildProcess } from 'node:child_process';
import { computeScenarios, InputError, type IntegerSolver, type Scenario, type ScenarioOptions, type ScenariosOutput, type StandingsInput } from '@playoffodds/standings';

/**
 * What a job passes to `computeScenarios`: anything but the solver, which each worker loads, and the teams. Sent as
 * JSON, so no `Infinity` (it would arrive as null, and a time limit then as the default).
 */
export type JobOptions = Omit<ScenarioOptions, 'solver' | 'teams'>;

export interface ScenarioJob {
  id: string;
  /** Jobs with the same key share an input, which goes to each worker once. */
  inputKey: string;
  input: StandingsInput;
  teams: string[];
  options: JobOptions;
  /** A `Date.now()` time by which the job's searches stop: its total time limit is what's left when it starts. */
  deadline?: number;
}

export interface JobResult {
  id: string;
  output: ScenariosOutput | null;
  /** Why there's no output: the job failed, its worker died, or the run stopped first. */
  error: string | null;
  /** The job failed on its input (an `InputError`). */
  invalid?: boolean;
  /** The job never started: its time was up, or the run stopped first. */
  unstarted?: boolean;
  ms: number;
}

type ToWorker = { type: 'input'; key: string; input: StandingsInput } | { type: 'job'; id: string; key: string; teams: string[]; options: JobOptions };
type FromWorker = { type: 'ready' } | { type: 'result'; id: string; output: ScenariosOutput | null; error: string | null; invalid: boolean; ms: number };

export interface PoolOptions {
  /** How many workers at most (a whole number, at least 1). */
  workers: number;
  /** The CLI to fork (this bundle, or its source under tsx). */
  script: string;
  /** Node options for each worker, e.g. a larger heap. */
  execArgv?: string[];
  /** A `Date.now()` time at which workers still running are stopped and their jobs reported unfinished. */
  killAt?: number;
  onResult?: (r: JobResult) => void;
}

/**
 * Runs the jobs, in order, on up to `workers` workers at once, and reports each job once. A worker that dies is
 * replaced; one that dies before taking a job is tried again three times, then the jobs left are reported unstarted.
 * Workers are stopped if this process exits. One busy in a search can't see its coordinator die any other way, and
 * runs on to its job's deadline.
 */
export function runJobs(jobs: readonly ScenarioJob[], opts: PoolOptions): Promise<JobResult[]> {
  if (!Number.isInteger(opts.workers) || opts.workers < 1) throw new InputError(`workers must be a whole number, at least 1 (got ${opts.workers})`);
  return new Promise((resolve) => {
    const queue = [...jobs];
    const results: JobResult[] = [];
    const running = new Map<ChildProcess, { job: ScenarioJob; started: number } | null>();
    const sent = new Map<ChildProcess, Set<string>>();
    let killer: NodeJS.Timeout | null = null;
    let stopping = false;
    let failures = 0;
    let resolved = false;
    const killAll = () => {
      for (const w of running.keys()) w.kill();
    };
    process.once('exit', killAll);

    const finish = (r: JobResult) => {
      results.push(r);
      opts.onResult?.(r);
    };
    const done = () => {
      if (resolved || running.size > 0 || (queue.length > 0 && !stopping)) return;
      resolved = true;
      if (killer) clearTimeout(killer);
      process.removeListener('exit', killAll);
      for (const job of queue.splice(0)) finish({ id: job.id, output: null, error: 'not started: the run stopped', unstarted: true, ms: 0 });
      resolve(results);
    };
    /** A worker is gone (exited, failed to start, or a message to it failed): its job is reported, once. */
    const retire = (w: ChildProcess, reason: string) => {
      if (!running.has(w)) return;
      const current = running.get(w);
      running.delete(w);
      sent.delete(w);
      w.kill();
      if (current) {
        finish({ id: current.job.id, output: null, error: stopping ? "stopped at the run's end" : reason, ms: Date.now() - current.started });
        if (!stopping && queue.length > 0) start();
      } else {
        startFailed();
      }
      done();
    };
    /** A worker died before taking a job, or couldn't start: another is tried a few times, then the rest are given up. */
    const startFailed = () => {
      if (stopping || queue.length === 0) return;
      if (++failures <= 3) start();
      else if (running.size === 0) stopping = true;
    };
    const send = (w: ChildProcess, m: ToWorker) => {
      w.send(m, (err) => {
        if (err) retire(w, `sending to the worker failed: ${err.message}`);
      });
    };
    const next = (w: ChildProcess) => {
      const job = stopping ? undefined : queue.shift();
      if (!job) {
        // Nothing left for it: it goes quietly.
        running.delete(w);
        sent.delete(w);
        w.kill();
        done();
        return;
      }
      const left = job.deadline === undefined ? Infinity : job.deadline - Date.now();
      if (left <= 0) {
        finish({ id: job.id, output: null, error: 'not started: its time was up', unstarted: true, ms: 0 });
        next(w);
        return;
      }
      const keys = sent.get(w)!;
      if (!keys.has(job.inputKey)) {
        send(w, { type: 'input', key: job.inputKey, input: job.input });
        keys.add(job.inputKey);
      }
      const options = left < Infinity ? { ...job.options, totalTimeLimitMs: Math.min(job.options.totalTimeLimitMs ?? Infinity, left) } : job.options;
      running.set(w, { job, started: Date.now() });
      send(w, { type: 'job', id: job.id, key: job.inputKey, teams: job.teams, options });
    };
    const start = () => {
      if (resolved || stopping) return;
      let w: ChildProcess;
      try {
        w = fork(opts.script, ['scenarios-worker'], { execArgv: opts.execArgv ?? process.execArgv, stdio: ['ignore', 'ignore', 'inherit', 'ipc'] });
      } catch {
        startFailed();
        done();
        return;
      }
      running.set(w, null);
      sent.set(w, new Set());
      w.on('message', (m: FromWorker) => {
        if (!running.has(w)) return;
        if (m.type === 'ready') return next(w);
        const current = running.get(w);
        if (!current || current.job.id !== m.id) return;
        finish({ id: m.id, output: m.output, error: m.error, ...(m.invalid ? { invalid: true } : {}), ms: m.ms });
        next(w);
      });
      w.on('error', (err) => retire(w, `worker failed: ${err.message}`));
      w.on('exit', (code, signal) => retire(w, `worker exited (${signal ?? code})`));
    };
    if (opts.killAt !== undefined) {
      killer = setTimeout(() => {
        stopping = true;
        for (const w of [...running.keys()]) retire(w, "stopped at the run's end");
        done();
      }, Math.max(0, opts.killAt - Date.now()));
    }
    if (queue.length === 0) return done();
    for (let i = 0; i < Math.min(opts.workers, queue.length); i++) start();
  });
}

/** Serves jobs from a coordinator (`runJobs`) until it disconnects. */
export async function serveJobs(solver: () => Promise<IntegerSolver | undefined>): Promise<void> {
  const highs = await solver();
  const inputs = new Map<string, StandingsInput>();
  const reply = (m: FromWorker) => process.send!(m);
  process.on('message', (m: ToWorker) => {
    if (m.type === 'input') {
      inputs.set(m.key, m.input);
      return;
    }
    const started = Date.now();
    try {
      const input = inputs.get(m.key);
      if (input === undefined) throw new Error(`no input "${m.key}" was sent`);
      const output = computeScenarios(input, { ...m.options, teams: m.teams, ...(highs ? { solver: highs } : {}) });
      reply({ type: 'result', id: m.id, output, error: null, invalid: false, ms: Date.now() - started });
    } catch (e) {
      reply({ type: 'result', id: m.id, output: null, error: (e as Error).message, invalid: e instanceof InputError, ms: Date.now() - started });
    }
  });
  process.on('disconnect', () => process.exit(0));
  reply({ type: 'ready' });
}

/**
 * One week's outputs from jobs over different teams, as one run would give them: its lists in the same order
 * (clinches, then eliminations from a playoff spot or division, then from the top seed; stronger targets first; teams
 * in the input's order). Null if any job has no output.
 */
export function mergeOutputs(input: StandingsInput, outputs: readonly (ScenariosOutput | null)[], runtimeMs: number): ScenariosOutput | null {
  if (outputs.length === 0 || outputs.some((o) => o === null)) return null;
  const all = outputs as ScenariosOutput[];
  const teamOrder = new Map(input.teams.map((t, i) => [t.id, i]));
  const rank = (s: Scenario) => (s.outcome === 'clinch' ? 0 : s.target === 'top_seed' ? 2 : 1);
  const strength = (s: Scenario) => (s.outcome === 'clinch' ? ['top_seed', 'division', 'playoffs'] : ['playoffs', 'division', 'top_seed']).indexOf(s.target);
  const scenarios = all
    .flatMap((o) => o.scenarios)
    .sort((x, y) => rank(x) - rank(y) || strength(x) - strength(y) || teamOrder.get(x.team)! - teamOrder.get(y.team)!);
  return { ...all[0]!, scenarios, solver: all.every((o) => o.solver), runtime_ms: runtimeMs };
}
