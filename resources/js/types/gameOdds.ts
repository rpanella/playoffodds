// Odds by the result of each game still to play (features/13), as GameOdds sends them.

export interface TeamRef {
    name: string;
    abbreviation: string;
    slug: string;
}

export type Target = 'playoffs' | 'division' | 'top_seed';

export type TargetOdds = Record<Target, number>;

/** Odds if the home team wins minus odds if the away team wins, for the target the game moves most. */
export interface Swing {
    target: Target;
    value: number;
    /** Standard error of `value` from the sims' sampling. */
    se: number;
    /** At least a point and beyond two standard errors. */
    matters: boolean;
}

export interface GameInfo {
    id: number;
    week: number | null;
    date: string;
    kickoff: string | null;
    home_team: TeamRef;
    away_team: TeamRef;
    neutral: boolean;
}

/** One team of a game this week: its odds now, and if it wins or loses (null with too few sims to say). */
export interface WeekSide extends TeamRef {
    now: TargetOdds | null;
    win: TargetOdds | null;
    lose: TargetOdds | null;
}

export interface WeekGame extends GameInfo {
    /** From paired runs (each result forced on the same sims) rather than counted in the main run. */
    forced: boolean;
    home: WeekSide;
    away: WeekSide;
    /** The other teams the game matters most to. */
    others: (TeamRef & { swing: Swing; root_for: TeamRef | null })[];
}

export type WeekOdds = { week: number | null; games: WeekGame[] } | null;

/** A game as it bears on one team; no swing with too few sims for one of the results. */
export interface GameEffect extends GameInfo {
    if_home: TargetOdds | null;
    if_away: TargetOdds | null;
    swing: Swing | null;
    root_for: TeamRef | null;
    own: boolean;
    /** From paired runs (each result forced on the same sims) rather than counted in the main run. */
    forced: boolean;
}

/** One of the team's own games; the swing is what winning is worth over losing. */
export interface ScheduleGame extends GameInfo {
    opponent: TeamRef;
    at_home: boolean;
    p_win: number | null;
    win: TargetOdds | null;
    lose: TargetOdds | null;
    swing: Swing | null;
    forced: boolean;
}

export type TeamGameOdds = {
    week: number | null;
    rooting: GameEffect[];
    schedule: ScheduleGame[];
    /** Only games that matter, so each has a swing. */
    others: (GameEffect & { swing: Swing })[];
} | null;

export const TARGET_LABELS: Record<Target, string> = {
    playoffs: 'playoffs',
    division: 'division',
    top_seed: 'No. 1 seed',
};

/** A swing in percentage points, unsigned, e.g. "12.3 pts". */
export function points(value: number): string {
    return `${(Math.abs(value) * 100).toFixed(1)} pts`;
}

/** A swing with its standard error, e.g. "12.3 pts ±0.35". */
export function pointsWithError(swing: Swing): string {
    return `${points(swing.value)} ±${(swing.se * 100).toFixed(2)}`;
}
