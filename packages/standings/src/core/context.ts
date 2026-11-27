import type { TieReason, TraceEntry } from '../types';
import type { SeasonIndex, SeasonState } from './season';

/** Why a tie is being broken; simulations count draws by kind. */
export type TieKind = 'division_title' | 'division_order' | 'seeding' | 'wild_card' | 'conference_order';

/** Settles ties the procedure can't: coin tosses, and steps whose data is missing. */
export interface TieResolver {
  decide(clubs: number[], reason: TieReason, ctx: TieContext): number;
}

/**
 * Set while a clinch search evaluates a season whose remaining games are only partly decided (features/14 §3).
 * Every club whose tie can matter has all its games decided; other clubs may still have games to play.
 * Percentages in strength of victory and schedule are then final-season values, and a step that can't be
 * settled without games still undecided throws `NeedGames` instead of guessing.
 */
export interface Projection {
  /** Some regular-season game is still unplayed, so points scored and allowed aren't final. */
  open: boolean;
  /** No club in `clubs` can finish level with the searched team, so how their tie breaks can't matter. */
  irrelevant(clubs: readonly number[]): boolean;
  /**
   * A step's answer depends on open `games`: true to have the search branch on them (the step throws `NeedGames`),
   * false to leave them open and let the resolver pick among the clubs that could come out best. `step` gives what
   * the resolver's pick asks of those games.
   */
  refine(games: readonly number[], step?: OpenStep): boolean;
  /**
   * The status-first search (D80): the place a club takes against the searched team when the season ends, whatever
   * its open games: +1 above, -1 below, 0 level (or not a club the search places). Clubs group by place, not by
   * percentage.
   */
  side?(club: number): number;
  /**
   * The status-first search: clubs in a tie may still have games open (the search fixes their final percentage). A
   * step that would read one of their open games throws `NeedGames` with them, and the search branches on one.
   */
  lazy?: boolean;
  /**
   * The status-first search: the final conference points (2 a win, 1 a tie) of a club in a tie that still has
   * conference games open, once the search fixes them; until then it throws `NeedConf`.
   */
  confPoints?(club: number): number;
  /**
   * The status-first search: the most `weight[o]` times the points club o still takes, summed over clubs, can be over
   * the completions that give every club its place, exactly.
   */
  linearMax?(weight: BigInt64Array): bigint;
  /**
   * The status-first search: what the resolver's pick at strength of victory or schedule with games open asks, as
   * `start` plus `weight[o]` times the points club o still takes, summed over clubs, at least 0 for each comparison.
   */
  chose?(comparisons: { weight: Int32Array; start: number }[]): void;
  /**
   * Exact outcomes of a step left open by games (strength of victory or schedule): `sets` are the sets of clubs that
   * can come out best together (level with each other, strictly ahead of every other club in the tie). Returns the
   * index of the one this run takes; the search runs every one. Without it the resolver picks one club.
   */
  chooseSet?(sets: number[][], clubs: readonly number[]): number;
  /** With `chooseSet`: a step's analysis kept per leaf (the state and the clubs fix it); the search clears it when the state changes. */
  cache?: Map<string, unknown>;
  /**
   * With `chooseSet`: what this run's chosen outcomes already say about two clubs at a step, keyed `step|a|b`: 0 level,
   * 1 a ahead of b, -1 b ahead. The search clears it before each run.
   */
  relations?: Map<string, number>;
}

/** Thrown under a `Projection` when a step needs a club's final conference points and the search hasn't fixed them. */
export class NeedConf {
  constructor(readonly club: number) {}
}

/**
 * A condition on open games' results: the sum over `games` of `coef` times the home club's points in that game
 * (0, 1 or 2; the away club gets the rest of 2) is at least `rhs`.
 */
export interface LinearCondition {
  games: number[];
  coef: number[];
  rhs: number;
}

/** A step left undecided by open games (strength of victory or schedule), as conditions on their results. */
export interface OpenStep {
  /** What `winner` coming out of the step best needs: at least level there with every other club in the tie. */
  conditionsFor(winner: number): LinearCondition[];
  /** What outcome `sets[index]` of `chooseSet` needs: its clubs level, each at least 1 ahead of every other club. */
  conditionsForSet?(index: number): LinearCondition[];
}

/** Thrown by a step under a `Projection` when its answer depends on undecided games; the search branches on one. */
export class NeedGames {
  constructor(readonly games: number[]) {}
}

export interface TieContext {
  idx: SeasonIndex;
  s: SeasonState;
  resolver: TieResolver;
  trace: TraceEntry[] | null;
  /** Label for traces and unresolved ties, e.g. "AFC East division". */
  label: string;
  kind: TieKind;
  /** Position within a club's division (0 = winner); filled on demand for wild-card pruning. */
  divisionRank: (team: number) => number;
  /** Only inside clinch searches. */
  projection?: Projection | null;
}

export function ids(ctx: TieContext, clubs: readonly number[]): string[] {
  return clubs.map((c) => ctx.idx.teamIds[c]!);
}
