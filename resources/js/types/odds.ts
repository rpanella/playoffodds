import type { Clinch } from '@/lib/format';

export interface Meta {
    season: number;
    as_of: string;
    as_of_iso: string;
    stale: boolean;
    origin: 'live' | 'reconstructed';
    sims: number;
}

export interface League {
    code: string;
    name: string;
}

/** One team in the current snapshot (App\Services\Site\LeagueOdds::rows). */
export interface TeamRow {
    id: number;
    slug: string;
    name: string;
    short_name: string;
    abbreviation: string;
    conference: string;
    division: string;
    record: { w: number; l: number; t: number };
    seed_now: number | null;
    division_rank: number;
    /** The rest of the standings, if the season ended now. */
    standing: {
        win_pct: number;
        conference_rank: number;
        division_record: { w: number; l: number; t: number } | null;
        conference_record: { w: number; l: number; t: number } | null;
        points_for: number | null;
        points_against: number | null;
    };
    wins: { mean: number; p10: number; p90: number };
    p_playoffs: number;
    p_division: number;
    p_top_seed: number;
    p_super_bowl: number | null;
    p_champion: number;
    change_1d: number | null;
    change_7d: number | null;
    clinch: Partial<Record<'playoffs' | 'division' | 'top_seed', Clinch>>;
}

/** This week's scenarios for one team, target and outcome (App\Services\Site\LeagueOdds::scenarios). */
export interface ScenarioList {
    team: {
        name: string;
        short_name: string;
        abbreviation: string;
        slug: string;
        conference: string;
    };
    target: 'playoffs' | 'division' | 'top_seed';
    outcome: 'clinch' | 'eliminate';
    /** What the team does, after its name: "clinch a playoff spot". */
    heading: string;
    /** The same after "can": "be eliminated from playoff contention". */
    can: string;
    /** False: each alternative holds, but there may be others. */
    complete: boolean;
    /** How many ways the list has beside the alternatives here: a list is sent with its first ways only. */
    more: number;
    /**
     * Each a set of conditions that together decide it, e.g. "BUF win or tie" in "MIA at BUF". `carried`: the game
     * is the week before's (its teams also play this week), so pages name it.
     */
    alternatives: { text: string; game: string; carried: boolean }[][];
}

/**
 * Null while the scenarios for the latest results are being worked out. `carried`: the week before's last games
 * still to play, when they're part of this week's scenarios (from Sunday evening on).
 */
export type Scenarios = {
    week: number | null;
    carried: { week: number | null; game: string }[];
    /** How many ways a list shows at most; it counts the rest (`more`). */
    ways: number;
    lists: ScenarioList[];
} | null;
