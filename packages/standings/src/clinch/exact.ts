// Clinch and elimination with the real tiebreakers (D58, features/14 §3).
//
// The search looks for a witness, as the conservative check does: a completion of the remaining games in which
// the team misses the target (proving "clinched" if none exists) or makes it (proving "eliminated"). Now the
// completion is judged by the full NFL procedure. What no completion can tell, points scored and allowed in
// games not yet played, the coin toss and net touchdowns, becomes a choice the search makes in its own favor,
// so a claim holds however those turn out.
//
// Two points-only checks bound every node of the search:
// - With ties in percentage given to the search, no witness means none exists under any tiebreakers: prune.
// - With ties given against the search, a witness holds whatever the tiebreakers say: done.
// Only between the two, where the answer depends on tiebreakers, does the search branch, and only on games of
// the team and of clubs that could still finish either side of it. Once none is left, every club that can finish
// level with the team has all its games decided, and the completion is judged. Other games stay open: clubs sure
// to finish above or below the team can't change its outcome by who wins among them (the number of non-division
// winners above it doesn't depend on which of them wins a division), so those games matter only to strength of
// victory and schedule, which ask for them when they do.

import { NeedGames, type Projection, type TieResolver } from '../core/context';
import { LazyOrder } from '../core/procedure';
import type { RulesModule } from '../core/rules';
import { SeasonState, type SeasonIndex } from '../core/season';
import { seedingContext } from '../core/seeding';
import { AWAY_WIN, HOME_WIN, TIE, UNPLAYED, type Outcome } from '../types';
import { buildProblem, type ClinchQuestion, type ClinchTarget } from './problem';
import { branchAndBound } from './solvers';

/**
 * Whether `team` reaches `target` in state `s`, computing only the ties that can decide it. With a projection,
 * `s` may still have unplayed games among clubs that can't finish level with the team.
 */
export function teamReaches(
  s: SeasonState,
  rules: RulesModule,
  resolver: TieResolver,
  team: number,
  target: ClinchTarget,
  projection: Projection | null = null,
): boolean {
  const idx = s.idx;
  const { ctx, ensureDivision, divisionWinners } = seedingContext(s, rules, resolver, null, projection);
  const wonDivision = ensureDivision(idx.divOf[team]!, 1, 'division_title')[0] === team;
  if (target === 'division') return wonDivision;
  if (target === 'playoffs' && wonDivision) return true;
  if (target === 'top_seed' && !wonDivision) return false;

  const c = idx.confOf[team]!;
  const winners = divisionWinners(c);
  const conf = idx.conferenceNames[c]!;
  if (target === 'top_seed') {
    ctx.label = `${conf} division winners`;
    ctx.kind = 'seeding';
    return new LazyOrder(winners, s).ensure(1, rules.wildCard, ctx)[0] === team;
  }
  ctx.label = `${conf} wild card`;
  ctx.kind = 'wild_card';
  const rest = idx.confTeams[c]!.filter((t) => !winners.includes(t));
  return new LazyOrder(rest, s).ensure(rules.format.wildCards, rules.wildCard, ctx).includes(team);
}

export interface ExactResult {
  /** Whether a witness exists; null when the search ran out of time. */
  found: boolean | null;
  /** Search nodes, completions judged with the full procedure, and branchings asked for by strength of victory or schedule. */
  nodes: number;
  leaves: number;
  needs: number;
  /**
   * With `opts.witness`, when one was found: a result for every game (decided ones as they are) under which the team
   * misses the target (or makes it, for "eliminated"), for some way the unknowable steps go (every way, with `allTies`).
   */
  witness?: Int8Array;
  /** The witness rests on a strength-of-victory or schedule choice the search didn't refine (past `refineDepth`). */
  unverified?: boolean;
}

const TIMEOUT = Symbol('timeout');

/**
 * @param opts.winsOut   Fix the team's remaining games as wins first, for "controls its own destiny".
 * @param opts.deadline  Give up (found: null) after this `performance.now()` time.
 * @param opts.maxNodes  Or after this many search nodes: the same answer on any machine, for tests.
 * @param opts.witness   Return the witness found (clinching scenarios reuse them, scenarios.ts).
 * @param opts.allTies   A witness must hold however the unknowable steps go, not just one way: "eliminated" then
 *                       asks whether the team can still be sure to make it.
 */
export function exactSearch(
  idx: SeasonIndex,
  baseline: SeasonState,
  rules: RulesModule,
  team: number,
  target: ClinchTarget,
  question: ClinchQuestion,
  opts: { winsOut?: boolean; deadline?: number; maxNodes?: number; refineDepth?: number; witness?: boolean; allTies?: boolean } = {},
): ExactResult {
  const deadline = opts.deadline ?? Infinity;
  const maxNodes = opts.maxNodes ?? Infinity;
  const make = question === 'eliminated';
  const s = new SeasonState(idx);
  s.copyFrom(baseline);

  const left = new Int32Array(s.n);
  let open = 0;
  for (let g = 0; g < idx.gameIds.length; g++) {
    if (s.result[g] !== UNPLAYED) continue;
    open++;
    left[idx.home[g]!]!++;
    left[idx.away[g]!]!++;
  }
  const play = (g: number, outcome: Outcome) => {
    s.apply(g, outcome);
    left[idx.home[g]!]!--;
    left[idx.away[g]!]!--;
    open--;
  };
  const undo = (g: number) => {
    s.unapply(g);
    left[idx.home[g]!]!++;
    left[idx.away[g]!]!++;
    open++;
  };
  // The team's own games are fixed first: won for "controls its own destiny", otherwise lost when looking for a
  // miss and won when looking for a make. That loses no witness. A better result for the team raises its
  // percentage, and percentage comes before any tiebreaker: every club ranked above it afterwards has a
  // percentage above its old one, so was ranked above it before. The opponent's extra win can at most move a
  // division title to the opponent, putting the old winner, who had at least the opponent's old percentage,
  // into the wild-card pool instead.
  const win = opts.winsOut || make;
  for (const g of idx.teamGames[team]!) {
    if (s.result[g] === UNPLAYED) play(g, (idx.home[g] === team) === win ? HOME_WIN : AWAY_WIN);
  }

  // Clubs whose position against the team can matter: its conference (its division, for the division title).
  const games = (i: number) => idx.teamGames[i]!.length;
  const rivals = idx.confTeams[idx.confOf[team]!]!.filter((i) => i !== team && (target !== 'division' || idx.divOf[i] === idx.divOf[team]));

  // Ties already settled for the bounds (wild card and top seed). The team's games are all decided, so its record,
  // conference record and head-to-head results are final. Take a division other than the team's in which every club
  // that could finish level with it is sure of a better conference record and never lost to... the team never beat
  // it. Then in any wild-card or seeding tie that includes the team and that division's best-ranked club, the team
  // can't come out first: it can't win a head-to-head step or sweep against that club, that club can't be swept, and
  // at conference record the club is ahead. The division's clubs therefore all rank ahead of the team, and a level
  // one can count against it in a make search. Symmetrically, when the team is sure of the better conference record
  // and none of the division's clubs ever beat it, they rank behind it, so a level one needn't count in a miss
  // search; that needs the team never to be pruned for a division rival, so no rival may be able to finish level.
  const n = s.n;
  const confGames = (i: number) => {
    let open = 0, all = 0;
    for (const g of idx.teamGames[i]!) {
      if (!idx.conferenceGame[g]) continue;
      all++;
      if (s.result[g] === UNPLAYED) open++;
    }
    return { open, all };
  };
  const teamConf = { num: 2 * s.cw[team]! + s.ct[team]!, den: 2 * confGames(team).all };
  const ownDivision = idx.divOf[team]!;
  const levelSettled = new Int8Array(n); // per team: +1 counts against the team when level, -1 doesn't, 0 unknown
  const settleTies = (): ((i: number) => boolean | undefined) | undefined => {
    if (target === 'division' || teamConf.den === 0) return undefined;
    const tNum = s.pctNum(team);
    const tG = games(team);
    const canBeLevel = (i: number) => {
      const lo = s.pctNum(i);
      return lo * tG <= tNum * games(i) && (lo + 2 * left[i]!) * tG >= tNum * games(i);
    };
    if (!make && idx.divTeams[ownDivision]!.some((i) => i !== team && canBeLevel(i))) return undefined;
    // Conference record applies to a tie only if every club in it has conference games, so one that can be level
    // with the team and has none could skip the step in any tie, and nothing is settled.
    if (rivals.some((i) => canBeLevel(i) && confGames(i).all === 0)) return undefined;
    levelSettled.fill(0);
    let any = false;
    for (const d of idx.divsOfConf[idx.confOf[team]!]!) {
      if (d === ownDivision) continue;
      const level = idx.divTeams[d]!.filter(canBeLevel);
      if (level.length === 0) continue;
      const settled = level.every((i) => {
        const { open, all } = confGames(i);
        const num = 2 * s.cw[i]! + s.ct[i]!;
        // Conference percentages over full schedules, cross-multiplied: the club's worst against the team's, or its best.
        return make
          ? s.h2hW[team * n + i] === 0 && num * teamConf.den > teamConf.num * 2 * all
          : s.h2hW[i * n + team] === 0 && (num + 2 * open) * teamConf.den < teamConf.num * 2 * all;
      });
      if (!settled) continue;
      any = true;
      for (const i of level) levelSettled[i] = make ? 1 : -1;
    }
    return any ? (i) => (levelSettled[i] === 0 ? undefined : levelSettled[i] === 1) : undefined;
  };

  let nodes = 0;
  let leaves = 0;
  let needs = 0;
  // How many open games strength of victory or schedule may have the search branch on along one path; beyond
  // that, an undecided one is the search's choice. Each level can triple the work.
  const refineDepth = opts.refineDepth ?? 3;
  let refined = 0;
  const check = () => {
    if (++nodes > maxNodes || ((nodes & 63) === 0 && performance.now() > deadline)) throw TIMEOUT;
  };

  // Ties last: they rarely produce a witness the other two results don't.
  const HOME_FIRST: readonly Outcome[] = [HOME_WIN, AWAY_WIN, TIE];
  const AWAY_FIRST: readonly Outcome[] = [AWAY_WIN, HOME_WIN, TIE];

  // The next game to branch on: games of clubs that can still finish level with the team, two such clubs first, then
  // the clubs with the fewest games left (on hard 2020–2023 proofs this took ~10% fewer nodes than the alternatives).
  const weight = new Int32Array(s.n);
  const pick = (): number => {
    const tLo = s.pctNum(team);
    const tHi = tLo + 2 * left[team]!;
    const tG = games(team);
    weight.fill(0); // the team's own games are already fixed
    for (const i of rivals) {
      const lo = s.pctNum(i);
      const hi = lo + 2 * left[i]!;
      // Some final record of i is level with some final record of the team.
      if (left[i]! > 0 && hi * tG >= tLo * games(i) && lo * tG <= tHi * games(i)) weight[i] = 1;
    }
    let best = -1;
    let bestScore = 0;
    for (let i = 0; i < s.n; i++) {
      if (!weight[i]) continue;
      for (const g of idx.teamGames[i]!) {
        if (s.result[g] !== UNPLAYED) continue;
        const h = idx.home[g]!;
        const a = idx.away[g]!;
        const score = (weight[h]! + weight[a]!) * 64 - left[h]! - left[a]!; // then clubs nearest to decided
        if (score > bestScore) {
          bestScore = score;
          best = g;
        }
      }
    }
    return best;
  };

  // Which result of game g to try first. A proof tries them all, so this only changes how soon a witness turns up,
  // which a fixed order can take minutes over (2025 TEN week 12: 6 minutes to find it can still make the playoffs,
  // 2 seconds this way). Two clubs that can finish either side of the team: for a playoff spot in a make search,
  // the win goes to the club ahead, piling wins on clubs that are above the team anyway; for a miss, to the club
  // behind, so more clubs pass it; the reverse for the division and the top seed, where any one club above decides
  // it. Against a club that can't: the one that can loses for a make and wins for a miss. On every 2020–2025
  // search from week 9 on, this took about 20% less time than home team first, with no answer changed.
  const concentrate = make === (target === 'playoffs');
  const firstTry = (g: number): readonly Outcome[] => {
    const h = idx.home[g]!;
    const a = idx.away[g]!;
    if (weight[h] && weight[a]) {
      const ph = s.pctNum(h) * games(a);
      const pa = s.pctNum(a) * games(h);
      return (concentrate ? ph >= pa : ph <= pa) ? HOME_FIRST : AWAY_FIRST;
    }
    if (!weight[h] && !weight[a]) return HOME_FIRST;
    return !!weight[h] !== make ? HOME_FIRST : AWAY_FIRST;
  };

  // The witness, for `opts.witness`: the results at the moment one is found, any result for a game left open (an
  // open game there can't change the outcome).
  let witness: Int8Array | undefined;
  let unverified = false;
  const capture = () => {
    if (!opts.witness || witness) return;
    witness = Int8Array.from(s.result);
    for (let g = 0; g < witness.length; g++) if (witness[g] === UNPLAYED) witness[g] = HOME_WIN;
  };
  const surely = (): boolean => {
    const found = branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'other'), deadline).found;
    if (found === null) throw TIMEOUT;
    return found;
  };
  // The points-only bound proved a witness exists among the open games' results without naming one: fix the games of
  // clubs that can still finish level with the team one at a time, keeping a result under which the bound still holds
  // (one always does). Then every club is surely above or below the team, so the rest don't matter.
  const name = () => {
    const played: number[] = [];
    try {
      for (let g = pick(); g >= 0; g = pick()) {
        const kept = firstTry(g).some((outcome) => {
          play(g, outcome);
          if (surely()) return true;
          undo(g);
          return false;
        });
        if (!kept) throw new Error('the points-only witness was lost while naming it');
        played.push(g);
      }
      capture();
    } finally {
      for (const g of played.reverse()) undo(g);
    }
  };

  const search = (): boolean => {
    check();
    if (branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'search', settleTies()), deadline).found === false) return false;
    if (branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'other'), deadline).found === true) {
      if (opts.witness) name();
      return true;
    }
    const g = pick();
    if (g >= 0) return branch(g, firstTry(g));
    return judge();
  };

  const branch = (g: number, outcomes: readonly Outcome[] = HOME_FIRST): boolean => {
    for (const outcome of outcomes) {
      play(g, outcome);
      let hit: boolean;
      try {
        hit = search();
      } finally {
        undo(g);
      }
      if (hit) return true;
    }
    return false;
  };

  // Every club that can finish level with the team has all its games decided: run the procedure, trying every
  // way the unknowable steps could go. Strength of victory or schedule left undecided by open games is first
  // treated as one more choice. That can only add witnesses, so finding none settles it. A witness that needed such
  // a choice may not be real: the search then branches on the open games that decide it (up to `refineDepth` deep;
  // past that the witness stands, and the claim waits).
  const judge = (): boolean => {
    leaves++;
    const tNum = s.pctNum(team);
    const tDen = s.pctDen(team);
    // A club's final percentage lies between losing and winning all its open games; ties among clubs that can't
    // finish level with the team (all surely above it, or all surely below) don't change its outcome.
    const settled = (c: number) => (s.pctNum(c) + 2 * left[c]!) * tDen < tNum * 2 * games(c) || s.pctNum(c) * tDen > tNum * 2 * games(c);
    let asked: readonly number[] = [];
    const projection: Projection = {
      open: open > 0,
      irrelevant: (clubs) => clubs.every(settled),
      refine: (games) => {
        asked = games;
        return false;
      },
    };
    const choices: { pick: number; arity: number }[] = [];
    let need: readonly number[] | null = null;
    for (;;) {
      check();
      let depth = 0;
      let openChoice: readonly number[] | null = null;
      const resolver: TieResolver = {
        decide(clubs, reason) {
          if (reason === 'open_games') openChoice ??= asked;
          // The team last when looking for a miss, first when looking for a make; the reverse when every way must hold.
          const ordered = [...clubs].sort((x, y) => (x === team ? 1 : 0) - (y === team ? 1 : 0));
          if (make !== !!opts.allTies) ordered.reverse();
          if (depth === choices.length) choices.push({ pick: 0, arity: ordered.length });
          return ordered[choices[depth++]!.pick]!;
        },
      };
      let hit = false;
      let pending: readonly number[] | null = null;
      try {
        hit = teamReaches(s, rules, resolver, team, target, projection) === make;
      } catch (e) {
        // A tied club with games still open: can't happen when every club that can be level is decided.
        if (!(e instanceof NeedGames)) throw e;
        pending = e.games;
      }
      if (!opts.allTies) {
        if (hit && openChoice === null) {
          capture();
          return true;
        }
        need ??= hit ? openChoice : pending;
      } else if (!hit) {
        // One way the unknowable steps go fails: no witness here, unless that way rests on open games.
        const undecided = pending ?? openChoice;
        if (undecided === null) return false;
        need ??= undecided;
      }
      choices.length = depth;
      while (choices.length > 0 && choices.at(-1)!.pick === choices.at(-1)!.arity - 1) choices.pop();
      if (choices.length === 0) break;
      choices.at(-1)!.pick++;
    }
    if (need === null) {
      // Every way held (allTies), or none did.
      if (!opts.allTies) return false;
      capture();
      return true;
    }
    if (refined >= refineDepth) {
      unverified = true;
      capture();
      return true;
    }
    needs++;
    refined++;
    try {
      return branch(need.find((g) => s.result[g] === UNPLAYED)!);
    } finally {
      refined--;
    }
  };

  try {
    const found = search();
    return { found, nodes, leaves, needs, ...(found ? { witness, unverified } : {}) };
  } catch (e) {
    if (e === TIMEOUT) return { found: null, nodes, leaves, needs };
    throw e;
  }
}
