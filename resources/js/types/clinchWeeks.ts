// When each team clinches (features/14 §9), as ClinchWeeks sends it.
import type { TeamRef } from '@/types/gameOdds';

export type ClinchWeekTarget =
    | 'playoffs'
    | 'division'
    | 'top_seed'
    | 'eliminated';

export const CLINCH_WEEK_LABELS: Record<ClinchWeekTarget, string> = {
    playoffs: 'Clinch a playoff spot',
    division: 'Clinch the division',
    top_seed: 'Clinch the No. 1 seed',
    eliminated: 'Eliminated from the playoffs',
};

/** One team's chances by week: in that week's games (`p`) and by the end of that week (`by`). */
export type TeamClinchWeeks = {
    /** When the run's snapshot was, if it isn't the current one. */
    as_of: string | null;
    sims: number;
    targets: {
        target: ClinchWeekTarget;
        total: number;
        weeks: { week: number; p: number; by: number }[];
    }[];
    /** Still open, but no simulated season had it. */
    unseen: ClinchWeekTarget[];
    /** Whether it's already settled couldn't be worked out in time. */
    unknown: ClinchWeekTarget[];
    /** Settled by this run's own search, though the clinch statuses shown don't have it yet. */
    already: ClinchWeekTarget[];
    /** Some searches ran out, so some chances may sit a week or more late. */
    late: boolean;
    /** Whether the clinch statuses were in: without them an unseen target may already be out of reach. */
    statuses: boolean;
} | null;

/** Per target, the teams with a chance of first having it in this week's games. */
export type Clinchers = {
    week: number;
    as_of: string | null;
    sims: number;
    targets: Record<ClinchWeekTarget, (TeamRef & { p: number })[]>;
    /** Some teams' claims couldn't be settled in time, so they aren't counted. */
    incomplete: boolean;
    late: boolean;
} | null;

/** A chance to the whole percent, as a run of about a thousand sims supports: "–" for none, "<1%", ">99%". */
export function wholePct(p: number): string {
    if (p <= 0) {
        return '–';
    }
    // A hair up, so an exact half (145 of 1,000) rounds up despite the float (14.499999999999998).
    const value = Math.round(p * 100 + 1e-9);
    if (value < 1) {
        return '<1%';
    }
    if (value >= 100) {
        return '>99%';
    }
    return `${value}%`;
}
