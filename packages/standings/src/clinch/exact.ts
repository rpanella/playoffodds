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

import { NeedGames, type LinearCondition, type OpenStep, type Projection, type TieResolver } from '../core/context';
import { LazyOrder } from '../core/procedure';
import type { RulesModule } from '../core/rules';
import { SeasonState, type SeasonIndex } from '../core/season';
import { seedingContext } from '../core/seeding';
import { AWAY_WIN, HOME_WIN, TIE, UNPLAYED, type Outcome } from '../types';
import { meetConditions } from './linear';
import { clinchModel, eliminationModel, solveModel, type IntegerSolver } from './milp';
import { buildProblem, type ClinchQuestion, type ClinchTarget } from './problem';
import { branchAndBound, stayBelowTight } from './solvers';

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
   * Ways of the unknowable steps resting on strength of victory or schedule that its conditions settled (D71): proved
   * impossible (dropped), or played out to a witness.
   */
  conditions: { impossible: number; realized: number };
  /**
   * With `opts.witness`, when one was found: a result for every game (decided ones as they are) under which the team
   * misses the target (or makes it, for "eliminated"), for some way the unknowable steps go (every way, with `allTies`).
   */
  witness?: Int8Array;
  /** The witness rests on a strength-of-victory or schedule choice the search didn't refine (past `refineDepth`). */
  unverified?: boolean;
  /**
   * The answer came from the integer program (D73): it has no solution (no witness, proved by the solver, not the
   * search), or it gave a candidate the search confirmed as a witness.
   */
  solver?: 'infeasible' | 'candidate';
}

const TIMEOUT = Symbol('timeout');
/** The most clubs of one division level with the team that ties are settled among (sets grow as 2^n). */
const MAX_SETTLED_LEVEL = 8;

/**
 * @param opts.winsOut   Fix the team's remaining games as wins first, for "controls its own destiny".
 * @param opts.deadline  Give up (found: null) after this `performance.now()` time.
 * @param opts.maxNodes  Or after this many search nodes: the same answer on any machine, for tests.
 * @param opts.witness   Return the witness found (clinching scenarios reuse them, scenarios.ts).
 * @param opts.allTies   A witness must hold however the unknowable steps go, not just one way: "eliminated" then
 *                       asks whether the team can still be sure to make it.
 * @param opts.conditions  Settle strength of victory and schedule by their conditions on open games before branching
 *                       on those games (default true; false for tests of the branching).
 * @param opts.solver    An integer-program solver (HiGHS) for eliminations from the top seed or the playoffs that the
 *                       restarts leave open (D73); without one the search runs to the end on its own.
 * @param opts.solverFirst  Ask the solver before searching at all, for tests of its model.
 */
export function exactSearch(
  idx: SeasonIndex,
  baseline: SeasonState,
  rules: RulesModule,
  team: number,
  target: ClinchTarget,
  question: ClinchQuestion,
  opts: {
    winsOut?: boolean;
    deadline?: number;
    maxNodes?: number;
    refineDepth?: number;
    witness?: boolean;
    allTies?: boolean;
    conditions?: boolean;
    solver?: IntegerSolver;
    solverFirst?: boolean;
  } = {},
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

  // Ties already settled for the bounds. The team's games are all decided, so its record, division and conference
  // records and head-to-head results are final, and some ties with it already have a known winner: a club level with
  // the team then surely counts against it, or surely doesn't.
  //
  // In the team's division, the division order ranks its level clubs, and a wild-card tie looks at each division's
  // highest-ranked club first, so the division order decides between the team and a division rival in any tie. That
  // order picks one club at a time from a shrinking set of level clubs, so the team comes after rival x if it can't be
  // picked first from any set that holds both (`notPickedFirst`), and before it if x can't be.
  //
  // Against another division's club x, in a wild-card or seeding tie that includes the team and x as its division's
  // highest-ranked club, the team can't come out first if it never beat x and x is sure of the better conference
  // record: the team can't win a head-to-head step or sweep against x, x can't be swept, and at conference record x
  // is ahead. Symmetrically, when x never beat the team and the team is sure of the better conference record, x
  // can't come out first while the team is in the tie, so x never counts in a miss search; that needs the team to be
  // its division's highest-ranked club in every wild-card tie it is in (for the top seed, seeding ties are among
  // division winners), which `settleTies` checks (D72). Level at conference record, the two-club steps can decide it
  // too (D72, there). Either way the bound also takes the most-counting club of each division as its winner, so the
  // division's other level clubs must rank below such clubs (make) or above them (miss) in its order: then a make
  // search's settled clubs always include the division's highest-ranked club in the tie, and a level winner counts
  // exactly when the bound counts it.
  const n = s.n;
  const h2hRange = (c: number, set: readonly number[]): [number, number, number] => {
    let num = 0, den = 0, open = 0;
    for (const o of set) {
      if (o === c) continue;
      const w = s.h2hW[c * n + o]!, l = s.h2hW[o * n + c]!, t = s.h2hT[c * n + o]!;
      num += 2 * w + t;
      den += 2 * (w + l + t);
    }
    for (const g of idx.teamGames[c]!) {
      if (s.result[g] === UNPLAYED && set.includes(idx.home[g] === c ? idx.away[g]! : idx.home[g]!)) open++;
    }
    return [num, num + 2 * open, den + 2 * open];
  };
  const divisionRange = (c: number): [number, number, number] => {
    let open = 0;
    for (const g of idx.teamGames[c]!) if (s.result[g] === UNPLAYED && idx.divisionGame[g]) open++;
    const num = 2 * s.dw[c]! + s.dt[c]!;
    return [num, num + 2 * open, 2 * (s.dw[c]! + s.dl[c]! + s.dt[c]! + open)];
  };
  // Each club's scheduled opponents, game by game. A judged tie's clubs have all their games decided, so the common
  // games step then counts games against the opponents every club in the tie is scheduled to play.
  const opponents = idx.teamGames.map((gs, c) => gs.map((g) => (idx.home[g] === c ? idx.away[g]! : idx.home[g]!)));
  const opponentCount = new Int32Array(n);
  const commonRanges = (set: readonly number[]): [number, number, number][] => {
    opponentCount.fill(0);
    for (const z of set) for (const o of new Set(opponents[z])) opponentCount[o]!++;
    return set.map((c) => {
      let num = 0, den = 0, open = 0;
      idx.teamGames[c]!.forEach((g, k) => {
        if (opponentCount[opponents[c]![k]!] !== set.length) return;
        den += 2;
        if (s.result[g] === UNPLAYED) {
          open++;
          return;
        }
        const r = s.gameResultFor(g, c);
        num += r > 0 ? 2 : r === 0 ? 1 : 0;
      });
      return [num, num + 2 * open, den];
    });
  };
  const confGames = (i: number) => {
    let open = 0, all = 0;
    for (const g of idx.teamGames[i]!) {
      if (!idx.conferenceGame[g]) continue;
      all++;
      if (s.result[g] === UNPLAYED) open++;
    }
    return { open, all };
  };
  const conferenceRange = (c: number): [number, number, number] => {
    const { open, all } = confGames(c);
    const num = 2 * s.cw[c]! + s.ct[c]!;
    return [num, num + 2 * open, 2 * all];
  };
  // The steps the division order starts with, as every club's percentage range, in the rules' order: those of
  // head-to-head among the set, division record, common games and conference record that both its two-club and its
  // multi-club order start with, up to the first other step (rules/nfl/2020.md has all four).
  const rangesOf: Record<string, (set: readonly number[]) => [number, number, number][]> = {
    head_to_head: (set) => set.map((z) => h2hRange(z, set)),
    division_record: (set) => set.map(divisionRange),
    common_games: commonRanges,
    conference_record: (set) => set.map(conferenceRange),
  };
  const { twoClub, multiClub } = rules.division;
  const divisionSteps: ((set: readonly number[]) => [number, number, number][])[] = [];
  for (let k = 0; k < twoClub.length && twoClub[k]!.id === multiClub[k]?.id && rangesOf[twoClub[k]!.id]; k++) {
    divisionSteps.push(rangesOf[twoClub[k]!.id]!);
  }
  // Settling against division rivals for a playoff spot, and against other divisions' clubs, relies on a wild-card
  // order like the NFL's: each division's highest-ranked club only, then head-to-head (two clubs) or a sweep (more),
  // then conference record. Under rules that order it otherwise, only ties with division rivals are settled, and only
  // for the division title and the top seed.
  const wildCard = rules.wildCard;
  const nflWildCard =
    wildCard.pruneToDivisionLeaders &&
    wildCard.twoClub[0]?.id === 'head_to_head' &&
    wildCard.twoClub[1]?.id === 'conference_record' &&
    wildCard.multiClub[0]?.id === 'head_to_head_sweep' &&
    wildCard.multiClub[1]?.id === 'conference_record';
  // Whether club c surely isn't the one the division tiebreaker picks first from `set` (clubs of one division at the
  // same percentage, at least one of them in `ahead`), given that it isn't from any smaller such set: `allBehind`
  // checks them all. At each of those steps, either some club surely beats c there, and c drops out; or some club of
  // `ahead` is surely at least as good as c there, so if c survives the step so does that club, and the next step
  // decides (nobody dropped out) or the procedure restarts with a smaller set holding both (D68: the division
  // procedure restarts whenever a club drops out, rules/nfl/2020.md, and a division has at most four clubs).
  // Otherwise c might come out first. Percentages as [lowest, highest, den].
  const notPickedFirst = (c: number, set: readonly number[], ahead: readonly number[]): boolean => {
    for (const step of divisionSteps) {
      const r = step(set);
      if (r.some(([, , den]) => den === 0)) return false;
      const [, cHi, cDen] = r[set.indexOf(c)]!;
      if (set.some((z, k) => z !== c && r[k]![0] * cDen > cHi * r[k]![2])) return true;
      if (!set.some((z, k) => ahead.includes(z) && r[k]![0] * cDen >= cHi * r[k]![2])) return false;
    }
    return false;
  };
  // Whether every club of `clubs` is surely never picked first from a set of `level` that also holds one of `ahead`.
  // Every set is checked, so past `MAX_SETTLED_LEVEL` level clubs (far beyond any real division) nothing is settled.
  const allBehind = (clubs: readonly number[], ahead: readonly number[], level: readonly number[]): boolean =>
    level.length <= MAX_SETTLED_LEVEL &&
    clubs.every((c) => {
      const others = level.filter((i) => i !== c);
      for (let mask = 1; mask < 1 << others.length; mask++) {
        const set = [c, ...others.filter((_, k) => (mask & (1 << k)) !== 0)];
        if (set.some((i) => ahead.includes(i)) && !notPickedFirst(c, set, ahead)) return false;
      }
      return true;
    });
  const teamConf = { num: 2 * s.cw[team]! + s.ct[team]!, den: 2 * confGames(team).all };
  const ownDivision = idx.divOf[team]!;
  const levelSettled = new Int8Array(n); // per team: +1 counts against the team when level, -1 doesn't, 0 unknown
  // Level clubs whose tie with the team could be settled once their games (or a division rival's) are decided: the
  // search branches on their games first.
  const blocking = new Uint8Array(n);
  const settled = (i: number) => (levelSettled[i] === 0 ? undefined : levelSettled[i] === 1);
  const settleTies = (): ((i: number) => boolean | undefined) | undefined => {
    const tNum = s.pctNum(team);
    const tG = games(team);
    const canBeLevel = (i: number) => {
      const lo = s.pctNum(i);
      return lo * tG <= tNum * games(i) && (lo + 2 * left[i]!) * tG >= tNum * games(i);
    };
    levelSettled.fill(0);
    blocking.fill(0);
    let any = false;
    const own = idx.divTeams[ownDivision]!.filter((i) => i !== team && canBeLevel(i));
    const ownSettles = target !== 'playoffs' || nflWildCard;
    for (const x of own) {
      if (!ownSettles) break;
      // Made: the team is never picked first from a set holding x. Missed: x is never picked first from one holding the team.
      if (make ? !allBehind([team], [x], [team, ...own]) : !allBehind([x], [team], [team, ...own])) {
        blocking[x] = 1;
        continue;
      }
      levelSettled[x] = make ? 1 : -1;
      any = true;
    }
    const done = any ? settled : undefined;
    if (target === 'division' || teamConf.den === 0 || !nflWildCard) return done;
    // A miss search settles clubs of other divisions behind the team only if the team is its division's highest-ranked
    // club in every wild-card tie it is in (D72). That holds when at most one rival can finish above it, or level
    // without being settled behind it: if that rival ends up ahead, every other rival is behind the team, so it wins the
    // division and leaves the wild-card pool. (D64 asked every rival that can be level to be settled behind.) Seeding
    // ties for the top seed are among division winners, where the team, if it is one, is its division's only club.
    if (!make && target === 'playoffs') {
      const canBeAhead = (i: number) => (s.pctNum(i) + 2 * left[i]!) * tG > tNum * games(i) || (canBeLevel(i) && levelSettled[i] !== -1);
      if (idx.divTeams[ownDivision]!.filter((i) => i !== team && canBeAhead(i)).length > 1) return done;
    }
    // Conference record applies to a tie only if every club in it has conference games, so one that can be level
    // with the team and has none could skip the step in any tie, and nothing more is settled.
    if (rivals.some((i) => canBeLevel(i) && confGames(i).all === 0)) return done;
    const otherDivisions = idx.divsOfConf[idx.confOf[team]!]!.filter((d) => d !== ownDivision);
    const levelIn = new Map(otherDivisions.map((d) => [d, idx.divTeams[d]!.filter(canBeLevel)]));
    // Whether some club of division d that can be level with the team can also finish with its conference percentage.
    const canTieConference = new Map(
      otherDivisions.map((d) => [
        d,
        levelIn.get(d)!.some((z) => {
          const { open, all } = confGames(z);
          const num = 2 * s.cw[z]! + s.ct[z]!;
          return num * teamConf.den <= teamConf.num * 2 * all && (num + 2 * open) * teamConf.den >= teamConf.num * 2 * all;
        }),
      ]),
    );
    const commonGamesNext = wildCard.twoClub[2]?.id === 'common_games_min_4';
    for (const d of otherDivisions) {
      const level = levelIn.get(d)!;
      // With no third division's club able to tie the team at conference record, a tie holding the team and a club x of
      // division d (its highest-ranked) comes down to the two of them whenever both pass that step, and the procedure
      // restarts there with the two-club steps: head-to-head, conference record again, then common games (D72).
      const alone = !otherDivisions.some((d2) => d2 !== d && canTieConference.get(d2));
      // Conference percentages over full schedules, cross-multiplied: the club's worst against the team's, or its best.
      // Ahead (make): the team never beat x, and x is sure of the better conference record; or, alone, sure of at
      // least as good a one and then sure to win the two-club steps: it beat the team (and they never tied), or they
      // never met and x is sure of the better record in at least four common games. Behind (miss): the reverse.
      const sure = level.filter((x) => {
        const { open, all } = confGames(x);
        const num = 2 * s.cw[x]! + s.ct[x]!;
        const teamWon = s.h2hW[team * n + x]!;
        const xWon = s.h2hW[x * n + team]!;
        const tied = s.h2hT[team * n + x]!;
        const [worst, best] = [num * teamConf.den, (num + 2 * open) * teamConf.den];
        const teamPct = teamConf.num * 2 * all;
        const [ahead, behind] = make ? [x, team] : [team, x];
        if (make ? teamWon > 0 : xWon > 0) return false;
        if (make ? worst > teamPct : best < teamPct) return true;
        if (!alone || (make ? worst < teamPct : best > teamPct)) return false;
        if ((make ? xWon : teamWon) > 0 && tied === 0) return true;
        if (!commonGamesNext || xWon + teamWon + tied > 0) return false;
        const [[aheadLo, , aheadDen], [, behindHi, behindDen]] = commonRanges([ahead, behind]) as [[number, number, number], [number, number, number]];
        return aheadDen >= 8 && behindDen >= 8 && aheadLo * behindDen > behindHi * aheadDen;
      });
      if (sure.length === 0) continue;
      // The division's winner, when level, must be a club that counts exactly when the bound counts it: a sure club in
      // a make search (every sure club precedes every other level club), any other in a miss search (every sure club
      // follows them).
      const unsure = level.filter((i) => !sure.includes(i));
      if (make ? !allBehind(unsure, sure, level) : !allBehind(sure, unsure, level)) {
        for (const i of level) blocking[i] = 1;
        continue;
      }
      any = true;
      for (const i of sure) levelSettled[i] = make ? 1 : -1;
    }
    return any ? settled : undefined;
  };

  // Forced results (D67, D72): results every witness has, played at once. Each comes from the state at the start of a
  // pass, and every witness of that state has all of them, so a pass plays them together; where a move depends on the
  // room a club has left, the room is read from the current state (a forced game gives the other club points).
  // - Make, division or top seed: every rival must finish below the team, or level without being settled ahead of it
  //   (one above it, or settled ahead when level, is ahead of it in the division or is, or trails, a division winner
  //   ahead of it), so it has a most it may finish with. The max flow that checks every rival can stay there also
  //   finds the tight ones, which finish at exactly their most in every witness with all of it from games among
  //   themselves (`stayBelowTight`). A tight rival loses every other game, and one with a single such game left takes
  //   exactly the points it has room for from it. A rival with no room is tight on its own (D67). (A rival with one
  //   point of room can't win either: the search drops that result when it branches.)
  // - Make, playoff spot: when a club of the team's division is surely ahead of it, and the clubs surely ahead fill all
  //   but one wild card even without each division's best (a division winner), a club with no room in a division that
  //   already has a club surely ahead loses every open game: a point would put it ahead too, filling the last one.
  // - Miss: a rival the team can't miss without (no set of clubs that can get ahead of it makes it miss when this one
  //   doesn't), and that needs every open game to get ahead, wins them all.
  // Returns whether a witness can remain, whether a result was played (pushed on `forced`), and whether the flow
  // already checked the points-only bound at this state.
  const propagates = games(team) > 0;
  const isRival = new Uint8Array(n);
  for (const i of rivals) isRival[i] = 1;
  // A rival's room: the points it may still take without counting against the team in a make search.
  const roomOf = (i: number): number => {
    if (!isRival[i]) return Infinity;
    const limit = s.pctNum(team) * games(i);
    const most = levelSettled[i] === 1 ? Math.ceil(limit / games(team)) - 1 : Math.floor(limit / games(team));
    return most - s.pctNum(i);
  };
  // The fewest points with which rival i can count against the team in a miss search.
  const fewestToCount = (i: number): number => {
    const limit = s.pctNum(team) * games(i);
    return levelSettled[i] === -1 ? Math.floor(limit / games(team)) + 1 : Math.ceil(limit / games(team));
  };
  const tight = new Uint8Array(n);
  const forcedClub = new Uint8Array(n);
  const perDivision = new Int32Array(idx.divTeams.length);
  const propagate = (forced: number[], ties: ((i: number) => boolean | undefined) | undefined): { ok: boolean; progressed: boolean; flowChecked: boolean } => {
    if (!propagates) return { ok: true, progressed: false, flowChecked: false };
    let progressed = false;
    const force = (g: number, outcome: Outcome) => {
      play(g, outcome);
      forced.push(g);
      progressed = true;
    };
    // Plays every open game of the marked clubs as a win (or a loss) for them; false if two marked clubs meet.
    const forceAll = (win: boolean): boolean => {
      for (const i of rivals) {
        if (!forcedClub[i]) continue;
        for (const g of idx.teamGames[i]!) {
          if (s.result[g] !== UNPLAYED) continue;
          if (forcedClub[idx.home[g] === i ? idx.away[g]! : idx.home[g]!]) return false;
          force(g, (idx.home[g] === i) === win ? HOME_WIN : AWAY_WIN);
        }
      }
      return true;
    };

    if (make && target !== 'playoffs') {
      const pr = buildProblem(idx, s, rules, team, target, question, false, 'search', ties);
      const flowTight = stayBelowTight(pr);
      if (!flowTight) return { ok: false, progressed, flowChecked: true };
      tight.fill(0);
      for (const i of rivals) {
        if (roomOf(i) < 0) return { ok: false, progressed, flowChecked: true };
        if (roomOf(i) === 0 && left[i]! > 0) tight[i] = 1;
      }
      pr.teams.forEach((c, k) => {
        if (flowTight[k]) tight[c] = 1;
      });
      for (const i of rivals) {
        if (!tight[i] || left[i] === 0) continue;
        let inside = -1;
        let insideOpen = 0;
        for (const g of idx.teamGames[i]!) {
          if (s.result[g] !== UNPLAYED) continue;
          if (!tight[idx.home[g] === i ? idx.away[g]! : idx.home[g]!]) {
            force(g, idx.home[g] === i ? AWAY_WIN : HOME_WIN);
          } else {
            insideOpen++;
            inside = g;
          }
        }
        if (insideOpen !== 1) continue;
        const room = roomOf(i);
        if (room < 0 || room > 2) return { ok: false, progressed, flowChecked: true };
        force(inside, room === 1 ? TIE : (room === 2) === (idx.home[inside] === i) ? HOME_WIN : AWAY_WIN);
      }
      return { ok: true, progressed, flowChecked: true };
    }

    forcedClub.fill(0);
    perDivision.fill(0);
    const wildCards = rules.format.wildCards;
    if (make) {
      let ahead = 0;
      let ownAhead = 0;
      for (const i of rivals) {
        if (roomOf(i) >= 0) continue;
        ahead++;
        perDivision[idx.divOf[i]!]!++;
        if (idx.divOf[i] === ownDivision) ownAhead++;
      }
      let aheadAsWildCards = ahead;
      for (const k of perDivision) if (k > 0) aheadAsWildCards--;
      if (ownAhead > 0 && aheadAsWildCards >= wildCards) return { ok: false, progressed, flowChecked: false };
      if (ownAhead === 0 || aheadAsWildCards < wildCards - 1) return { ok: true, progressed, flowChecked: false };
      for (const i of rivals) if (perDivision[idx.divOf[i]!]! > 0 && roomOf(i) === 0 && left[i]! > 0) forcedClub[i] = 1;
      return { ok: forceAll(false), progressed, flowChecked: false };
    }

    // Miss: the clubs that can still get ahead, and whether they can make the team miss.
    const canCount = (i: number) => s.pctNum(i) + 2 * left[i]! >= fewestToCount(i);
    let total = 0;
    let own = 0;
    for (const i of rivals) {
      if (!canCount(i)) continue;
      total++;
      perDivision[idx.divOf[i]!]!++;
      if (idx.divOf[i] === ownDivision) own++;
    }
    let asWildCards = total;
    for (const k of perDivision) if (k > 0) asWildCards--;
    const misses = (count: number, inDivision: number, wild: number) =>
      target === 'division' ? inDivision > 0 : target === 'top_seed' ? count > 0 : inDivision > 0 && wild >= wildCards;
    if (!misses(total, own, asWildCards)) return { ok: false, progressed, flowChecked: false };
    for (const i of rivals) {
      if (!canCount(i) || left[i] === 0 || s.pctNum(i) + 2 * left[i]! !== fewestToCount(i)) continue;
      const d = idx.divOf[i]!;
      if (!misses(total - 1, own - (d === ownDivision ? 1 : 0), asWildCards - (perDivision[d]! > 1 ? 1 : 0))) forcedClub[i] = 1;
    }
    return { ok: forceAll(true), progressed, flowChecked: false };
  };

  let nodes = 0;
  let leaves = 0;
  let needs = 0;
  const conditionsSettled = { impossible: 0, realized: 0 };
  const useConditions = opts.conditions !== false;
  // How many open games strength of victory or schedule may have the search branch on along one path; beyond
  // that, an undecided one is the search's choice. Each level can triple the work.
  const refineDepth = opts.refineDepth ?? 3;
  let refined = 0;
  // A restart's node limit (below): past it the attempt gives up and the next begins.
  const RESTART = Symbol('restart');
  let attemptLimit = Infinity;
  const check = () => {
    if (++nodes > maxNodes || ((nodes & 63) === 0 && performance.now() > deadline)) throw TIMEOUT;
    if (nodes > attemptLimit) throw RESTART;
  };

  // Ties last: they rarely produce a witness the other two results don't.
  const HOME_FIRST: readonly Outcome[] = [HOME_WIN, AWAY_WIN, TIE];
  const AWAY_FIRST: readonly Outcome[] = [AWAY_WIN, HOME_WIN, TIE];
  const TIE_HOME_FIRST: readonly Outcome[] = [TIE, HOME_WIN, AWAY_WIN];
  const TIE_AWAY_FIRST: readonly Outcome[] = [TIE, AWAY_WIN, HOME_WIN];

  // A restart's perturbed order (D67): noise added to each club's and game's branching score, clubs whose first
  // result is flipped, and whether games between two level clubs try a tie first. All zero in the search's own order.
  const clubNoise = new Int32Array(n);
  const gameNoise = new Int32Array(idx.gameIds.length);
  const flipped = new Uint8Array(n);
  let tiesFirst = false;
  // Deterministic per question (mulberry32), so a node budget gives the same answer on any machine.
  let seed = (Math.imul(team + 1, 2654435761) ^ Math.imul(open + 1, 2246822519) ^ (make ? 0x9e3779b9 : 0x85ebca6b)) >>> 0;
  const random = () => {
    seed = (seed + 0x6d2b79f5) >>> 0;
    let z = seed;
    z = Math.imul(z ^ (z >>> 15), z | 1);
    z ^= z + Math.imul(z ^ (z >>> 7), z | 61);
    return ((z ^ (z >>> 14)) >>> 0) / 4294967296;
  };
  const perturb = (attempt: number) => {
    for (let i = 0; i < n; i++) {
      clubNoise[i] = Math.floor((random() - 0.5) * 4000);
      flipped[i] = random() < 0.45 ? 1 : 0;
    }
    for (let g = 0; g < gameNoise.length; g++) gameNoise[g] = Math.floor((random() - 0.5) * 200);
    tiesFirst = attempt % 4 === 3;
  };
  const ownOrder = () => {
    clubNoise.fill(0);
    gameNoise.fill(0);
    flipped.fill(0);
    tiesFirst = false;
  };

  // The next game to branch on: games of clubs that can still finish level with the team, two such clubs first, then
  // the clubs with the fewest games left (on hard 2020–2023 proofs this took ~10% fewer nodes than the alternatives).
  // Before those, games of clubs whose tie with the team isn't settled yet but could be (`blocking`, from the last
  // `settleTies`): deciding them first settles ties that prune whole subtrees. Without it, the 2026 Cardinals' week 12
  // eliminations playoffstatus.com lists (D64) ran past 60 s; with it, they take 0.1 s.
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
    // Any open game of a level club is picked before judging, whatever a restart's noise does to its score.
    let best = -1;
    let bestScore = -Infinity;
    for (let i = 0; i < s.n; i++) {
      if (!weight[i]) continue;
      for (const g of idx.teamGames[i]!) {
        if (s.result[g] !== UNPLAYED) continue;
        const h = idx.home[g]!;
        const a = idx.away[g]!;
        const score =
          (blocking[h]! + blocking[a]!) * 4096 + (weight[h]! + weight[a]!) * 64 - left[h]! - left[a]! + clubNoise[h]! + clubNoise[a]! + gameNoise[g]!;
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
  // A restart flips the choice for some clubs, and may try a tie first between two level clubs.
  const firstTry = (g: number): readonly Outcome[] => {
    const h = idx.home[g]!;
    const a = idx.away[g]!;
    let homeFirst: boolean;
    if (weight[h] && weight[a]) {
      const ph = s.pctNum(h) * games(a);
      const pa = s.pctNum(a) * games(h);
      homeFirst = (concentrate ? ph >= pa : ph <= pa) !== !!(flipped[h]! ^ flipped[a]!);
      if (tiesFirst) return homeFirst ? TIE_HOME_FIRST : TIE_AWAY_FIRST;
    } else if (!weight[h] && !weight[a]) {
      homeFirst = true;
    } else {
      homeFirst = (!!weight[h] !== make) !== !!flipped[weight[h] ? h : a];
    }
    return homeFirst ? HOME_FIRST : AWAY_FIRST;
  };
  // For a game of a club blocking a settlement, the results that settle the fewest ties against a witness first (in a
  // make search, clubs settled ahead of the team; in a miss search, behind it), keeping `firstTry`'s order otherwise.
  // A witness often needs the one result that keeps a tie open, and the other results' subtrees can take minutes to
  // rule out: in the 2026 Cardinals' week 12, the Packers beating the Bears again, so that the Packers lead the North's
  // level clubs.
  const tryOrder = (g: number): readonly Outcome[] => {
    const base = firstTry(g);
    if (!blocking[idx.home[g]!] && !blocking[idx.away[g]!]) return base;
    const against = make ? 1 : -1;
    const settledAgainst = base.map((outcome) => {
      play(g, outcome);
      settleTies();
      let k = 0;
      for (let i = 0; i < n; i++) if (levelSettled[i] === against) k++;
      undo(g);
      return k;
    });
    settleTies();
    return base.map((outcome, k) => ({ outcome, cost: settledAgainst[k]! })).sort((x, y) => x.cost - y.cost).map((x) => x.outcome);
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
    const forced: number[] = [];
    try {
      let ties = settleTies();
      let flowChecked = false;
      for (;;) {
        const r = propagate(forced, ties);
        if (!r.ok) return false;
        flowChecked = r.flowChecked;
        if (!r.progressed) break;
        ties = settleTies();
      }
      if (!flowChecked && branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'search', ties), deadline).found === false) return false;
      if (branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'other'), deadline).found === true) {
        if (opts.witness) name();
        return true;
      }
      const g = pick();
      if (g < 0) return judge();
      // A rival with one point of room can't win (D72).
      const order = make && target !== 'playoffs' && propagates ? tryOrder(g).filter((o) => !(o === HOME_WIN && roomOf(idx.home[g]!) === 1) && !(o === AWAY_WIN && roomOf(idx.away[g]!) === 1)) : tryOrder(g);
      return branch(g, order);
    } finally {
      for (let k = forced.length - 1; k >= 0; k--) undo(forced[k]!);
    }
  };

  // Plays each result of game g in turn and continues with `next` (the search, or judging the completion again).
  const branch = (g: number, outcomes: readonly Outcome[] = HOME_FIRST, next: () => boolean = search): boolean => {
    for (const outcome of outcomes) {
      play(g, outcome);
      let hit: boolean;
      try {
        hit = next();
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
  // a choice may not be real. Each pick is a set of linear conditions on the open games (D71): if no results meet
  // all of a way's conditions, with an exact proof, that way can't happen; if results are found that meet them, the
  // procedure runs again with those results played, and a witness without any choice left is real. Otherwise the
  // search branches on the open games that decide it (up to `refineDepth` deep; past that the witness stands, and
  // the claim waits). Those games are of clubs that can't be level, so their results change no bound: each branch
  // judges the completion again rather than searching.
  const judge = (): boolean => {
    leaves++;
    const tNum = s.pctNum(team);
    const tDen = s.pctDen(team);
    // A club's final percentage lies between losing and winning all its open games; ties among clubs that can't
    // finish level with the team (all surely above it, or all surely below) don't change its outcome.
    const settled = (c: number) => (s.pctNum(c) + 2 * left[c]!) * tDen < tNum * 2 * games(c) || s.pctNum(c) * tDen > tNum * 2 * games(c);
    let asked: readonly number[] = [];
    let askedStep: OpenStep | undefined;
    const projection: Projection = {
      open: open > 0,
      irrelevant: (clubs) => clubs.every(settled),
      refine: (games, step) => {
        asked = games;
        askedStep = step;
        return false;
      },
    };
    // The team last when looking for a miss, first when looking for a make; the reverse when every way must hold.
    const orderOf = (clubs: readonly number[]) => {
      const ordered = [...clubs].sort((x, y) => (x === team ? 1 : 0) - (y === team ? 1 : 0));
      if (make !== !!opts.allTies) ordered.reverse();
      return ordered;
    };

    // Plays results meeting a hit's conditions and runs the procedure again with the same picks, up to 4 times while
    // it still picks on open games (a later step can ask for others). True when a pick-free hit turns up: a witness.
    const realize = (first: Map<number, Outcome>, picks: readonly number[]): { found: boolean; lean?: Map<number, number> } => {
      const played: number[] = [];
      try {
        let results = first;
        for (let round = 1; ; round++) {
          for (const [g, outcome] of results) {
            if (s.result[g] !== UNPLAYED) continue;
            play(g, outcome);
            played.push(g);
          }
          let depth = 0;
          const next: LinearCondition[] = [];
          let picked = false;
          const resolver: TieResolver = {
            decide(clubs, reason) {
              const ordered = orderOf(clubs);
              const winner = ordered[picks[depth] !== undefined && picks[depth]! < ordered.length ? picks[depth]! : 0]!;
              depth++;
              if (reason === 'open_games') {
                picked = true;
                next.push(...(askedStep?.conditionsFor(winner) ?? []));
              }
              return winner;
            },
          };
          let hit: boolean;
          try {
            hit = teamReaches(s, rules, resolver, team, target, projection) === make;
          } catch (e) {
            if (e instanceof NeedGames) return { found: false };
            throw e;
          }
          if (!picked) {
            if (hit) capture();
            return { found: hit };
          }
          if (next.length === 0 || round === 4) return { found: false };
          const answer = meetConditions(next);
          if (answer.feasible === false) return { found: false };
          if (answer.feasible === null) return { found: false, lean: answer.lean };
          results = answer.results;
        }
      } finally {
        for (const g of played.reverse()) undo(g);
      }
    };

    const choices: { pick: number; arity: number }[] = [];
    let need: readonly number[] | null = null;
    let lean: Map<number, number> | undefined;
    for (;;) {
      check();
      let depth = 0;
      let openChoice: readonly number[] | null = null;
      const conditions: LinearCondition[] = [];
      const resolver: TieResolver = {
        decide(clubs, reason) {
          const ordered = orderOf(clubs);
          if (depth === choices.length) choices.push({ pick: 0, arity: ordered.length });
          const winner = ordered[choices[depth++]!.pick]!;
          if (reason === 'open_games') {
            openChoice ??= asked;
            conditions.push(...(askedStep?.conditionsFor(winner) ?? []));
          }
          return winner;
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
      // Whether no results of the open games could make this way's picks, proved exactly.
      const impossible = () => {
        if (!useConditions || openChoice === null || pending !== null || meetConditions(conditions).feasible !== false) return false;
        conditionsSettled.impossible++;
        return true;
      };
      if (!opts.allTies) {
        if (hit && openChoice === null) {
          capture();
          return true;
        }
        if (hit && useConditions) {
          const answer = meetConditions(conditions);
          if (answer.feasible === false) {
            conditionsSettled.impossible++;
          } else {
            const tried = answer.feasible ? realize(answer.results, choices.slice(0, depth).map((c) => c.pick)) : { found: false, lean: answer.lean };
            if (tried.found) {
              conditionsSettled.realized++;
              return true;
            }
            lean ??= tried.lean;
            need ??= openChoice;
          }
        } else {
          need ??= hit ? openChoice : pending;
        }
      } else if (!hit && !impossible()) {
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
      const g = need.find((x) => s.result[x] === UNPLAYED)!;
      return branch(g, (lean?.get(g) ?? 0) < -0.1 ? AWAY_FIRST : HOME_FIRST, judge);
    } finally {
      refined--;
    }
  };

  // Restarts (D67). A fixed branching order can spend minutes in a subtree without a witness that another order
  // leaves at once. So the search runs 200 nodes in its own order, then up to 16 attempts in perturbed orders with
  // node limits in the Luby pattern (4,000 nodes in all, a third of a node budget at most), then in its own order to
  // the end. An attempt that ends within its limit is the answer, witness or proof: every order tries every result of
  // every game it branches on. Tiny node budgets skip the restarts.
  const LUBY = [100, 100, 200, 100, 100, 200, 400, 100, 100, 200, 100, 100, 200, 400, 800, 800];
  const attempt = (limit: number): boolean | undefined => {
    attemptLimit = limit;
    try {
      return search();
    } catch (e) {
      if (e === RESTART) return undefined;
      throw e;
    }
  };
  // The integer program (D73; for the clinch question D78): no solution proves the team out (or in); a solution is a
  // candidate, judged by the search with the open games it sets (a short one, without the solver), and a witness only
  // if that finds one.
  let solverAnswer: 'infeasible' | 'candidate' | undefined;
  const solve = (): boolean | undefined => {
    if (!opts.solver || opts.allTies) return undefined;
    if (make ? target !== 'top_seed' && target !== 'playoffs' : opts.winsOut) return undefined;
    // For an elimination, the program without D79's rows first (smaller and faster), and with them only when its
    // candidate fails.
    for (const full of make ? [false, true] : [true]) {
      const seconds = Math.min(2, (deadline - performance.now()) / 1000);
      if (seconds < 0.05) return undefined;
      const model = make ? eliminationModel(idx, s, rules, team, target, full) : clinchModel(idx, s, rules, team, target);
      if (!model) return undefined;
      if (model.kind === 'impossible') return false;
      const answer = solveModel(opts.solver, model, seconds);
      if (answer === 'infeasible') {
        solverAnswer = 'infeasible';
        return false;
      }
      if (!answer) return undefined;
      const candidate = new SeasonState(idx);
      candidate.copyFrom(s);
      model.games.forEach((g, k) => candidate.apply(g, answer[k]!));
      const judged = exactSearch(idx, candidate, rules, team, target, question, {
        deadline: Math.min(deadline, performance.now() + 1000),
        witness: true,
        ...(opts.refineDepth !== undefined ? { refineDepth: opts.refineDepth } : {}),
      });
      nodes += judged.nodes;
      if (judged.found !== true || judged.unverified) continue;
      if (opts.witness) witness = judged.witness;
      solverAnswer = 'candidate';
      return true;
    }
    return undefined;
  };
  try {
    let found: boolean | undefined = opts.solverFirst ? solve() : undefined;
    if (found === undefined && maxNodes > 1000) {
      found = attempt(200);
      const restartNodes = Math.min(4000, Math.floor(maxNodes / 3));
      for (let k = 0; found === undefined && k < LUBY.length && nodes < restartNodes; k++) {
        perturb(k);
        found = attempt(Math.min(nodes + LUBY[k]!, restartNodes));
      }
      ownOrder();
    }
    if (found === undefined && !opts.solverFirst) found = solve();
    found ??= attempt(Infinity)!;
    return {
      found,
      nodes,
      leaves,
      needs,
      conditions: conditionsSettled,
      ...(found ? { witness, unverified } : {}),
      ...(solverAnswer !== undefined && found === (solverAnswer === 'candidate') ? { solver: solverAnswer } : {}),
    };
  } catch (e) {
    if (e === TIMEOUT) return { found: null, nodes, leaves, needs, conditions: conditionsSettled };
    throw e;
  }
}
