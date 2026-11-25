// Eliminations and clinches the integer program proved (D73, D78), searched again by the exact search alone with more
// time, as the owner asked (2026-11-24): a completion it finds in which the team reaches the target (misses it, for a
// clinch) contradicts the claim. The snapshot pipeline runs this in the background and logs any contradiction as an
// error.
import { prepareSeason } from '../standings';
import { AWAY_WIN, HOME_WIN, TIE, UNPLAYED, type StandingsInput } from '../types';
import { InputError, SeasonState } from '../core/season';
import { exactSearch } from './exact';
import type { ClinchQuestion, ClinchTarget } from './problem';
import type { GameResult } from './scenarios';

/**
 * A claimed elimination (or clinch): from the start (a status), or once this week's games meet `conditions` (a
 * listed way).
 */
export interface ReproveClaim {
  team: string;
  target: ClinchTarget;
  /** `eliminated` (the default) or `clinched`: the claim's question, searched for a completion that breaks it. */
  question?: ClinchQuestion;
  /** A way from a scenario list: per game, the results that meet it (each combination is searched). */
  conditions?: { game: string; results: GameResult[] }[];
}

export interface ReproveResult extends ReproveClaim {
  /**
   * `contradicted`: a completion gets the team to the target, or out of it for a clinch (the claim is wrong);
   * `confirmed`: the search proves every combination; `undecided`: it ran out of time on some, finding no completion.
   */
  answer: 'confirmed' | 'contradicted' | 'undecided';
  /** For a contradiction, the combination of this week's results it was found under. */
  results?: { game: string; result: GameResult }[];
}

/** `reprove-output/1`. */
export interface ReproveOutput {
  schema: 'reprove-output/1';
  results: ReproveResult[];
  runtime_ms: number;
}

export interface ReproveOptions {
  /** Per search (one per combination of a way's results). */
  searchTimeLimitMs?: number;
  /** For the whole run; claims not reached in time are undecided. */
  totalTimeLimitMs?: number;
}

export function reproveClaims(input: StandingsInput, claims: readonly ReproveClaim[], opts: ReproveOptions = {}): ReproveOutput {
  const started = performance.now();
  const end = started + (opts.totalTimeLimitMs ?? 240_000);
  const searchMs = opts.searchTimeLimitMs ?? 30_000;
  const { rules, idx, baseline } = prepareSeason(input);
  const results = claims.map((claim): ReproveResult => {
    const team = idx.teamIndex.get(claim.team);
    if (team === undefined) throw new InputError(`unknown team ${claim.team}`);
    // Every combination of the way's results (a status is the one empty combination).
    let cells: { game: number; result: GameResult }[][] = [[]];
    for (const c of claim.conditions ?? []) {
      const game = idx.gameIndex.get(c.game);
      if (game === undefined || baseline.result[game] !== UNPLAYED) throw new InputError(`game ${c.game} isn't one still to play`);
      cells = cells.flatMap((cell) => c.results.map((result) => [...cell, { game, result }]));
    }
    let undecided = false;
    for (const cell of cells) {
      if (performance.now() >= end) {
        undecided = true;
        break;
      }
      const s = new SeasonState(idx);
      s.copyFrom(baseline);
      for (const { game, result } of cell) s.apply(game, result === 'home' ? HOME_WIN : result === 'away' ? AWAY_WIN : TIE);
      // Full strength-of-victory refinement: a witness resting on an unrefined pick may not be real (a review found the
      // default depth reporting one for a true elimination).
      const r = exactSearch(idx, s, rules, team, claim.target, claim.question ?? 'eliminated', { deadline: Math.min(end, performance.now() + searchMs), refineDepth: Infinity });
      if (r.found === true && !r.unverified) return { ...claim, answer: 'contradicted', results: cell.map(({ game, result }) => ({ game: idx.gameIds[game]!, result })) };
      if (r.found !== false) undecided = true;
    }
    return { ...claim, answer: undecided ? 'undecided' : 'confirmed' };
  });
  return { schema: 'reprove-output/1', results, runtime_ms: Math.round(performance.now() - started) };
}
