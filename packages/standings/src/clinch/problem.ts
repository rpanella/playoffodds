// Clinch and elimination on points alone (features/14 §3): every percentage tie involving the team is settled
// one fixed way. With ties given to the search (proving a clinch: against the team; proving elimination: for it)
// a claim is always true under the real tiebreakers, though it can come later than the league's. The exact
// search (exact.ts) uses this problem both ways round as the bounds at every node.
//
// The search looks for a witness:
// - "clinched?" searches for a completion in which the team misses the target (`miss`); none means clinched.
// - "eliminated?" searches for a completion in which it reaches the target (`make`); none means eliminated.
//
// Before searching, dominance fixes most games. Both conditions are monotone in the other teams' points,
// so in a `miss` search the team loses all its remaining games and every contender beats every
// non-contender, and in a `make` search the reverse. Only games between two contenders branch.

import type { RulesModule } from '../core/rules';
import type { SeasonIndex, SeasonState } from '../core/season';

export type ClinchTarget = 'playoffs' | 'division' | 'top_seed';
export type ClinchQuestion = 'clinched' | 'eliminated';
export const CLINCH_TARGETS: readonly ClinchTarget[] = ['playoffs', 'division', 'top_seed'];

/** The search core after dominance fixing. Contenders are indexed locally 0..n-1. */
export interface ClinchProblem {
  target: ClinchTarget;
  /** `miss`: is there a completion where the team misses? `make`: one where it gets in? */
  mode: 'miss' | 'make';
  /**
   * Whether a contender level with the team counts against it. The conservative check gives ties to the search
   * (true in a `miss` search, false in a `make` search); the exact search also asks with ties given the other way.
   */
  levelCounts: boolean;
  /** Per contender, overriding `levelCounts` where a tiebreaker is already known (the exact search's bounds). */
  level?: boolean[];
  wildCards: number;
  /** The team's final points (2 per win, 1 per tie) and games, fixed by dominance. */
  teamPoints: number;
  teamGames: number;
  /** Per contender: points fixed so far (before branching games), total games, local division, same division as the team. */
  points: number[];
  games: number[];
  division: number[];
  rival: boolean[];
  divisions: number;
  /** Games between two contenders: [home, away] in local indices. Each ends home win, away win or tie. */
  branch: [number, number][];
  /** Season team index of each contender, for witnesses and debugging. */
  teams: number[];
}

/**
 * @param winsOut  Fix the team's remaining games as wins instead of the dominant choice, for "controls its own
 *                 destiny" (a clinch search in which the team wins every remaining game).
 * @param ties     Who gets ties in percentage with the team: `search` (the conservative check: against the team
 *                 when looking for a miss, for it when looking for a make) or `other` (the reverse, so a witness
 *                 found holds whatever the tiebreakers say).
 * @param levelFor Per team, how a tie with the team is known to go when the tiebreakers already settle it: true
 *                 if the club would count against the team, false if not, undefined to follow `ties`.
 * @param fixedWorst Open games (not the team's) the search doesn't choose, taken at their worst for it: no points
 *                 to either club in a `miss` search, two to each in a `make` search. A witness found then holds
 *                 whatever those games' results (clinching scenarios rule a week out with this).
 */
export function buildProblem(
  idx: SeasonIndex,
  s: SeasonState,
  rules: RulesModule,
  team: number,
  target: ClinchTarget,
  question: ClinchQuestion,
  winsOut = false,
  ties: 'search' | 'other' = 'search',
  levelFor?: (i: number) => boolean | undefined,
  fixedWorst?: Uint8Array,
  /**
   * Status-first fallback: per club, the statuses still allowed against the team (1 above, 2 level, 4 below),
   * or undefined. A club that can't count in any allowed status is left out; one that counts in every one is forced.
   */
  statusOf?: (i: number) => number,
): ClinchProblem {
  const mode = question === 'clinched' ? 'miss' : 'make';
  const levelCounts = (mode === 'miss') === (ties === 'search');
  const { home, away, teamGames: gamesOfTeam } = idx;
  const points = (i: number) => 2 * s.w[i]! + s.t[i]!;
  // Plain loops and typed arrays: the exact search builds this problem at every node.

  // The team's own remaining games: lost in a `miss` search, won in a `make` search (or won, for `winsOut`).
  let teamPoints = points(team);
  const fromTeam = new Int32Array(s.n);
  for (const g of gamesOfTeam[team]!) {
    if (s.result[g] !== 0) continue;
    if (mode === 'make' || winsOut) teamPoints += 2;
    else fromTeam[home[g] === team ? away[g]! : home[g]!]! += 2;
  }
  const teamGames = gamesOfTeam[team]!.length;

  // Who can matter: conference teams (only division rivals for the division title) that can reach the
  // threshold: level or better when level counts, otherwise strictly better.
  const teams: number[] = [];
  const forced: boolean[] = [];
  const level: boolean[] = [];
  const local = new Int32Array(s.n).fill(-1);
  const worst = new Int32Array(s.n); // points each club gets from `fixedWorst` games
  for (const i of idx.confTeams[idx.confOf[team]!]!) {
    if (i === team || (target === 'division' && idx.divOf[i] !== idx.divOf[team])) continue;
    let open = 0;
    for (const g of gamesOfTeam[i]!) {
      if (s.result[g] !== 0 || home[g] === team || away[g] === team) continue;
      if (fixedWorst?.[g]) worst[i]! += mode === 'make' ? 2 : 0;
      else open++;
    }
    const lhs = (points(i) + fromTeam[i]! + worst[i]! + 2 * open) * teamGames;
    const rhs = teamPoints * gamesOfTeam[i]!.length;
    const levelCountsHere = levelFor?.(i) ?? levelCounts;
    const st = statusOf?.(i) ?? 7;
    const can = (st & 1) !== 0 || ((st & 2) !== 0 && levelCountsHere); // counts in some allowed status
    const must = (st & 4) === 0 && ((st & 2) === 0 || levelCountsHere); // counts in every allowed status
    if (!can) continue;
    if (must || (levelCountsHere ? lhs >= rhs : lhs > rhs)) {
      local[i] = teams.length;
      teams.push(i);
      level.push(levelCountsHere);
      forced.push(must);
    }
  }

  const divIds: number[] = [];
  const fixed = teams.map((i) => points(i) + fromTeam[i]! + worst[i]!);
  const branch: [number, number][] = [];
  teams.forEach((i, k) => {
    if (!divIds.includes(idx.divOf[i]!)) divIds.push(idx.divOf[i]!);
    for (const g of gamesOfTeam[i]!) {
      if (s.result[g] !== 0) continue;
      const o = home[g] === i ? away[g]! : home[g]!;
      if (o === team || fixedWorst?.[g]) continue;
      const ko = local[o]!;
      if (ko < 0) {
        if (mode === 'miss') fixed[k]! += 2; // beats a team that can't matter
      } else if (home[g] === i) {
        branch.push([k, ko]); // each contender game once, from its home side
      }
    }
  });

  if (teamGames > 0) {
    forced.forEach((must, k) => {
      if (must) fixed[k] = Math.max(fixed[k]!, Math.floor((teamPoints * gamesOfTeam[teams[k]!]!.length) / teamGames) + 1);
    });
  }

  return {
    target,
    mode,
    levelCounts,
    ...(levelFor ? { level } : {}),
    wildCards: rules.format.wildCards,
    teamPoints,
    teamGames,
    points: fixed,
    games: teams.map((i) => gamesOfTeam[i]!.length),
    division: teams.map((t) => divIds.indexOf(idx.divOf[t]!)),
    rival: teams.map((t) => idx.divOf[t] === idx.divOf[team]),
    divisions: divIds.length,
    branch,
    teams,
  };
}

/** Whether contender `k` with final points `p` counts against the team: level or better, or strictly better (`levelCounts`). */
export function counts(pr: ClinchProblem, k: number, p: number): boolean {
  const lhs = p * pr.teamGames;
  const rhs = pr.teamPoints * pr.games[k]!;
  return (pr.level?.[k] ?? pr.levelCounts) ? lhs >= rhs : lhs > rhs;
}

/**
 * Whether flags `y` (contenders counting against the team) satisfy the search's goal. Monotone: more flags
 * can only help a `miss` search and only hurt a `make` search.
 */
export function goal(pr: ClinchProblem, y: ArrayLike<boolean>): boolean {
  let rivals = 0;
  let total = 0;
  const perDivision = new Int32Array(pr.divisions);
  for (let k = 0; k < pr.points.length; k++) {
    if (!y[k]) continue;
    total++;
    perDivision[pr.division[k]!]!++;
    if (pr.rival[k]) rivals++;
  }
  // Teams that count, minus one division winner from each division that has any.
  let aboveAsWildCards = total;
  for (const n of perDivision) if (n > 0) aboveAsWildCards--;

  if (pr.mode === 'miss') {
    if (pr.target === 'division') return rivals > 0;
    if (pr.target === 'top_seed') return total > 0;
    return rivals > 0 && aboveAsWildCards >= pr.wildCards;
  }
  if (pr.target === 'division') return rivals === 0;
  if (pr.target === 'top_seed') return total === 0;
  return rivals === 0 || aboveAsWildCards <= pr.wildCards - 1;
}

/** A solver's answer: whether a witness exists, or null when it gave up (time limit). */
export interface SearchResult {
  found: boolean | null;
  nodes: number;
}
