// Clinching and elimination scenarios for this week (features/14 §5, D62, D63).
//
// For a team and a target it hasn't settled, the scenarios are the results of this week's games under which it
// clinches the target (or is eliminated from it) whatever happens afterwards: a list of alternatives, each a set of
// game results that together decide it, whatever the week's other games and every later game do. Each alternative
// is minimal (widening or dropping any of its conditions would no longer decide it), and together they cover every
// way it can happen this week, none of them covered by the others (D70). The list says when it isn't complete (time
// ran out, or it would be too long); every alternative listed still decides it. Once a week is down to its last game
// or two, "this week" is the next one, with those games among its conditions.
//
// The week's results are split into cubes: some games' results set, the rest open. A cube is kept when the exact
// search (exact.ts) finds no completion of everything still open in which the team misses the target (makes it,
// for elimination): every result combination in it clinches. A cube is dropped when no combination in it can: on
// points alone, or because a witness, some completion of the later games in which the team misses, is shown to beat
// every combination of the cube's open games (the opposite search finds none in which the team is sure to make it).
// Witnesses found in one cube are tried first in the next. Any other cube splits on one of its open games: the
// team's own first, then games of clubs that can still finish level with it. A cube kept is widened first: each
// condition it can do without, as an exact search on the wider cube shows, is dropped (D65), and a cube inside one
// kept needs no search.
//
// Regions learned (D70). Every cube dropped, and every witness found, is widened the same way into a region of this
// week's results where nothing decides it (each game a set of results, or any), checked by the same searches. A cube
// inside a region is dropped without a search; one that a region covers but for one game with one result outside it
// is narrowed to that result; one that meets a region splits on a game of it, the results outside it first. So the
// search learns which games matter from the witnesses it finds, and cubes are taken depth first, so what it learns in
// one cube prunes the cubes next to it before they're split. The kept cubes are then merged into their prime
// implicants (implicants.ts), and those the others cover are left out: the alternatives.
//
// A team's lists share what they find, since the targets nest (as in compute.ts): a division title clinches a
// playoff spot, and a playoff elimination is a division and top-seed elimination. So a cube kept for a stronger
// list is kept for a weaker one without a search, and a witness for a weaker one (the team misses the playoffs, so
// misses the division too) is one for the stronger.
//
// Strength of victory is what makes lists long: when it decides a race, each combination of the results that move
// it can count, so the exact list for the 2024 NFC West in week 17 ("4 wins among these 6 teams") runs to scores of
// alternatives and takes too long to finish. Those lists are kept as far as they got, marked incomplete.
//
// Nothing here depends on what the targets are, beyond the exact search answering them, so new targets (a seed or
// better, features/14 §8) get scenarios without changes here.

import { InputError, SeasonState, type SeasonIndex } from '../core/season';
import type { RulesModule } from '../core/rules';
import { prepareSeason } from '../standings';
import { AWAY_WIN, HOME_WIN, TIE, UNPLAYED, type Outcome, type StandingsInput } from '../types';
import { STANDINGS_VERSION } from '../version';
import type { ClinchState } from './compute';
import { earlierWays, listKey, type EarlierReport, type EarlierScenarios } from './earlier';
import { exactSearch, type ExactResult } from './exact';
import { ANY, covers, irredundant, meets, primeImplicants, type Cube } from './implicants';
import type { IntegerSolver } from './milp';
import { buildProblem, type ClinchQuestion, type ClinchTarget } from './problem';
import { branchAndBound } from './solvers';

/** Bump when the scenario method changes; snapshots record it with each scenario. */
export const SCENARIO_METHOD = 'exact-scenarios@2';

export type ScenarioOutcome = 'clinch' | 'eliminate';
export type GameResult = 'home' | 'away' | 'tie';
export type TeamResult = 'win' | 'loss' | 'tie' | 'win_or_tie' | 'loss_or_tie' | 'win_or_loss';

export interface ScenarioCondition {
  /** A game this week. */
  game: string;
  /** The results that meet it: one or two of `home` and `away` (a win for that side) and `tie`. */
  results: GameResult[];
  /**
   * The same condition from one side, for wording: the team itself in its own game, otherwise the club it goes
   * against (whose loss it asks for), or for a tie (or "not a tie") the club racing the team when one is.
   */
  team: string;
  result: TeamResult;
}

export interface Scenario {
  team: string;
  target: ClinchTarget;
  outcome: ScenarioOutcome;
  /**
   * Every way it can happen this week is listed; an empty complete list means it can't. False when the search ran
   * out of time or the list would be too long: each alternative listed still decides it, but there may be others.
   */
  complete: boolean;
  /** Each a set of conditions that together decide it, whatever else happens this week and later. Fewest first. */
  alternatives: ScenarioCondition[][];
  /** Cubes examined, and the time spent on this list. */
  cubes: number;
  runtime_ms: number;
  /** With `opts.diagnostics`: exact searches by kind, as [count, ms]. */
  searches?: Record<SearchKind, [number, number]>;
  /** With `opts.diagnostics`: cubes kept without a search, because a stronger list for the team had kept them. */
  borrowed?: number;
  /** Ways an earlier run listed that still decide it, taken as decided without a search (D86), when there are any. */
  earlier_ways?: number;
  /**
   * Some way listed rests on the integer program (D73): an exact search it settled for this list, or for a stronger
   * one it shares kept cubes with. Re-proved in the background.
   */
  by_solver: boolean;
}

/** `scenarios-output/1`. */
export interface ScenariosOutput {
  schema: 'scenarios-output/1';
  engine_version: string;
  rules_id: string;
  method: string;
  league: string;
  season: number;
  as_of: string | null;
  /**
   * The week the scenarios are about: the earliest with a game still to play, or the one after it once that one has
   * at most two games left (from Sunday evening, next week's scenarios). Null when the season is over.
   */
  week: number | null;
  /** The games the scenarios are over, by kickoff: that week's games still to play, and any carried into it. */
  games: string[];
  /** Of `games`, those of the week before still to play (its last game or two), carried into this week's scenarios. */
  carried: string[];
  /** Each team and target not yet clinched or eliminated, both ways. */
  scenarios: Scenario[];
  /** Whether an integer-program solver was given (D73). */
  solver: boolean;
  /** With `opts.earlier`: what became of each earlier run (D86). */
  earlier?: EarlierReport[];
  runtime_ms: number;
}

/**
 * The searches behind a list: points-only rule-outs, exact searches on a cube, witnesses reused, kept cubes widened,
 * and regions learned (D70).
 */
type SearchKind = 'out_of_reach' | 'decide' | 'rule_out' | 'transfer' | 'widen' | 'learn';

export interface ScenarioOptions {
  /**
   * The statuses already known (clinch-output/1): a target clinched or eliminated gets no scenarios. Without them,
   * a short search per team and target decides which are open. An alive status whose search timed out still gets
   * its scenarios searched (its `timed_out` also covers a controls-own-destiny search that ran out, which says
   * nothing about this week's scenarios); the first pass bounds what it costs.
   */
  statuses?: readonly { team: string; target: ClinchTarget; status: ClinchState }[];
  /** Per question in the first pass, which every question gets (most finish in milliseconds). */
  firstPassMs?: number;
  /** Per question in each later pass, for those still incomplete, while the run has time. */
  questionTimeLimitMs?: number;
  /** For the whole run. */
  totalTimeLimitMs?: number;
  /** Per exact search in the first pass; in the second, ten times as long. */
  searchTimeLimitMs?: number;
  /** A node budget per search instead of time, and one pass, so tests get the same answer on any machine. */
  maxNodes?: number;
  /** With `maxNodes`: cubes examined per question. */
  maxCubes?: number;
  /** Longer lists are cut to this many (fewest conditions first) and marked incomplete. */
  maxAlternatives?: number;
  /**
   * No cap on a list's length, the time spent merging it and leaving out ways the others cover, or the cubes waiting,
   * for a run given hours to make every list complete and minimal (D76). A combination whose search runs out with
   * every game set waits for one twice as long rather than staying undecided (D77). The snapshot job keeps the caps,
   * so it never waits on one huge list.
   */
  uncapped?: boolean;
  /**
   * Only these teams' lists (team ids). A team's lists share what they find, so a parallel run splits a week by
   * team (D77).
   */
  teams?: readonly string[];
  /** Report the searches behind each list (`Scenario.searches`). */
  diagnostics?: boolean;
  /** An integer-program solver (HiGHS) for eliminations from the top seed or the playoffs (D73). */
  solver?: IntegerSolver;
  /**
   * Earlier runs on this season (D86): when results have only been added since, each way they listed, with the results
   * since applied, is taken as decided without a search, and the rest of each list is searched as before. Their
   * engine must be this one. A run that doesn't qualify is left out (`ScenariosOutput.earlier` says why).
   */
  earlier?: readonly EarlierScenarios[];
}

/** What every question shares. */
interface Context {
  idx: SeasonIndex;
  rules: RulesModule;
  baseline: SeasonState;
  /** This week's open games (game indices), and per game index whether it is one. */
  week: number[];
  inWeek: Uint8Array;
  maxNodes?: number;
  solver?: IntegerSolver;
  uncapped: boolean;
}

/** Refinement depth for a witness the default depth left unverified (exact.ts): deep enough to name a real one. */
const DEEP_REFINEMENT = 64;
/** Witnesses kept per question, and tried per cube before searching it. */
const WITNESSES_KEPT = 16;
const WITNESSES_TRIED = 4;
const POINTS_KEPT = 64;
/** Open cubes per question past which the search stops (incomplete). */
const MAX_QUEUE = 50_000;
/**
 * Time to merge one list's cubes into its alternatives, past which they're listed unmerged (incomplete), and how
 * far past the run's end merging may go. Lists of up to `MERGE_ALWAYS` cubes merge whatever the time.
 */
const MERGE_MS = 3000;
const MERGE_GRACE_MS = 20_000;
const MERGE_ALWAYS = 200;
/**
 * A week with this few games still to play is carried into the next week's scenarios: once Sunday's late games
 * are done (Sunday and Monday night left), the next week's scenarios are what fans look for.
 */
const CARRY_GAMES = 2;

/**
 * The scenarios for one team, target and outcome. A cube is an Int8Array over this week's games: 0 for open,
 * otherwise the result.
 */
class Explorer {
  /** Cubes to examine, the last pushed first (depth first, D70). */
  private stack: Int8Array[] = [];
  /** Cubes whose search ran out of time, for a longer one. */
  private later: Int8Array[] = [];
  private laterMs = 0;
  /** Without caps, combinations (every game set) left undecided by a search of `ms`, waiting for a longer one (D77). */
  private waiting: { cube: Int8Array; ms: number }[] = [];
  readonly kept: Int8Array[] = [];
  /** A cube left undecided: the list can't be complete. */
  unknown = false;
  cubes = 0;
  borrowed = 0;
  ms = 0;
  /**
   * The team's lists for stronger targets, the same outcome: a cube one of them keeps is kept here too, and a
   * witness found here is one for them (see the header).
   */
  stronger: Explorer[] = [];
  readonly searches: Record<SearchKind, [number, number]> = { out_of_reach: [0, 0], decide: [0, 0], rule_out: [0, 0], transfer: [0, 0], widen: [0, 0], learn: [0, 0] };
  /** Some search here was settled by the integer program (D73). */
  bySolver = false;
  /** Ways an earlier run listed that still decide it (D86), and whether that run's list rested on the integer program. */
  given: Cube[] = [];
  givenBySolver = false;
  /** Regions of this week's results where nothing decides it (each game a mask of results, `ANY` for any), learned. */
  private readonly regions: Cube[] = [];
  private readonly witnesses: Int8Array[] = [];
  /** This week's results of verified witnesses: combinations known not to decide it. */
  private readonly points: Int8Array[] = [];
  private readonly question: ClinchQuestion;
  private readonly opposite: ClinchQuestion;
  private readonly s: SeasonState;
  private readonly k: SeasonState;
  private readonly rivals: number[];

  constructor(
    private readonly ctx: Context,
    readonly team: number,
    readonly target: ClinchTarget,
    readonly outcome: ScenarioOutcome,
  ) {
    this.stack.push(new Int8Array(ctx.week.length));
    this.question = outcome === 'clinch' ? 'clinched' : 'eliminated';
    this.opposite = outcome === 'clinch' ? 'eliminated' : 'clinched';
    this.s = new SeasonState(ctx.idx);
    this.k = new SeasonState(ctx.idx);
    const { idx } = ctx;
    this.rivals = idx.confTeams[idx.confOf[team]!]!.filter((i) => i !== team && (target !== 'division' || idx.divOf[i] === idx.divOf[team]));
  }

  /** Every cube examined and every combination decided: the list is complete. */
  get complete(): boolean {
    return !this.pending && !this.unknown;
  }

  /**
   * Without caps, in a timed run, a combination (every game set) a search of `ms` left undecided, or decided only by
   * a witness it couldn't refine, waits for a longer search rather than leaving the list incomplete (D77).
   */
  private waits(cube: Int8Array, ms: number): boolean {
    if (!this.ctx.uncapped || this.ctx.maxNodes !== undefined || cube.some((o) => o === 0)) return false;
    this.waiting.push({ cube, ms });
    return true;
  }

  /** Cubes left to examine. */
  get pending(): boolean {
    return this.stack.length > 0 || this.later.length > 0 || this.waiting.length > 0;
  }

  /** Whether a turn ending at `end` has anything to do: cubes to examine, or room for the next longer search. */
  canRun(end: number): boolean {
    return this.stack.length > 0 || this.later.length > 0 || (this.waiting.length > 0 && end - performance.now() >= this.waitingMs);
  }

  /** Without caps, the search time the next combination waiting for a longer search gets (0 if none wait). */
  get waitingMs(): number {
    return this.waiting.length === 0 ? 0 : Math.max(1, 2 * Math.min(...this.waiting.map((w) => w.ms)));
  }

  /**
   * Examines cubes until none is left, `end` (a `performance.now()` time) or `maxCubes`, each search getting
   * `searchMs`. With `retryLater`, a cube whose search runs out of time waits for a run with longer searches;
   * otherwise it splits (smaller cubes are easier), and a single combination stays undecided.
   */
  run(end: number, searchMs: number, opts: { retryLater?: boolean; maxCubes?: number } = {}): void {
    const started = performance.now();
    try {
      this.runUntil(end, searchMs, opts);
    } finally {
      this.ms += performance.now() - started;
    }
  }

  private runUntil(end: number, searchMs: number, opts: { retryLater?: boolean; maxCubes?: number }): void {
    if (this.later.length > 0 && searchMs > this.laterMs) {
      // Their turn next, the first to run out first.
      this.stack.push(...this.later.reverse());
      this.later = [];
    }
    for (;;) {
      while (this.stack.length > 0 && this.cubes < (opts.maxCubes ?? Infinity) && performance.now() < end) {
        const cube = this.stack.pop()!;
        this.cubes++;
        this.examine(cube, end, searchMs, opts.retryLater ?? false);
        if (!this.ctx.uncapped && this.stack.length > MAX_QUEUE) {
          // Too many ways to list: keep what was found.
          this.unknown = true;
          this.stack = [];
          this.later = [];
          return;
        }
      }
      // Once no other cube waits, a combination left undecided gets a search twice as long as its last (D77), if the
      // turn has room for all of it: one cut short would be no longer than the last.
      if (opts.retryLater || this.stack.length > 0 || this.waiting.length === 0) return;
      if (this.cubes >= (opts.maxCubes ?? Infinity) || end - performance.now() < this.waitingMs) return;
      const ms = this.waitingMs;
      const i = this.waiting.findIndex((w) => Math.max(1, 2 * w.ms) === ms);
      const { cube } = this.waiting.splice(i, 1)[0]!;
      this.cubes++;
      this.examine(cube, end, ms, false);
    }
  }

  private examine(cube: Int8Array, end: number, searchMs: number, retryLater: boolean): void {
    const deadline = Math.min(end, performance.now() + searchMs);
    const { week } = this.ctx;
    const s = this.s;
    // A region learned on the way may narrow the cube, or drop it, so this repeats until the cube is settled or split.
    for (;;) {
      // Inside a way an earlier run listed (D86), or one a stronger list's earlier run did: decided.
      if (this.given.some((m) => insideWay(cube, m))) return;
      const carried = this.stronger.find((e) => e.given.some((m) => insideWay(cube, m)));
      if (carried !== undefined) {
        this.given.push(carried.given.find((m) => insideWay(cube, m))!);
        if (carried.givenBySolver) this.givenBySolver = true;
        return;
      }
      const region = this.narrow(cube);
      if (region === 'inside') return;
      // Inside a cube this list keeps already: widened, a kept cube reaches across cubes split off elsewhere.
      if (this.kept.some((k) => within(cube, k))) return;
      // Inside a cube a stronger list kept: every combination in it decides this one too, so that cube is kept here,
      // widened for this list.
      const wider = this.stronger.flatMap((e) => e.kept).find((k) => within(cube, k));
      if (wider !== undefined) {
        this.borrowed++;
        this.kept.push(this.widen(wider, end, searchMs));
        return;
      }

      s.copyFrom(this.ctx.baseline);
      cube.forEach((o, v) => {
        if (o !== 0) s.apply(week[v]!, o as Outcome);
      });

      if (this.outOfReach(cube, deadline)) {
        this.learn(this.widenOutOfReach(cube, deadline));
        return;
      }
      // A region it meets: the games that matter, so it splits on one of them without a search.
      if (region !== null) {
        this.splitOn(cube, region);
        return;
      }
      const ruler = this.ruledOut(deadline, searchMs);
      if (ruler !== null) {
        this.learn(this.widenRuledOut(cube, ruler, deadline, searchMs));
        return;
      }
      // A combination known not to decide it rules the cube out of being kept, so it needs no search of its own.
      const inside = this.points.some((p) => cube.every((o, v) => o === 0 || o === p[v]));
      let witness = inside ? null : this.transfer(deadline, searchMs);
      if (!inside && witness === null) {
        const r = this.decide(deadline);
        if (r.found === false) {
          this.kept.push(this.widen(cube, end, searchMs));
          return;
        }
        if (r.found === null) {
          if (retryLater) {
            this.laterMs = searchMs;
            this.later.push(cube);
            return;
          }
          if (this.waits(cube, searchMs)) return;
          this.split(cube, false);
          return;
        }
        this.remember(r.witness!, !r.unverified);
        if (r.unverified) {
          if (this.ruledOutBy(r.witness!, deadline, searchMs)) return;
          if (this.waits(cube, searchMs)) return;
          this.split(cube, false);
          return;
        }
        witness = r.witness!;
      }
      if (witness !== null) {
        // The combination it found doesn't decide it: widened into a region, which narrows or splits the cube.
        const learned = this.regionOf(witness, deadline, searchMs);
        if (learned !== null) {
          this.learn(learned);
          continue;
        }
        if (this.ruledOutBy(witness, deadline, searchMs)) return;
      }
      this.split(cube, true);
      return;
    }
  }

  /** Splits the cube on the next game, its results examined in `order`. */
  private split(cube: Int8Array, inside: boolean): void {
    const v = this.next(cube);
    if (v < 0) {
      // Every game set and not decided, unless only an unverified witness says so.
      if (!inside) this.unknown = true;
      return;
    }
    // Pushed in reverse, so the first to examine is on top.
    for (const o of this.order(this.ctx.week[v]!).reverse()) {
      const child = Int8Array.from(cube);
      child[v] = o;
      this.stack.push(child);
    }
  }

  /**
   * Narrows the cube by the regions learned (D70): a region covering all of it drops it ('inside'); one covering it
   * but for one open game, where a single result lies outside the region, sets that game to that result, since the
   * others hold nothing that decides it. Returns the region meeting the cube on the fewest open games, if any.
   */
  private narrow(cube: Int8Array): 'inside' | Cube | null {
    for (;;) {
      let best: Cube | null = null;
      let bestOpen = Infinity;
      let narrowed = false;
      for (const m of this.regions) {
        let open = 0;
        let last = -1;
        let meets = true;
        for (let v = 0; v < m.length && meets; v++) {
          if (m[v] === ANY) continue;
          if (cube[v] === 0) {
            open++;
            last = v;
          } else if ((m[v]! & (1 << (cube[v]! - 1))) === 0) meets = false;
        }
        if (!meets) continue;
        if (open === 0) return 'inside';
        const outside = ANY & ~m[last]!;
        if (open === 1 && (outside & (outside - 1)) === 0) {
          cube[last] = outside === 1 ? HOME_WIN : outside === 2 ? AWAY_WIN : TIE;
          narrowed = true;
          break;
        }
        if (open < bestOpen) {
          bestOpen = open;
          best = m;
        }
      }
      if (!narrowed) return best;
    }
  }

  /**
   * Splits the cube on the open game of `region` that matters most, the results outside the region examined first:
   * the cubes inside it on that game still meet it, and are narrowed or split on its other games in turn.
   */
  private splitOn(cube: Int8Array, region: Cube): void {
    let v = -1;
    let best = -1;
    for (let u = 0; u < region.length; u++) {
      if (cube[u] !== 0 || region[u] === ANY) continue;
      const w = this.weight(u);
      if (w > best) {
        best = w;
        v = u;
      }
    }
    const order = this.order(this.ctx.week[v]!);
    const inRegion = (o: Outcome) => (region[v]! & (1 << (o - 1))) !== 0;
    // Pushed in reverse, so the first to examine is on top.
    for (const o of [...order.filter((o) => !inRegion(o)), ...order.filter(inRegion)].reverse()) {
      const child = Int8Array.from(cube);
      child[v] = o;
      this.stack.push(child);
    }
  }

  /** Keeps a region here and in the stronger lists: what decides none of this list decides none of theirs. */
  private learn(region: Cube): void {
    this.keepRegion(region);
    for (const e of this.stronger) e.keepRegion(region);
  }

  private keepRegion(region: Cube): void {
    if (this.regions.some((m) => covers(m, region))) return;
    for (let i = this.regions.length - 1; i >= 0; i--) if (covers(region, this.regions[i]!)) this.regions.splice(i, 1);
    this.regions.push(region);
  }

  /**
   * A region around `witness`'s results this week where nothing decides it, with its later games: each game it can
   * do without dropped (out-of-conference games, then other games of clubs that can't be level, together, then one at
   * a time, the least important first), and then up to two games widened to a second result, ties tried first. Each
   * step is checked with `witness`'s later games: the opposite search, over the region's open games, finds none where
   * the team is sure of it (as for `ruledOutBy`), and a game with two results is checked once for each. Null if even
   * the witness's own results can't be checked in time.
   */
  private regionOf(witness: Int8Array, deadline: number, searchMs: number): Cube | null {
    const { week, inWeek, baseline } = this.ctx;
    const region = Uint8Array.from(week, (g) => 1 << (witness[g]! - 1));
    const end = Math.min(deadline, performance.now() + searchMs / 2);
    const holds = (m: Cube): boolean => {
      const two = [...m.keys()].filter((v) => m[v] !== ANY && (m[v]! & (m[v]! - 1)) !== 0);
      for (let pick = 0; pick < 1 << two.length; pick++) {
        const k = this.k;
        k.copyFrom(baseline);
        for (let g = 0; g < witness.length; g++) if (k.result[g] === UNPLAYED && !inWeek[g]) k.apply(g, witness[g] as Outcome);
        m.forEach((bits, v) => {
          if (bits === ANY) return;
          // A game with two results: the lower one, or the higher one where `pick` says so.
          const j = two.indexOf(v);
          const low = bits & -bits;
          const bit = j >= 0 && (pick >> j) & 1 ? bits & ~low : low;
          k.apply(week[v]!, (bit === 1 ? HOME_WIN : bit === 2 ? AWAY_WIN : TIE) as Outcome);
        });
        const dl = Math.min(end, performance.now() + searchMs / 10);
        if (this.search('learn', k, this.opposite, { deadline: dl, allTies: true }).found !== false) return false;
      }
      return true;
    };
    const weights = week.map((_, v) => this.weight(v));
    let checked = false;
    for (const most of [0, 1]) {
      const fewer = Uint8Array.from(region, (bits, v) => (weights[v]! <= most ? ANY : bits));
      if (fewer.some((bits, v) => bits !== region[v]) && performance.now() < end && holds(fewer)) {
        region.set(fewer);
        checked = true;
      }
    }
    const order = [...region.keys()].filter((v) => region[v] !== ANY).sort((x, y) => weights[x]! - weights[y]! || y - x);
    for (const v of order) {
      if (performance.now() >= end) break;
      const bits = region[v]!;
      region[v] = ANY;
      if (holds(region)) checked = true;
      else region[v] = bits;
    }
    if (!checked && (performance.now() >= end || !holds(region))) return null;
    let widened = 0;
    for (const v of [...region.keys()].filter((v) => region[v] !== ANY).sort((x, y) => weights[y]! - weights[x]! || x - y)) {
      if (widened === 2 || performance.now() >= end) break;
      for (const bit of [4, 1, 2]) {
        if ((region[v]! & bit) !== 0) continue;
        // Only the new result needs checking: the rest of the region already holds.
        const slice = Uint8Array.from(region);
        slice[v] = bit;
        if (holds(slice)) {
          region[v] = region[v]! | bit;
          widened++;
          break;
        }
      }
    }
    return region;
  }

  /**
   * The cube, out of reach on points (`outOfReach`), widened into a region: each game it sets dropped where it stays
   * out of reach, the least important first, and a last single game widened to a second result if it can be.
   */
  private widenOutOfReach(cube: Int8Array, deadline: number): Cube {
    const { week } = this.ctx;
    const wide = Int8Array.from(cube);
    const weights = new Map([...cube.keys()].filter((v) => cube[v] !== 0).map((v) => [v, this.weight(v)]));
    const outOfReach = (c: Int8Array) => {
      this.s.copyFrom(this.ctx.baseline);
      c.forEach((o, v) => {
        if (o !== 0) this.s.apply(week[v]!, o as Outcome);
      });
      return this.outOfReach(c, deadline);
    };
    for (const v of [...weights.keys()].sort((x, y) => weights.get(x)! - weights.get(y)! || y - x)) {
      if (performance.now() >= deadline) break;
      const result = wide[v]!;
      wide[v] = 0;
      if (!outOfReach(wide)) wide[v] = result;
    }
    const region = toMask(wide);
    const set = [...wide.keys()].filter((v) => wide[v] !== 0);
    if (set.length === 1 && performance.now() < deadline) {
      const v = set[0]!;
      for (const o of [TIE, HOME_WIN, AWAY_WIN] as const) {
        if ((region[v]! & (1 << (o - 1))) !== 0) continue;
        wide[v] = o;
        if (outOfReach(wide)) {
          region[v] = region[v]! | (1 << (o - 1));
          break;
        }
      }
    }
    return region;
  }

  /** The cube, ruled out by `witness` (`ruledOutBy`), widened into a region: each game it sets dropped where it stays ruled out. */
  private widenRuledOut(cube: Int8Array, witness: Int8Array, deadline: number, searchMs: number): Cube {
    const { week, inWeek } = this.ctx;
    const wide = Int8Array.from(cube);
    const weights = new Map([...cube.keys()].filter((v) => cube[v] !== 0).map((v) => [v, this.weight(v)]));
    const end = Math.min(deadline, performance.now() + searchMs / 4);
    for (const v of [...weights.keys()].sort((x, y) => weights.get(x)! - weights.get(y)! || y - x)) {
      if (performance.now() >= end) break;
      const result = wide[v]!;
      wide[v] = 0;
      const k = this.k;
      k.copyFrom(this.ctx.baseline);
      for (let g = 0; g < witness.length; g++) if (k.result[g] === UNPLAYED && !inWeek[g]) k.apply(g, witness[g] as Outcome);
      wide.forEach((o, u) => {
        if (o !== 0) k.apply(week[u]!, o as Outcome);
      });
      const dl = Math.min(end, performance.now() + searchMs / 10);
      if (this.search('learn', k, this.opposite, { deadline: dl, allTies: true }).found !== false) wide[v] = result;
    }
    return toMask(wide);
  }

  private search(
    kind: Exclude<SearchKind, 'out_of_reach'>,
    s: SeasonState,
    question: ClinchQuestion,
    opts: Parameters<typeof exactSearch>[6] & { noSolver?: boolean },
  ): ExactResult {
    const { idx, rules } = this.ctx;
    const started = performance.now();
    const { noSolver, maxNodes, ...rest } = opts ?? {};
    const nodes = Math.min(maxNodes ?? Infinity, this.ctx.maxNodes ?? Infinity);
    const r = exactSearch(idx, s, rules, this.team, this.target, question, {
      ...rest,
      ...(nodes < Infinity ? { maxNodes: nodes } : {}),
      ...(this.ctx.solver && !noSolver ? { solver: this.ctx.solver } : {}),
    });
    if (r.solver === 'infeasible') this.bySolver = true;
    const tally = this.searches[kind];
    tally[0]++;
    tally[1] += performance.now() - started;
    return r;
  }

  /**
   * Whether no combination in the cube can decide it, on points alone: with the team's own game (if open) at its
   * best for it and every other open game this week at its worst for it, the later games can still leave it short
   * whatever the tiebreakers say. Mid-season that rules out nearly every list at once, without a witness.
   */
  private outOfReach(cube: Int8Array, deadline: number): boolean {
    const { idx, rules, week } = this.ctx;
    const k = this.k;
    k.copyFrom(this.s);
    const left = new Uint8Array(idx.gameIds.length);
    cube.forEach((o, v) => {
      if (o !== 0) return;
      const g = week[v]!;
      const home = idx.home[g] === this.team;
      if (home || idx.away[g] === this.team) k.apply(g, home === (this.outcome === 'clinch') ? HOME_WIN : AWAY_WIN);
      else left[g] = 1;
    });
    const started = performance.now();
    const found = branchAndBound(buildProblem(idx, k, rules, this.team, this.target, this.question, false, 'other', undefined, left), deadline).found;
    const tally = this.searches.out_of_reach;
    tally[0]++;
    tally[1] += performance.now() - started;
    return found === true;
  }

  /**
   * The exact search on the current cube: no witness means every combination in it decides it. For an elimination it
   * asks the programs with strength of victory too, as a deep search does (D85): a search that runs out leaves no time
   * for a deep one, and some cubes only they settle.
   */
  private decide(deadline: number): ExactResult {
    const r = this.search('decide', this.s, this.question, { deadline, witness: true, strengthOfVictory: true });
    if (r.found !== true || !r.unverified) return r;
    // A witness resting on an unrefined strength-of-victory choice may not be real; refine all the way.
    const deep = this.search('decide', this.s, this.question, { deadline, witness: true, refineDepth: DEEP_REFINEMENT });
    return deep.found === null ? r : deep;
  }

  /**
   * A kept cube without the conditions it can do without. The split order sets games that matter less before those
   * that matter more, so a kept cube often carries conditions a wider cube inside the list doesn't need, and merging
   * only removes one once every result of that game is kept too, which can take longer than the run. Each condition
   * is dropped in turn, the games that matter least first (`weight`, the latest kickoff among equals), and the wider
   * cube checked by a short exact search; one that's hard to prove keeps its condition. Every cube kept stays one
   * whose combinations all decide it, so merging is unaffected; and a cube inside one kept needs no search.
   */
  private widen(cube: Int8Array, end: number, searchMs: number): Int8Array {
    const { week } = this.ctx;
    this.s.copyFrom(this.ctx.baseline);
    cube.forEach((o, v) => {
      if (o !== 0) this.s.apply(week[v]!, o as Outcome);
    });
    const wide = Int8Array.from(cube);
    const weights = new Map([...cube.keys()].filter((v) => cube[v] !== 0).map((v) => [v, this.weight(v)]));
    const order = [...weights.keys()].sort((x, y) => weights.get(x)! - weights.get(y)! || y - x);
    const deadline = Math.min(end, performance.now() + searchMs);
    for (const v of order) {
      if (performance.now() >= deadline) break;
      const result = wide[v]!;
      wide[v] = 0;
      // A combination known not to decide it, or a region learned, rules the wider cube out without a search.
      const blocked = this.points.some((p) => within(p, wide)) || this.regions.some((m) => meets(m, toMask(wide)));
      if (blocked || !this.decidesAll(wide, deadline, searchMs)) wide[v] = result;
    }
    return wide;
  }

  /**
   * Whether every combination in `cube` decides it, as far as a short search shows (D76). A widened cube only saves
   * merging work later, so a cube that's hard to prove keeps its condition rather than take the time a cube still to
   * examine needs: the witnesses found so far are tried first, then an exact search of at most 200 nodes (and 50 ms in
   * a timed run) without the integer program. A witness it finds is remembered and learned as a region.
   */
  private decidesAll(cube: Int8Array, deadline: number, searchMs: number): boolean {
    const { week, inWeek } = this.ctx;
    const k = this.k;
    const timed = this.ctx.maxNodes === undefined;
    const shortly = (ms: number) => (timed ? Math.min(deadline, performance.now() + ms) : deadline);
    const setCube = () => {
      k.copyFrom(this.ctx.baseline);
      cube.forEach((o, v) => {
        if (o !== 0) k.apply(week[v]!, o as Outcome);
      });
    };
    for (let i = 0; i < Math.min(WITNESSES_TRIED, this.witnesses.length); i++) {
      const w = this.witnesses[i]!;
      setCube();
      for (let g = 0; g < w.length; g++) if (k.result[g] === UNPLAYED && !inWeek[g]) k.apply(g, w[g] as Outcome);
      const tried = this.search('transfer', k, this.question, { deadline: shortly(50), maxNodes: 200, witness: true, refineDepth: DEEP_REFINEMENT, noSolver: true });
      if (tried.found === true && !tried.unverified) {
        this.remember(tried.witness!, true);
        return false;
      }
    }
    setCube();
    const r = this.search('widen', k, this.question, { deadline: shortly(50), maxNodes: 200, witness: true, noSolver: true });
    if (r.found === true && !r.unverified) {
      this.remember(r.witness!, true);
      const learned = this.regionOf(r.witness!, shortly(100), timed ? Math.min(250, searchMs / 5) : searchMs);
      if (learned !== null) this.learn(learned);
    }
    return r.found === false;
  }

  private remember(witness: Int8Array, verified: boolean): void {
    this.store(witness, verified);
    for (const e of this.stronger) e.store(witness, verified);
  }

  private store(witness: Int8Array, verified: boolean): void {
    this.witnesses.unshift(witness);
    if (this.witnesses.length > WITNESSES_KEPT) this.witnesses.pop();
    if (verified) {
      this.points.unshift(Int8Array.from(this.ctx.week, (g) => witness[g]!));
      if (this.points.length > POINTS_KEPT) this.points.pop();
    }
  }

  /** The current cube with the later games as in `witness`, in the scratch state. */
  private withLaterGames(witness: Int8Array): SeasonState {
    const k = this.k;
    k.copyFrom(this.s);
    const { inWeek } = this.ctx;
    for (let g = 0; g < witness.length; g++) if (k.result[g] === UNPLAYED && !inWeek[g]) k.apply(g, witness[g] as Outcome);
    return k;
  }

  /** A kept witness that beats every combination of the cube's open games (moved to the front), or null. */
  private ruledOut(deadline: number, searchMs: number): Int8Array | null {
    for (let i = 0; i < Math.min(WITNESSES_TRIED, this.witnesses.length); i++) {
      const witness = this.witnesses[i]!;
      if (this.ruledOutBy(witness, deadline, searchMs)) {
        this.witnesses.unshift(...this.witnesses.splice(i, 1));
        return witness;
      }
    }
    return null;
  }

  /**
   * Whether `witness`'s later games beat every combination of the cube's open games: with them, no combination
   * leaves the team sure to reach the target (clinch) or sure to miss it (elimination), however the unknowable
   * steps go. Then none decides it.
   */
  private ruledOutBy(witness: Int8Array, deadline: number, searchMs: number): boolean {
    const k = this.withLaterGames(witness);
    return this.search('rule_out', k, this.opposite, { deadline: Math.min(deadline, performance.now() + searchMs / 5), allTies: true }).found === false;
  }

  /**
   * A kept witness's later games with some combination of the cube's open games that still leave the team short: a
   * combination in the cube that doesn't decide it, found with a search over this week's games only. Null if none.
   */
  private transfer(deadline: number, searchMs: number): Int8Array | null {
    for (let i = 0; i < Math.min(WITNESSES_TRIED, this.witnesses.length); i++) {
      const k = this.withLaterGames(this.witnesses[i]!);
      const r = this.search('transfer', k, this.question, { deadline: Math.min(deadline, performance.now() + searchMs / 5), witness: true, refineDepth: DEEP_REFINEMENT });
      if (r.found === true && !r.unverified) {
        this.remember(r.witness!, true);
        this.witnesses.splice(i + 1, 1); // the same later games as the one tried, now one place down
        return r.witness!;
      }
    }
    return null;
  }

  /**
   * How much the cube's game v matters to the team, in the cube's state (`this.s`): its own game most, then games
   * of clubs that can still finish level with it, then conference games.
   */
  private weight(v: number): number {
    const { idx, week } = this.ctx;
    const s = this.s;
    const left = (i: number) => {
      let n = 0;
      for (const g of idx.teamGames[i]!) if (s.result[g] === UNPLAYED) n++;
      return n;
    };
    const tLo = s.pctNum(this.team);
    const tHi = tLo + 2 * left(this.team);
    const tG = idx.teamGames[this.team]!.length;
    const level = (i: number) => {
      if (!this.rivals.includes(i)) return false;
      const lo = s.pctNum(i);
      const g = idx.teamGames[i]!.length;
      return (lo + 2 * left(i)) * tG >= tLo * g && lo * tG <= tHi * g;
    };
    const h = idx.home[week[v]!]!;
    const a = idx.away[week[v]!]!;
    const conference = idx.confOf[this.team]!;
    return (h === this.team || a === this.team ? 1000 : 0) + (level(h) ? 10 : 0) + (level(a) ? 10 : 0) + (idx.confOf[h] === conference || idx.confOf[a] === conference ? 1 : 0);
  }

  /** The cube's next game to split on: the one that matters most (`weight`), the earliest kickoff among equals. */
  private next(cube: Int8Array): number {
    let best = -1;
    let bestScore = -1;
    cube.forEach((o, v) => {
      if (o !== 0) return;
      const score = this.weight(v);
      if (score > bestScore) {
        bestScore = score;
        best = v;
      }
    });
    return best;
  }

  /** The order to queue a game's results: the team's best first for a clinch, its worst for an elimination. */
  private order(g: number): Outcome[] {
    const { idx } = this.ctx;
    const h = idx.home[g]!;
    const a = idx.away[g]!;
    const good = this.outcome === 'clinch';
    if (h === this.team || a === this.team) {
      const first = (h === this.team) === good ? HOME_WIN : AWAY_WIN;
      return [first, TIE, first === HOME_WIN ? AWAY_WIN : HOME_WIN];
    }
    // A rival losing first for a clinch, winning first for an elimination.
    const rivalHome = this.rivals.includes(h) && !this.rivals.includes(a);
    const rivalAway = this.rivals.includes(a) && !this.rivals.includes(h);
    if (rivalHome || rivalAway) {
      const rivalLoses = rivalHome ? AWAY_WIN : HOME_WIN;
      const rivalWins = rivalHome ? HOME_WIN : AWAY_WIN;
      return good ? [rivalLoses, TIE, rivalWins] : [rivalWins, TIE, rivalLoses];
    }
    return [HOME_WIN, AWAY_WIN, TIE];
  }
}

/** A cube as masks of results (implicants.ts): an open game allows any result. */
function toMask(cube: Int8Array): Cube {
  return Uint8Array.from(cube, (o) => (o === 0 ? ANY : 1 << (o - 1)));
}

/** Whether every combination in cube (or point) `a` is in cube `b`: `b` sets no game `a` leaves open or sets otherwise. */
function within(a: Int8Array, b: Int8Array): boolean {
  for (let v = 0; v < b.length; v++) if (b[v] !== 0 && b[v] !== a[v]) return false;
  return true;
}

/** Whether every combination in cube `a` is in the masks `m`: `m` allows any result on each game `a` leaves open, and `a`'s on the others. */
function insideWay(a: Int8Array, m: Cube): boolean {
  for (let v = 0; v < m.length; v++) {
    if (m[v] === ANY) continue;
    if (a[v] === 0 || (m[v]! & (1 << (a[v]! - 1))) === 0) return false;
  }
  return true;
}

const RESULT_BITS: readonly [GameResult, number][] = [['home', 1], ['away', 2], ['tie', 4]];

/**
 * A condition from the allowed results of game `g`, worded from one side (see ScenarioCondition): the team's own
 * game from its side; otherwise from the club racing it (`racing`) when just one side is, the nearer to it in the
 * standings when both are (`distance`, the one below it when even), and from the side the condition goes against
 * when neither is.
 */
function condition(
  idx: SeasonIndex,
  g: number,
  mask: number,
  team: number,
  racing: (i: number) => boolean,
  distance: (i: number) => number,
): ScenarioCondition {
  const h = idx.home[g]!;
  const a = idx.away[g]!;
  const resultOf = (side: number): TeamResult => {
    const win = (mask & (side === h ? 1 : 2)) !== 0;
    const loss = (mask & (side === h ? 2 : 1)) !== 0;
    const tie = (mask & 4) !== 0;
    return win && tie ? 'win_or_tie' : loss && tie ? 'loss_or_tie' : win && loss ? 'win_or_loss' : win ? 'win' : loss ? 'loss' : 'tie';
  };
  let side: number;
  if (h === team || a === team) side = team;
  else if (racing(h) !== racing(a)) side = racing(h) ? h : a;
  else if (racing(h)) side = Math.abs(distance(h)) < Math.abs(distance(a)) || (Math.abs(distance(h)) === Math.abs(distance(a)) && distance(h) < distance(a)) ? h : a;
  else if ((mask & 1) !== 0 && (mask & 2) === 0) side = a; // the home side wins (or ties): against the away side
  else if ((mask & 2) !== 0 && (mask & 1) === 0) side = h;
  else side = h;
  return {
    game: idx.gameIds[g]!,
    results: RESULT_BITS.filter(([, bit]) => (mask & bit) !== 0).map(([r]) => r),
    team: idx.teamIds[side]!,
    result: resultOf(side),
  };
}

/**
 * This week's open games, by kickoff: those of the earliest week with a game still to play (by `week`), or, once
 * that week has at most `CARRY_GAMES` left, those of the next such week together with them (`carried`).
 */
function thisWeek(input: StandingsInput, idx: SeasonIndex, baseline: SeasonState): { week: number | null; games: number[]; carried: number[] } {
  const byId = new Map(input.games.map((g) => [g.id, g]));
  const open = idx.gameIds.map((id, g) => ({ g, game: byId.get(id)! })).filter(({ g }) => baseline.result[g] === UNPLAYED);
  if (open.length === 0) return { week: null, games: [], carried: [] };
  for (const { game } of open) {
    if (!Number.isInteger(game.week)) throw new InputError(`game ${game.id} has no week; scenarios need the week of every game still to play`);
  }
  const weeks = [...new Set(open.map(({ game }) => game.week!))].sort((a, b) => a - b);
  const first = weeks[0]!;
  const next = weeks.length > 1 && open.filter(({ game }) => game.week === first).length <= CARRY_GAMES ? weeks[1]! : null;
  const byKickoff = (x: (typeof open)[number], y: (typeof open)[number]) => (x.game.start ?? '').localeCompare(y.game.start ?? '') || x.game.id.localeCompare(y.game.id);
  const games = open
    .filter(({ game }) => game.week === first || game.week === next)
    .sort(byKickoff)
    .map(({ g }) => g);
  const carried = next === null ? [] : games.filter((g) => byId.get(idx.gameIds[g]!)!.week === first);
  return { week: next ?? first, games, carried };
}

/**
 * Clinching and elimination scenarios for this week's games for every team and target not yet settled
 * (features/14 §5). Like `computeClinch`, every question gets a short first pass; then those still incomplete
 * take turns with longer searches until the run's time is up. Clinches come first, then eliminations from a
 * playoff spot or division, then from the top seed.
 */
export function computeScenarios(input: StandingsInput, opts: ScenarioOptions = {}): ScenariosOutput {
  const started = performance.now();
  const { rules, idx, baseline } = prepareSeason(input);
  const { week, games, carried } = thisWeek(input, idx, baseline);
  const inWeek = new Uint8Array(idx.gameIds.length);
  for (const g of games) inWeek[g] = 1;
  const ctx: Context = { idx, rules, baseline, week: games, inWeek, maxNodes: opts.maxNodes, uncapped: opts.uncapped === true, ...(opts.solver ? { solver: opts.solver } : {}) };
  const targets: ClinchTarget[] = ['playoffs', 'division', ...(rules.format.byes > 0 ? (['top_seed'] as const) : [])];
  const end = started + (opts.totalTimeLimitMs ?? 240_000);
  const searchMs = opts.searchTimeLimitMs ?? 1000;
  const onePass = opts.maxNodes !== undefined;

  // Which targets are still open for each team.
  const known = new Map((opts.statuses ?? []).map((st) => [`${st.team}|${st.target}`, st]));
  const open = (team: number, target: ClinchTarget): boolean => {
    const st = known.get(`${idx.teamIds[team]}|${target}`);
    if (st !== undefined) return st.status === 'alive';
    const ask = (q: ClinchQuestion) =>
      exactSearch(idx, baseline, rules, team, target, q, { deadline: performance.now() + searchMs, maxNodes: opts.maxNodes, ...(opts.solver ? { solver: opts.solver } : {}) }).found;
    return ask('clinched') !== false && ask('eliminated') !== false;
  };

  const explorers: Explorer[] = [];
  if (games.length > 0) {
    const only = opts.teams === undefined ? null : new Set(opts.teams);
    for (let team = 0; team < idx.teamIds.length; team++) {
      if (only !== null && !only.has(idx.teamIds[team]!)) continue;
      for (const target of targets) {
        if (!open(team, target)) continue;
        explorers.push(new Explorer(ctx, team, target, 'clinch'), new Explorer(ctx, team, target, 'eliminate'));
      }
    }
  }
  // Each list shares with the team's lists for stronger targets: a top-seed clinch is a division clinch, which is a
  // playoff clinch; a playoff elimination is a division elimination, which is a top-seed elimination.
  const strongestFirst = (e: Explorer): ClinchTarget[] => (e.outcome === 'clinch' ? ['top_seed', 'division', 'playoffs'] : ['playoffs', 'division', 'top_seed']);
  for (const e of explorers) {
    const order = strongestFirst(e);
    const stronger = new Set(order.slice(0, order.indexOf(e.target)));
    e.stronger = explorers.filter((x) => x.team === e.team && x.outcome === e.outcome && stronger.has(x.target));
  }
  // Clinches first, then eliminations from a playoff spot or division title, then from the top seed (a weak team's
  // top-seed elimination is the slowest list and the least read); within each, stronger targets first, so that
  // what they keep is there for the weaker ones. If the first pass runs out of time, the lists left unexamined are
  // the last of these.
  // What earlier runs listed (D86), with this week's results since then applied.
  let earlier: EarlierReport[] | undefined;
  if (opts.earlier !== undefined) {
    const carried = earlierWays(opts.earlier, input, idx, baseline, { rulesId: rules.id, method: SCENARIO_METHOD }, games);
    earlier = carried.reports;
    for (const e of explorers) {
      const key = listKey(idx.teamIds[e.team]!, e.target, e.outcome);
      e.given = carried.ways.get(key) ?? [];
      e.givenBySolver = carried.bySolver.has(key);
    }
  }
  const rank = (e: Explorer) => (e.outcome === 'clinch' ? 0 : e.target === 'top_seed' ? 2 : 1);
  explorers.sort((x, y) => rank(x) - rank(y) || strongestFirst(x).indexOf(x.target) - strongestFirst(y).indexOf(y.target));

  if (onePass) {
    // Turns of a cube each, interleaving the lists as the timed turns do: a stronger list gets the witnesses a
    // weaker one finds while it still has cubes to examine.
    const cap = opts.maxCubes ?? Infinity;
    for (let more = true; more; ) {
      more = false;
      for (const e of explorers) {
        if (!e.pending || e.cubes >= cap) continue;
        e.run(Infinity, Infinity, { maxCubes: Math.min(cap, e.cubes + 1) });
        more = true;
      }
    }
  } else {
    for (const e of explorers) e.run(Math.min(end, performance.now() + (opts.firstPassMs ?? 2000)), searchMs, { retryLater: true });
    // Then turns for those still incomplete, in the same order, until the run's time is up. Without caps, a turn is
    // long enough for the longer search a combination waits for (D77).
    for (let more = true; more && performance.now() < end; ) {
      more = false;
      for (const e of explorers) {
        if (!e.pending || performance.now() >= end) continue;
        const turn = Math.min(end, performance.now() + Math.max(opts.questionTimeLimitMs ?? 30_000, 2 * e.waitingMs));
        if (!e.canRun(turn)) continue;
        e.run(turn, 10 * searchMs);
        more = true;
      }
    }
  }

  const maxAlternatives = opts.uncapped ? Infinity : (opts.maxAlternatives ?? 500);
  const scenarios = explorers.map((e): Scenario => {
    // Clubs that can still finish level with the team (the ones it's racing), as the exact search counts them.
    const gamesOf = (i: number) => idx.teamGames[i]!.length;
    const left = (i: number) => idx.teamGames[i]!.filter((g) => baseline.result[g] === UNPLAYED).length;
    const tLo = baseline.pctNum(e.team);
    const tHi = tLo + 2 * left(e.team);
    const racing = (i: number) =>
      i !== e.team &&
      idx.confOf[i] === idx.confOf[e.team] &&
      (e.target !== 'division' || idx.divOf[i] === idx.divOf[e.team]) &&
      (baseline.pctNum(i) + 2 * left(i)) * gamesOf(e.team) >= tLo * gamesOf(i) &&
      baseline.pctNum(i) * gamesOf(e.team) <= tHi * gamesOf(i);
    // How far a club's winning percentage so far is above the team's.
    const pct = (i: number) => (baseline.pctDen(i) === 0 ? 0.5 : baseline.pctNum(i) / baseline.pctDen(i));
    const distance = (i: number) => pct(i) - pct(e.team);
    const masks = [...e.kept.map(toMask), ...e.given];
    let complete = e.complete;
    // A list with ways an earlier run listed keeps them all, as a run without caps does: they were proved, by a long
    // run perhaps, and cutting the list would undo that run's work (D86). Complete, it merges as a run without caps
    // does too; still incomplete, it merges with no limit on the number of ways but within its time.
    const carried = e.given.length > 0;
    const keepsAll = opts.uncapped || carried;
    const mergesAll = opts.uncapped || (carried && complete);
    // Merging is quick for lists of a readable length; one of hundreds of cubes gets a few seconds, and none past
    // the run's end by more than a little (the CLI's caller has its own limit).
    const merging = performance.now();
    const deadline = onePass || mergesAll || masks.length <= MERGE_ALWAYS ? Infinity : Math.min(merging + (carried ? 10 : 1) * MERGE_MS, end + MERGE_GRACE_MS);
    let cubes: Cube[] | null = primeImplicants(masks, keepsAll ? Infinity : 2000, deadline);
    if (cubes === null) {
      cubes = masks; // too many to merge: the cubes found, each still deciding it
      complete = false;
    }
    // A minimal list (D70): ways the others cover between them are left out, the longest first.
    cubes = irredundant(cubes, mergesAll ? Infinity : undefined);
    e.ms += performance.now() - merging;
    const size =(c: Cube) => c.reduce((n, m) => n + (m === ANY ? 0 : 1), 0);
    const ownGame = games.findIndex((g) => idx.home[g] === e.team || idx.away[g] === e.team);
    const key = (c: Cube) => Array.from(c, (m) => m).join(',');
    cubes.sort((x, y) => size(x) - size(y) || (ownGame >= 0 ? (x[ownGame] === ANY ? 1 : 0) - (y[ownGame] === ANY ? 1 : 0) : 0) || key(x).localeCompare(key(y)));
    if (cubes.length > maxAlternatives && !keepsAll) {
      cubes = cubes.slice(0, maxAlternatives);
      complete = false;
    }
    const alternatives = cubes.map((c) => {
      const vars = [...c.keys()].filter((v) => c[v] !== ANY);
      if (ownGame >= 0 && vars.includes(ownGame)) vars.sort((x, y) => (x === ownGame ? -1 : y === ownGame ? 1 : x - y));
      return vars.map((v) => condition(idx, games[v]!, c[v]!, e.team, racing, distance));
    });
    const searches = opts.diagnostics
      ? { searches: Object.fromEntries(Object.entries(e.searches).map(([k, [n, ms]]) => [k, [n, Math.round(ms)]])) as Scenario['searches'], borrowed: e.borrowed }
      : {};
    const bySolver = e.bySolver || (e.givenBySolver && e.given.length > 0) || e.stronger.some((x) => x.bySolver);
    const given = e.given.length > 0 ? { earlier_ways: e.given.length } : {};
    return { team: idx.teamIds[e.team]!, target: e.target, outcome: e.outcome, complete, alternatives, cubes: e.cubes, runtime_ms: Math.round(e.ms), by_solver: bySolver, ...searches, ...given };
  });

  return {
    schema: 'scenarios-output/1',
    engine_version: STANDINGS_VERSION,
    rules_id: rules.id,
    method: SCENARIO_METHOD,
    league: input.league,
    season: input.season,
    as_of: input.as_of ?? null,
    week,
    games: games.map((g) => idx.gameIds[g]!),
    carried: carried.map((g) => idx.gameIds[g]!),
    scenarios,
    solver: opts.solver !== undefined,
    ...(earlier !== undefined ? { earlier } : {}),
    runtime_ms: Math.round(performance.now() - started),
  };
}
