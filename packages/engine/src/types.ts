import type { GameInput, TeamInput } from '@playoffodds/standings';

export interface SimGame extends GameInput {
  /** Home win probability for an unplayed game (SportsCrunch). */
  p_home?: number;
  p_source?: 'market' | 'projected';
}

export interface Matchups {
  source: string;
  as_of?: string;
  teams: string[];
  /** home[i][j]: probability that teams[i] beats teams[j] at teams[i]'s home. Diagonal is null. */
  home: (number | null)[][];
  /** neutral[i][j]: probability that teams[i] beats teams[j] at a neutral site. */
  neutral: (number | null)[][];
}

/** `sim-input/1` (01 §2). */
export interface SimInput {
  schema: 'sim-input/1';
  league: string;
  season: number;
  as_of: string;
  /** The week of the next unplayed games; their drift horizon is 0. */
  current_week: number;
  teams: TeamInput[];
  games: SimGame[];
  matchups: Matchups;
  postseason: { state: 'not_started' };
  params: {
    sims: number;
    seed: string;
    tie_rate: number;
    drift: string;
  };
}

export interface TeamOdds {
  p_playoffs: number;
  p_division: number;
  /** One entry per seed, seed 1 first; sums to p_playoffs. */
  p_seed: number[];
  p_round: Record<string, number>;
  wins: { mean: number; p10: number; p50: number; p90: number; hist: Record<string, number> };
}

/** Counts by result of one game: [home win, away win, tie]. */
export type ByResult = [number, number, number];

/**
 * A team's sims by result of one game in which it reached each target. With the game's `sims`, its odds if the game
 * goes each way (features/13 §2).
 */
export interface TargetCounts {
  playoffs: ByResult;
  division: ByResult;
  top_seed: ByResult;
}

/**
 * For every game still to play: how many sims had each result, and for each team how many of those sims it made the
 * playoffs, won its division and took the top seed in. Counted in the main run, so these are the odds in the worlds
 * where the game went that way, not with the result forced. A team at 0 everywhere is left out.
 */
export interface GameConditionals {
  sims: ByResult;
  teams: Record<string, TargetCounts>;
}

/** A paired run's counts for one team and target: [reached with the home win forced, with the away win forced, in exactly one of the two]. */
export type Paired = [number, number, number];

export interface PairedCounts {
  playoffs: Paired;
  division: Paired;
  top_seed: Paired;
}

/** One paired game: its teams' counts, a team at 0 under both forced results left out. */
export interface PairedGame {
  teams: Record<string, PairedCounts>;
}

/**
 * `paired-output/1` (features/13 §2): for each game asked, every sim run twice with the same draws, once with each side
 * winning the game. A swing is (home − away) / sims, with standard error sqrt((discordant / sims − swing²) / sims).
 */
export interface PairedOutput {
  schema: 'paired-output/1';
  engine_version: string;
  standings_version: string;
  rules_id: string;
  sims: number;
  seed: string;
  runtime_ms: number;
  /** By game ID. */
  games: Record<string, PairedGame>;
  diagnostics: { tiebreak_draws: { count: number; by_reason: Record<string, number>; by_kind: Record<string, number> } };
}

/** `sim-output/1` (01 §6). */
export interface SimOutput {
  schema: 'sim-output/1';
  engine_version: string;
  /** Version of the bundled @playoffodds/standings package; with rules_id it pins the tiebreak behavior. */
  standings_version: string;
  rules_id: string;
  drift_id: string;
  rng_id: string;
  sims: number;
  seed: string;
  runtime_ms: number;
  teams: Record<string, TeamOdds>;
  /** By game ID, every game still to play. */
  conditionals: Record<string, GameConditionals>;
  diagnostics: {
    tiebreak_draws: { count: number; by_reason: Record<string, number>; by_kind: Record<string, number> };
    drift_clipped: number;
    warnings: string[];
  };
}
