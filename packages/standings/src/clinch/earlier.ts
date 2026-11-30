// Ways an earlier run listed, carried into this one (D86). A way decides its outcome whatever happens to every game it
// leaves open, this week and later, so once more results are in, the way with those results applied still decides it:
// a condition a final game meets is dropped, and a way whose condition a final game breaks can no longer happen. The
// run takes what is left as decided without a search, and searches the rest of each list as before, so a list a long
// run finished (or got far with) stays complete as the week's games are played, and stays exact: a cube only a
// result's points could decide (the search plays unplayed games' points in its own favor) is searched again.
//
// That holds only when results were only added: the same clubs, schedule and engine, and every game final then final
// now with the same score. Anything else (a corrected score, a game moved out of the season, another engine) and the
// earlier run is left out.

import type { SeasonIndex, SeasonState } from '../core/season';
import { prepareSeason } from '../standings';
import { UNPLAYED, type StandingsInput } from '../types';
import { STANDINGS_VERSION } from '../version';
import { ANY, type Cube } from './implicants';
import type { ScenariosOutput } from './scenarios';

/** An earlier run's input and output, and optionally a name for it, given back in its report. */
export interface EarlierScenarios {
  id?: string;
  input: StandingsInput;
  output: ScenariosOutput;
}

/** What became of an earlier run given to this one. */
export interface EarlierReport {
  /** The run's `id`, when it was given one. */
  id?: string;
  as_of: string | null;
  /** Its ways were carried in. */
  used: boolean;
  /** Why not, when not used. */
  reason?: string;
  /** Ways carried in, over every list (some may be in lists this run doesn't have). */
  ways: number;
}

/** A list's key: team, target and outcome. */
export const listKey = (team: string, target: string, outcome: string) => `${team}|${target}|${outcome}`;

/**
 * Per list (`listKey`), the ways of the earlier runs that still decide it, as cubes over this week's `games` (game
 * indices of this run's season), and whether each list's earlier ways rest on the integer program; with a report on each
 * run.
 */
export function earlierWays(
  earlier: readonly EarlierScenarios[],
  input: StandingsInput,
  idx: SeasonIndex,
  baseline: SeasonState,
  engine: { rulesId: string; method: string },
  games: readonly number[],
): { ways: Map<string, Cube[]>; bySolver: Set<string>; reports: EarlierReport[] } {
  const ways = new Map<string, Cube[]>();
  const bySolver = new Set<string>();
  const reports: EarlierReport[] = [];
  const position = new Map(games.map((g, v) => [g, v]));
  for (const { id, input: before, output } of earlier) {
    const named = id === undefined ? {} : { id };
    const as_of = output?.as_of ?? null;
    const reason = unusable(before, output, input, idx, baseline, engine);
    if (reason !== null) {
      reports.push({ ...named, as_of, used: false, reason, ways: 0 });
      continue;
    }
    let n = 0;
    for (const sc of output.scenarios) {
      const key = listKey(sc.team, sc.target, sc.outcome);
      for (const alternative of sc.alternatives) {
        const cube = new Uint8Array(games.length).fill(ANY);
        let holds = true;
        for (const c of alternative) {
          const g = idx.gameIndex.get(c.game);
          const bits = c.results.reduce((m, r) => m | (r === 'home' ? 1 : r === 'away' ? 2 : 4), 0);
          if (g === undefined) {
            holds = false;
            break;
          }
          if (baseline.result[g] !== UNPLAYED) {
            // Final now: the condition is met (dropped) or broken (the way can't happen).
            if ((bits & (1 << (baseline.result[g]! - 1))) === 0) holds = false;
            continue;
          }
          const v = position.get(g);
          // Open, but not among this week's games: the way can't be put in this week's terms; leaving it out is safe.
          if (v === undefined) {
            holds = false;
            break;
          }
          cube[v] = cube[v]! & bits;
          if (cube[v] === 0) holds = false;
        }
        if (!holds) continue;
        (ways.get(key) ?? ways.set(key, []).get(key)!).push(cube);
        if (sc.by_solver) bySolver.add(key);
        n++;
      }
    }
    reports.push({ ...named, as_of, used: true, ways: n });
  }
  return { ways, bySolver, reports };
}

/** Why an earlier run's ways can't be carried into this input, or null when they can. */
function unusable(
  before: StandingsInput,
  output: ScenariosOutput,
  input: StandingsInput,
  idx: SeasonIndex,
  baseline: SeasonState,
  engine: { rulesId: string; method: string },
): string | null {
  if (output?.schema !== 'scenarios-output/1' || !Array.isArray(output.scenarios)) return 'not a scenarios output';
  if (output.method !== engine.method || output.engine_version !== STANDINGS_VERSION || output.rules_id !== engine.rulesId) {
    return `made by another engine (${output.method} ${output.engine_version} ${output.rules_id})`;
  }
  if (before?.league !== input.league || before.season !== input.season || output.league !== input.league || output.season !== input.season) {
    return 'another league or season';
  }
  let then: ReturnType<typeof prepareSeason>;
  try {
    then = prepareSeason(before);
  } catch (e) {
    return `its input is invalid: ${(e as Error).message}`;
  }
  const a = then.idx;
  if (a.teamIds.length !== idx.teamIds.length) return 'other clubs';
  for (let i = 0; i < a.teamIds.length; i++) {
    const j = idx.teamIndex.get(a.teamIds[i]!);
    if (j === undefined || a.conferenceNames[a.confOf[i]!] !== idx.conferenceNames[idx.confOf[j]!] || a.divisionNames[a.divOf[i]!] !== idx.divisionNames[idx.divOf[j]!]) {
      return 'other clubs';
    }
  }
  if (a.gameIds.length !== idx.gameIds.length) return 'another schedule';
  for (let g = 0; g < a.gameIds.length; g++) {
    const h = idx.gameIndex.get(a.gameIds[g]!);
    if (h === undefined || a.teamIds[a.home[g]!] !== idx.teamIds[idx.home[h]!] || a.teamIds[a.away[g]!] !== idx.teamIds[idx.away[h]!]) return 'another schedule';
    if (then.baseline.result[g] === UNPLAYED) continue;
    if (then.baseline.result[g] !== baseline.result[h] || then.baseline.homeScore[g] !== baseline.homeScore[h] || then.baseline.awayScore[g] !== baseline.awayScore[h]) {
      return `game ${a.gameIds[g]}'s result or score changed`;
    }
  }
  return null;
}
