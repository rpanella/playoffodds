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
