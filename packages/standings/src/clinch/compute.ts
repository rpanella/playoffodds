import { prepareSeason } from '../standings';
import type { StandingsInput } from '../types';
import { STANDINGS_VERSION } from '../version';
import { exactSearch } from './exact';
import type { IntegerSolver } from './milp';
import type { ClinchQuestion, ClinchTarget } from './problem';

/** Bump when the clinch method changes; snapshots record it with each status (features/14 §3). */
export const CLINCH_METHOD = 'exact-tiebreaks@1';

export type ClinchState = 'clinched' | 'eliminated' | 'alive';

export interface ClinchStatus {
  team: string;
  target: ClinchTarget;
  status: ClinchState;
  /**
   * For an alive team: whether winning every remaining game clinches the target regardless of other results.
   * Null once the team has clinched or been eliminated, where it would only restate the status.
   */
  controls_destiny: boolean | null;
  /** A search hit its time limit: the `alive` status makes no claim, or `controls_destiny` is undecided (null). */
  timed_out: boolean;
  /** Eliminated or clinched as proved by the integer program (D73, D78), not the search; re-proved in the background. */
  by_solver: boolean;
}

/** `clinch-output/1`. */
export interface ClinchOutput {
  schema: 'clinch-output/1';
  engine_version: string;
  rules_id: string;
  method: string;
  league: string;
  season: number;
  as_of: string | null;
  targets: ClinchTarget[];
  statuses: ClinchStatus[];
  /** Whether an integer-program solver was given (D73). */
  solver: boolean;
  runtime_ms: number;
}

export interface ClinchOptions {
  /**
   * Per clinch or elimination search in the first pass, which every search gets. Nearly all finish in
   * milliseconds; one that doesn't waits for the second pass, so a slow one can't hold up the rest.
   */
  firstPassTimeLimitMs?: number;
  /**
   * Per search in the second pass, for those the first pass left open. In 2020–2025 the slowest proof took
   * about 20 s (2023 SF's playoff spot after week 14); a search that runs out is reported `alive` with `timed_out`.
   */
  timeLimitMs?: number;
  /** For the whole run, so a snapshot never waits too long on clinch statuses; later searches get what's left. */
  totalTimeLimitMs?: number;
  /**
   * Per controls-own-destiny search, in every pass (it isn't given more time later). Early in the season proving
   * it for weak teams can take millions of steps (week 2–4: up to seconds), and the answer is nearly always yes and
   * uninformative, so it gets a short budget; an undecided one is reported as null with `timed_out`.
   */
  destinyTimeLimitMs?: number;
  /** Skip controls-own-destiny entirely (all null), e.g. for history replays. */
  destiny?: boolean;
  /** A node budget per search instead of time, so tests get the same answer on any machine (one pass, at `timeLimitMs`). */
  maxNodes?: number;
  /** An integer-program solver (HiGHS) for eliminations from the top seed or the playoffs the search can't settle (D73). */
  solver?: IntegerSolver;
}

/**
 * Clinched, eliminated or alive for every team and target as of the input's results (features/14 §2–3), under
 * the real tiebreakers. Steps that depend on points in games not yet played count against the claim, so a claim
 * can still come later than the league's when the league knows something we can't (or a search times out).
 *
 * The targets nest: the top seed is a division winner and every division winner makes the playoffs (as in
 * `teamReaches`). So a division title clinches a playoff spot, a playoff elimination eliminates from the division
 * and the top seed, and a completion in which the team wins its division is one in which it makes the playoffs.
 * Each answer that follows from another is taken from it instead of searched: the cheap division search often
 * settles the costlier playoff one (2024 BUF after week 13: division in 17 steps, playoffs not in 10 minutes).
 */
export function computeClinch(input: StandingsInput, opts: ClinchOptions = {}): ClinchOutput {
  const started = performance.now();
  const { rules, idx, baseline } = prepareSeason(input);
  const end = started + (opts.totalTimeLimitMs ?? 180_000);
  const hasTopSeed = rules.format.byes > 0;
  const targets: ClinchTarget[] = ['playoffs', 'division', ...(hasTopSeed ? (['top_seed'] as const) : [])];

  // Answers (is there a witness?) per team, target, question and wins-out, kept across passes with the time each
  // search had: one that ran out is asked again only with more time.
  const known = new Map<string, { found: boolean | null; ms: number; bySolver: boolean }>();
  const ask = (team: number, target: ClinchTarget, question: ClinchQuestion, winsOut: boolean, ms: number): boolean | null => {
    const key = `${team}|${target}|${question}|${winsOut}`;
    const before = known.get(key);
    if (before && (before.found !== null || before.ms >= ms)) return before.found;
    if (performance.now() >= end) return null;
    const r = exactSearch(idx, baseline, rules, team, target, question, {
      winsOut,
      deadline: Math.min(performance.now() + ms, end),
      maxNodes: opts.maxNodes,
      ...(opts.solver ? { solver: opts.solver } : {}),
    });
    known.set(key, { found: r.found, ms, bySolver: r.solver === 'infeasible' });
    return r.found;
  };
  // Whether the team's elimination from a target (its clinch, for `clinched`), as last asked, was proved by the solver.
  const solved = (team: number, target: ClinchTarget, question: ClinchQuestion = 'eliminated') => known.get(`${team}|${target}|${question}|false`)?.bySolver === true;

  // A witness (true), none (false) or unknown (null), per target. "Miss" asks for a completion in which the team
  // misses the target (none: clinched); "make" for one in which it reaches it (none: eliminated).
  type Answers = Record<ClinchTarget, boolean | null>;
  const destinyMs = opts.destinyTimeLimitMs ?? 50;
  const evaluate = (team: number, limit: (target: ClinchTarget, question: ClinchQuestion) => number): { statuses: ClinchStatus[]; open: boolean } => {
    const miss = {} as Answers;
    const make = {} as Answers;
    // Missing the division is missing the top seed; clinching the division clinches a playoff spot.
    // Each clinch, and whether it rests on the solver (D78): one taken from another rests on what that one does.
    miss.division = ask(team, 'division', 'clinched', false, limit('division', 'clinched'));
    const clinchBySolver = { division: miss.division === false && solved(team, 'division', 'clinched'), playoffs: false, top_seed: false };
    miss.playoffs = miss.division === false ? false : ask(team, 'playoffs', 'clinched', false, limit('playoffs', 'clinched'));
    clinchBySolver.playoffs = miss.division === false ? clinchBySolver.division : miss.playoffs === false && solved(team, 'playoffs', 'clinched');
    miss.top_seed = !hasTopSeed ? true : miss.division === true || miss.playoffs === true ? true : ask(team, 'top_seed', 'clinched', false, limit('top_seed', 'clinched'));
    if (miss.top_seed === false) {
      clinchBySolver.top_seed = solved(team, 'top_seed', 'clinched');
      if (miss.division !== false) clinchBySolver.division = clinchBySolver.top_seed;
      if (miss.playoffs !== false) clinchBySolver.playoffs = clinchBySolver.top_seed;
      miss.division = miss.playoffs = false;
    }

    // A clinched target can be reached (no search). Winning the division is making the playoffs; being out of the
    // playoffs is being out of the division, and out of the division is out of the top seed. The division first:
    // it's the cheapest search, and a witness for it answers the playoffs too.
    make.division = miss.division === false ? true : ask(team, 'division', 'eliminated', false, limit('division', 'eliminated'));
    make.playoffs = miss.playoffs === false || make.division === true ? true : ask(team, 'playoffs', 'eliminated', false, limit('playoffs', 'eliminated'));
    // Each elimination, and whether it rests on the solver: one taken from another rests on what that one does. A
    // division elimination can rest on the leaf integer program (D82); one also implied by a playoff elimination the
    // search proved doesn't.
    const bySolver = { playoffs: make.playoffs === false && solved(team, 'playoffs'), division: make.division === false && solved(team, 'division'), top_seed: false };
    if (make.playoffs === false) {
      bySolver.division = make.division === false ? bySolver.division && bySolver.playoffs : bySolver.playoffs;
      make.division = false;
    }
    make.top_seed = !hasTopSeed ? false : miss.top_seed === false ? true : make.division === false ? false : ask(team, 'top_seed', 'eliminated', false, limit('top_seed', 'eliminated'));
    if (make.top_seed === false) bySolver.top_seed = make.division === false ? bySolver.division : solved(team, 'top_seed');
    if (make.top_seed === true) make.division = make.playoffs = true;

    // Controls its own destiny: no completion with the team winning out in which it misses. Winning out to the
    // division clinches the playoffs; missing the division or the playoffs while winning out misses the top seed.
    const alive = (t: ClinchTarget) => miss[t] !== false && make[t] !== false;
    const destiny = {} as Answers;
    if (opts.destiny !== false) {
      for (const t of ['division', 'playoffs', 'top_seed'] as const) {
        if (!targets.includes(t) || !alive(t)) continue;
        const implied = t === 'playoffs' && destiny.division === false ? false : t === 'top_seed' && (destiny.division === true || destiny.playoffs === true) ? true : null;
        destiny[t] = implied ?? ask(team, t, 'clinched', true, destinyMs);
      }
      // Winning out to the top seed wins out to the division and the playoffs.
      if (destiny.top_seed === false) for (const t of ['division', 'playoffs'] as const) if (destiny[t] === null) destiny[t] = false;
    }

    const undecided = (t: ClinchTarget) => alive(t) && (miss[t] === null || make[t] === null);
    const statuses = targets.map((t): ClinchStatus => {
      const status: ClinchState = miss[t] === false ? 'clinched' : make[t] === false ? 'eliminated' : 'alive';
      const isAlive = status === 'alive';
      const witness = isAlive && opts.destiny !== false ? destiny[t] : undefined;
      return {
        team: idx.teamIds[team]!,
        target: t,
        status,
        controls_destiny: witness === undefined || witness === null ? null : !witness,
        timed_out: undecided(t) || witness === null,
        by_solver: status === 'eliminated' ? bySolver[t] : status === 'clinched' && clinchBySolver[t],
      };
    });
    return { statuses, open: targets.some(undecided) };
  };

  // First pass: every search, briefly. Then, for teams with a status still undecided, the long limit and what's
  // left of the run: first for everything but top-seed elimination, then for that too. Whether a weak team can
  // still get the top seed is the slowest question to answer and the least asked, so it gets only the time left
  // over. With a node budget the passes would ask the same thing twice, so there is one.
  const longMs = opts.timeLimitMs ?? 60_000;
  const onePass = opts.maxNodes !== undefined;
  const firstMs = onePass ? longMs : Math.min(opts.firstPassTimeLimitMs ?? 1000, longMs);
  const results = idx.teamIds.map((_, team) => evaluate(team, () => firstMs));
  if (!onePass && longMs > firstMs) {
    const passes = [(t: ClinchTarget, q: ClinchQuestion) => (t === 'top_seed' && q === 'eliminated' ? firstMs : longMs), () => longMs];
    for (const limit of passes) {
      results.forEach((r, team) => {
        if (r.open) results[team] = evaluate(team, limit);
      });
    }
  }
  const statuses = results.flatMap((r) => r.statuses);

  return {
    schema: 'clinch-output/1',
    engine_version: STANDINGS_VERSION,
    rules_id: rules.id,
    method: CLINCH_METHOD,
    league: input.league,
    season: input.season,
    as_of: input.as_of ?? null,
    targets,
    statuses,
    solver: opts.solver !== undefined,
    runtime_ms: Math.round(performance.now() - started),
  };
}
