// When each team clinches (features/14 §9, D89): in each of the main run's sims, replayed with the same draws, the
// first week after which each team had clinched each target it reaches in that sim, or (one that misses the playoffs)
// been eliminated. A claim is proved as the clinch statuses are, by the exact search on the sim's results through that
// week (simulated games have no scores, so a claim never rests on points). A claim, once true, stays true as games are
// played, so the first week is found by a binary search over the weeks; a team that misses a target in the sim never
// clinched it, so only the teams that reach a target are searched for it.
import { exactSearch, InputError, SeasonState, STANDINGS_VERSION, type ClinchQuestion, type ClinchTarget, type Outcome } from '@playoffodds/standings';
import { KeyedRng } from './rng';
import { prepareRun, replayDrawer, tiebreakDraws, type PreparedRun } from './simulate';
import type { ClinchWeeksOutput, ClinchWeekTarget, SimInput } from './types';
import { ENGINE_VERSION } from './version';

/** The counted targets, in the order of a team's slots. */
export const CLINCH_WEEK_TARGETS: readonly ClinchWeekTarget[] = ['playoffs', 'division', 'top_seed', 'eliminated'];
const PLAYOFFS = 0;
const DIVISION = 1;
const TOP_SEED = 2;
const ELIMINATED = 3;
const X = CLINCH_WEEK_TARGETS.length;

export interface ClinchWeeksOptions {
  /** Per search (default 10 s); one that runs out proves nothing. */
  searchMs?: number;
  /** A node budget per search instead, so tests get the same answer on any machine. */
  maxNodes?: number;
  /** Start no sim after this instant (`Date.now()`); the sims done so far are the output. */
  stopAt?: number;
  /**
   * After `stopAt`, how long a sim under way may go on (default 60 s): one still searching then is dropped whole, so a
   * caller's timeout never loses the sims done. Searches never run past it.
   */
  graceMs?: number;
}

/** What every range of a run shares: plain data, so worker threads get the same plan. */
export interface ClinchWeeksPlan {
  /** The weeks with games still to play, in order: a claim is checked after each. */
  weeks: number[];
  /** Per remaining game (in the evaluator's `remaining` order), the index in `weeks` of its week. */
  gameWeek: number[];
  /** Per team and target (t * 4 + x): 1 when already decided before any game left. */
  decided: number[];
  /** Per team and target: 1 when its search before any game left ran out, so it isn't counted (it may be decided). */
  unknown: number[];
  /** Searches the plan ran, those that ran out, and those left unverified. */
  searches: number;
  timedOut: number;
  unverified: number;
}

/** Additive counts from a set of sims. */
export interface ClinchWeeksTallies {
  sims: number;
  /** Per team, target and week index: ((t * 4 + x) * weeks + w). */
  counts: Int32Array;
  searches: number;
  timedOut: number;
  /** Searches whose completion against the claim rested on a choice not refined even at depth 64: no answer. */
  unverified: number;
  onTiebreak: number;
  unproved: number;
  stopped: boolean;
  /** The sims done: per range, `sims` of from, from + step, ... */
  stripes: { from: number; step: number; sims: number }[];
}

/** A search's answer: proved (true), a completion against it found (false), or out of time (null). */
export type Proof = boolean | null;

/** How a claim's first week was settled: proved there, by the last week's tiebreakers, or never proved in time. */
export type FirstWeekEnd = 'proved' | 'tiebreak' | 'unproved';

/**
 * The first week index in [0, hi] after which a claim is proved, from `prove` for a week. Proved stays proved as games
 * are played, so a binary search; but a search that runs out says nothing, so on one the weeks before it are tried in
 * order and the search goes on after it. `known`: already proved after `hi` (a stronger claim was).
 * - A completion against the claim even after the last week (`hi`) means only tiebreakers no result settles decide it
 *   (a coin toss, points); the league settles those once the week is played, so it comes in that week (`tiebreak`).
 * - A claim no search proved in time comes in the last week too (`unproved`).
 */
export function firstProvedWeek(prove: (w: number) => Proof, hi: number, known: boolean): { week: number; end: FirstWeekEnd } {
  let best = known ? hi : -1;
  if (!known) {
    const last = prove(hi);
    if (last === false) return { week: hi, end: 'tiebreak' };
    if (last === true) best = hi;
  }
  let lo = 0;
  let top = best >= 0 ? best : hi;
  while (lo < top) {
    const mid = (lo + top) >> 1;
    const r = prove(mid);
    if (r === true) {
      best = top = mid;
    } else if (r === false) {
      lo = mid + 1;
    } else {
      for (let w = lo; w < mid; w++) if (prove(w) === true) return { week: w, end: 'proved' };
      lo = mid + 1;
    }
  }
  return best >= 0 ? { week: best, end: 'proved' } : { week: hi, end: 'unproved' };
}

/** A clinch-weeks run's sim count: the main run's first sims, so at most its `params.sims`. */
export function validateClinchWeeksSims(sims: number, mainSims: number): void {
  if (!Number.isInteger(sims) || sims < 1 || sims > mainSims) {
    throw new InputError(`clinch weeks sims must be an integer in 1..${mainSims}, the main run's sims`);
  }
}

/** Refinement depth for a completion the default depth left unverified, as the scenarios take it (scenarios.ts). */
const DEEP_REFINEMENT = 64;

/** One search's answer, and whether it ran at all (none starts once the grace is over) and ran out. */
interface Search {
  proof: Proof;
  started: boolean;
  timedOut: boolean;
  unverified: boolean;
}

/**
 * The exact search as a proof: true when no completion against the claim exists, false for one found and verified. A
 * completion that rests on a strength-of-victory or schedule choice the search didn't refine may not be real, so it's
 * searched again refined to depth 64, and is no answer (null) if still unverified, as is a search that runs out.
 */
function search(run: PreparedRun, state: SeasonState, team: number, target: ClinchTarget, question: ClinchQuestion, limits: Limits): Search {
  const { index: idx, rules } = run.evaluator;
  const deadline = limits.deadline();
  if (deadline === null) return { proof: null, started: false, timedOut: false, unverified: false };
  let r = exactSearch(idx, state, rules, team, target, question, { deadline, ...limits.nodes });
  // Within the same deadline: one budget per claim and week, however it's spent.
  if (r.found === true && r.unverified) r = exactSearch(idx, state, rules, team, target, question, { deadline, refineDepth: DEEP_REFINEMENT, ...limits.nodes });
  if (r.found === null) return { proof: null, started: true, timedOut: true, unverified: false };
  if (r.found && r.unverified) return { proof: null, started: true, timedOut: false, unverified: true };
  return { proof: !r.found, started: true, timedOut: false, unverified: false };
}

/** Thrown inside a sim when the grace after `stopAt` is over: the sim is dropped whole. */
const OUT_OF_TIME = Symbol('out of time');

/** Per-search limits: a node budget (tests), or time, never past the grace after `stopAt`. */
class Limits {
  readonly nodes: { maxNodes?: number };
  private readonly searchMs: number;
  private readonly hardStop: number;

  constructor(opts: ClinchWeeksOptions) {
    this.nodes = opts.maxNodes === undefined ? {} : { maxNodes: opts.maxNodes };
    this.searchMs = opts.maxNodes === undefined ? (opts.searchMs ?? 10_000) : Infinity;
    this.hardStop = opts.stopAt === undefined ? Infinity : opts.stopAt + (opts.graceMs ?? 60_000);
  }

  /** The next search's deadline (`performance.now()` time), or null once the grace is over. */
  deadline(): number | null {
    const left = this.hardStop - Date.now();
    return left <= 0 ? null : performance.now() + Math.min(this.searchMs, left);
  }

  /** Whether the grace is over. */
  over(): boolean {
    return Date.now() >= this.hardStop;
  }
}

/** The weeks left and the claims already decided, once per run. */
export function clinchWeeksPlan(run: PreparedRun, opts: ClinchWeeksOptions = {}): ClinchWeeksPlan {
  const { evaluator, input, n } = run;
  const { index: idx, remaining, rules, baseline } = evaluator;
  const weekOfGame = new Map(input.games.map((g) => [g.id, g.week]));
  const gameWeeks = remaining.map((g) => weekOfGame.get(idx.gameIds[g]!) ?? (() => { throw new InputError(`game ${idx.gameIds[g]} has no week`); })());
  const weeks = [...new Set(gameWeeks)].sort((a, b) => a - b);
  const plan: ClinchWeeksPlan = {
    weeks, gameWeek: gameWeeks.map((w) => weeks.indexOf(w)), decided: new Array(n * X).fill(0), unknown: new Array(n * X).fill(0),
    searches: 0, timedOut: 0, unverified: 0,
  };
  const limits = new Limits(opts);
  const ask = (team: number, target: ClinchTarget, question: ClinchQuestion): Proof => {
    const s = search(run, baseline, team, target, question, limits);
    if (s.started) plan.searches++;
    if (s.timedOut) plan.timedOut++;
    if (s.unverified) plan.unverified++;
    return s.proof;
  };
  const hasTopSeed = rules.format.byes > 0;
  for (let t = 0; t < n; t++) {
    // The targets nest: the top seed clinched is the division clinched, and the division a playoff spot.
    let top = hasTopSeed ? ask(t, 'top_seed', 'clinched') : false;
    let division = top === true ? true : ask(t, 'division', 'clinched');
    let playoffs = division === true ? true : ask(t, 'playoffs', 'clinched');
    // And the other way: a completion that misses the playoffs misses the division, and one that misses the division
    // misses the top seed, so none of those is clinched yet either.
    if (playoffs === false && division === null) division = false;
    if (division === false && top === null) top = false;
    const out = playoffs === true ? false : ask(t, 'playoffs', 'eliminated');
    // Eliminated, it can reach none of them.
    if (out === true) {
      top = top ?? false;
      division = division ?? false;
      playoffs = playoffs ?? false;
    }
    ([[TOP_SEED, top], [DIVISION, division], [PLAYOFFS, playoffs], [ELIMINATED, out]] as const).forEach(([x, proof]) => {
      plan.decided[t * X + x] = proof === true ? 1 : 0;
      plan.unknown[t * X + x] = proof === null ? 1 : 0;
    });
  }
  return plan;
}

export function emptyClinchWeeksTallies(run: PreparedRun, plan: ClinchWeeksPlan): ClinchWeeksTallies {
  return { sims: 0, counts: new Int32Array(run.n * X * plan.weeks.length), searches: 0, timedOut: 0, unverified: 0, onTiebreak: 0, unproved: 0, stopped: false, stripes: [] };
}

export function mergeClinchWeeksTallies(into: ClinchWeeksTallies, from: ClinchWeeksTallies): ClinchWeeksTallies {
  into.sims += from.sims;
  for (let i = 0; i < into.counts.length; i++) into.counts[i]! += from.counts[i]!;
  into.searches += from.searches;
  into.timedOut += from.timedOut;
  into.unverified += from.unverified;
  into.onTiebreak += from.onTiebreak;
  into.unproved += from.unproved;
  into.stopped ||= from.stopped;
  into.stripes = [...into.stripes, ...from.stripes];
  return into;
}

/**
 * Sims from, from + step, ... below to, each with the results the main run gives it and its season ended as the main
 * run ends it (the same tiebreak draws). With threads taking every step-th sim, those done when time runs out are
 * nearly the first ones, and `stripes` says which. No sim starts after `opts.stopAt`; one still searching when the
 * grace after it is over is dropped whole. So how many sims are done, and the last one, can depend on how long sims
 * take, which depends on their results: a small effect at hundreds of sims, and none when every sim is done.
 */
export function clinchWeeksRange(run: PreparedRun, plan: ClinchWeeksPlan, from: number, to: number, opts: ClinchWeeksOptions = {}, step = 1): ClinchWeeksTallies {
  const { evaluator, input, n } = run;
  const { index: idx, remaining, rules, baseline } = evaluator;
  if (!Number.isInteger(step) || step < 1) throw new InputError(`bad step between sims: ${step}`);
  const W = plan.weeks.length;
  const tallies = emptyClinchWeeksTallies(run, plan);
  if (W === 0) {
    for (let sim = from; sim < to; sim += step) tallies.sims++;
    tallies.stripes = [{ from, step, sims: tallies.sims }];
    return tallies;
  }
  const conferences = idx.conferenceNames.length;
  const rng = new KeyedRng(input.params.seed);
  const draw = replayDrawer(run);
  const world = evaluator.newWorld();
  const outcomes: Outcome[] = new Array(remaining.length);
  /** The sim's results through each week, built when first searched. */
  const states: (SeasonState | null)[] = new Array(W).fill(null);
  const limits = new Limits(opts);
  const reached = new Uint8Array(n * X);
  const hasTopSeed = rules.format.byes > 0;
  /** This sim's counts (slots in `tallies.counts`), and its claims' ends, added once the sim is done. */
  const pending: number[] = [];
  const ends = { tiebreak: 0, unproved: 0 };

  const stateAfter = (w: number): SeasonState => {
    let s = states[w];
    if (!s) {
      s = new SeasonState(idx);
      s.copyFrom(baseline);
      for (let k = 0; k < remaining.length; k++) if (plan.gameWeek[k]! <= w) s.apply(remaining[k]!, outcomes[k]!);
      states[w] = s;
    }
    return s;
  };
  const prover = (team: number, target: ClinchTarget, question: ClinchQuestion) => (w: number): Proof => {
    const s = search(run, stateAfter(w), team, target, question, limits);
    if (!s.started) throw OUT_OF_TIME;
    tallies.searches++;
    if (s.unverified) tallies.unverified++;
    if (s.timedOut) {
      tallies.timedOut++;
      if (limits.over()) throw OUT_OF_TIME;
    }
    return s.proof;
  };
  const first = (team: number, target: ClinchTarget, question: ClinchQuestion, hi: number, known: boolean) => {
    const found = firstProvedWeek(prover(team, target, question), hi, known);
    if (found.end === 'tiebreak') ends.tiebreak++;
    if (found.end === 'unproved') ends.unproved++;
    return found;
  };
  const skip = (t: number, x: number) => plan.decided[t * X + x] || plan.unknown[t * X + x];

  for (let sim = from; sim < to; sim += step) {
    if (opts.stopAt !== undefined && Date.now() >= opts.stopAt) {
      tallies.stopped = true;
      break;
    }
    draw(rng, sim, outcomes);
    world.reset();
    for (let k = 0; k < remaining.length; k++) world.apply(remaining[k]!, outcomes[k]!);
    const result = world.resolve(tiebreakDraws(rng, sim));
    reached.fill(0);
    for (let c = 0; c < conferences; c++) {
      result.seeds[c]!.forEach((team, i) => {
        reached[team * X + PLAYOFFS] = 1;
        if (i === 0 && hasTopSeed) reached[team * X + TOP_SEED] = 1;
      });
    }
    for (let t = 0; t < n; t++) {
      if (result.divisionWinner[t]) reached[t * X + DIVISION] = 1;
      if (!reached[t * X + PLAYOFFS]) reached[t * X + ELIMINATED] = 1;
    }
    states.fill(null);
    pending.length = 0;
    ends.tiebreak = ends.unproved = 0;

    try {
      for (let t = 0; t < n; t++) {
        // The targets nest: a top seed proved by a week is a division proved by then, and a division a playoff spot.
        let hi = W - 1;
        let known = false;
        for (const [x, target] of [[TOP_SEED, 'top_seed'], [DIVISION, 'division'], [PLAYOFFS, 'playoffs']] as const) {
          if (!reached[t * X + x] || skip(t, x)) continue;
          const found = first(t, target, 'clinched', hi, known);
          pending.push((t * X + x) * W + found.week);
          // Only a proved claim bounds the weaker ones.
          if (found.end === 'proved') {
            hi = found.week;
            known = true;
          }
        }
        if (reached[t * X + ELIMINATED] && !skip(t, ELIMINATED)) pending.push((t * X + ELIMINATED) * W + first(t, 'playoffs', 'eliminated', W - 1, false).week);
      }
    } catch (e) {
      if (e !== OUT_OF_TIME) throw e;
      tallies.stopped = true;
      break;
    }
    for (const slot of pending) tallies.counts[slot]!++;
    tallies.onTiebreak += ends.tiebreak;
    tallies.unproved += ends.unproved;
    tallies.sims++;
  }
  tallies.stripes = [{ from, step, sims: tallies.sims }];
  return tallies;
}

export function summarizeClinchWeeks(run: PreparedRun, plan: ClinchWeeksPlan, tallies: ClinchWeeksTallies, requested: number): Omit<ClinchWeeksOutput, 'runtime_ms'> {
  const { evaluator, input } = run;
  const W = plan.weeks.length;
  const teams: ClinchWeeksOutput['teams'] = {};
  const decided: ClinchWeeksOutput['decided'] = {};
  const undecided: ClinchWeeksOutput['undecided'] = {};
  evaluator.index.teamIds.forEach((id, t) => {
    CLINCH_WEEK_TARGETS.forEach((target, x) => {
      if (plan.decided[t * X + x]) (decided[id] ??= []).push(target);
      if (plan.unknown[t * X + x]) (undecided[id] ??= []).push(target);
      const counts = Array.from(tallies.counts.subarray((t * X + x) * W, (t * X + x + 1) * W));
      if (counts.some((c) => c > 0)) (teams[id] ??= {})[target] = counts;
    });
  });
  return {
    schema: 'clinch-weeks-output/1',
    engine_version: ENGINE_VERSION,
    standings_version: STANDINGS_VERSION,
    rules_id: evaluator.rules.id,
    seed: input.params.seed,
    sims: tallies.sims,
    requested,
    weeks: plan.weeks,
    teams,
    decided,
    undecided,
    diagnostics: {
      searches: plan.searches + tallies.searches,
      timed_out: plan.timedOut + tallies.timedOut,
      unverified: plan.unverified + tallies.unverified,
      on_tiebreak: tallies.onTiebreak,
      unproved: tallies.unproved,
      stopped: tallies.stopped,
      stripes: tallies.stripes,
    },
  };
}

/** Clinch weeks over the main run's first `sims` sims (all of them by default). Pure: the caller does I/O and timing. */
export function simulateClinchWeeks(input: SimInput, sims = input.params.sims, opts: ClinchWeeksOptions = {}): Omit<ClinchWeeksOutput, 'runtime_ms'> {
  const run = prepareRun(input);
  validateClinchWeeksSims(sims, input.params.sims);
  const plan = clinchWeeksPlan(run, opts);
  return summarizeClinchWeeks(run, plan, clinchWeeksRange(run, plan, 0, sims, opts), sims);
}
