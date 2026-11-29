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
//
// When neither that search (with restarts) nor the integer program settles a question, a second search takes turns
// with it (D80, Gemini's round 5): status first. It branches on each rival's place against the team when the season
// ends (above, level or below) before games, and a max flow over the open games checks that some completion gives
// every club its place. A club above or below the team can't change the team's outcome by its exact record, so only
// the level clubs' games need deciding, and only those the tiebreakers they reach ask for.

import { NeedConf, NeedGames, type LinearCondition, type OpenStep, type Projection, type TieResolver } from '../core/context';
import { LazyOrder } from '../core/procedure';
import type { RulesModule } from '../core/rules';
import { SeasonState, type SeasonIndex } from '../core/season';
import { seedingContext } from '../core/seeding';
import { AWAY_WIN, HOME_WIN, TIE, UNPLAYED, type Outcome } from '../types';
import { meetConditions } from './linear';
import { clinchModel, eliminationModel, solveModel, solveTernary, type IntegerSolver } from './milp';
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
  const side = projection?.side ? (c: number) => projection.side!(c) : undefined;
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
    return new LazyOrder(winners, s, side).ensure(1, rules.wildCard, ctx)[0] === team;
  }
  ctx.label = `${conf} wild card`;
  ctx.kind = 'wild_card';
  const rest = idx.confTeams[c]!.filter((t) => !winners.includes(t));
  return new LazyOrder(rest, s, side).ensure(rules.format.wildCards, rules.wildCard, ctx).includes(team);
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
  /** The answer came from the status-first search (D80). */
  byFallback?: boolean;
}

const TIMEOUT = Symbol('timeout');
/** Seconds the leaf integer program (D82) may take for one way's conditions; they take 5 to 10 ms when it's needed. */
const LEAF_SECONDS = 1;
/** The most clubs of one division level with the team that ties are settled among (sets grow as 2^n). */
const MAX_SETTLED_LEVEL = 8;
/** A rival's places against the team in the status-first search, as bits of a mask: above, level, below. */
const ST_A = 1;
const ST_L = 2;
const ST_B = 4;
/**
 * Completions a status-first leaf tries, each from a shuffled max flow, while strength of victory or schedule still
 * rests on open games, before it branches on them.
 */
const CONCRETE_TRIES = 12;
/** Rounds of multiplier updates when combining a pick's strength comparisons into one bound over the flow. */
const REALISE_ROUNDS = 24;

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
 * @param opts.strengthOfVictory  For an elimination, ask the programs with strength of victory (D84) as a deep search
 *                       does, at any refine depth: a list's first search on a cube (D85).
 * @param opts.fallback  Take turns with the status-first search when the restarts and the solver leave the question
 *                       open (default true; D80).
 * @param opts.fallbackFirst  Run only the status-first search, for tests of it.
 * @param opts.fallbackConditional  With `fallbackFirst`: let its tie settling assume a club level with the team took
 *                       exactly the points that put it there (default true; the turns use both).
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
    strengthOfVictory?: boolean;
    fallback?: boolean;
    fallbackFirst?: boolean;
    fallbackConditional?: boolean;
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
  const isRival = new Uint8Array(n);
  for (const i of rivals) isRival[i] = 1;
  // While the status-first search runs (D80), tie settling reads its state: the places each rival may still take
  // (`statusAllowed`), the conference points a level club is fixed to finish with (`statusConf`, -1 if not), and the
  // points each club that can be level must still take to finish exactly level (`toLevel`, -1 if it can't be). A
  // tie with the team holds only clubs level with it, so with `statusConditional` a club's points in some of its open
  // games lie between what the rest of its games can't make up and all of them (`partLo`, `partHi`).
  let statusActive = false;
  let statusConditional = true;
  let statusAllowed: Uint8Array | null = null;
  let statusConf: Int32Array | null = null;
  let toLevel: Int32Array | null = null;
  const partLo = (c: number, openIn: number) =>
    statusActive && statusConditional && toLevel![c]! >= 0 ? Math.max(0, toLevel![c]! - 2 * (left[c]! - openIn)) : 0;
  const partHi = (c: number, openIn: number) =>
    statusActive && statusConditional && toLevel![c]! >= 0 ? Math.min(2 * openIn, toLevel![c]!) : 2 * openIn;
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
    return [num + partLo(c, open), num + partHi(c, open), den + 2 * open];
  };
  const divisionRange = (c: number): [number, number, number] => {
    let open = 0;
    for (const g of idx.teamGames[c]!) if (s.result[g] === UNPLAYED && idx.divisionGame[g]) open++;
    const num = 2 * s.dw[c]! + s.dt[c]!;
    return [num + partLo(c, open), num + partHi(c, open), 2 * (s.dw[c]! + s.dl[c]! + s.dt[c]! + open)];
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
      return [num + partLo(c, open), num + partHi(c, open), den];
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
    // A conference total the status-first search fixed holds only while the club's place is exactly level (the flow
    // enforces it then), which is the only place `splitConf` fixes one for.
    if (statusActive && c !== team && statusConf![c]! >= 0 && statusAllowed![c] === ST_L && toLevel![c]! >= 0) {
      return [statusConf![c]!, statusConf![c]!, 2 * all];
    }
    return [num + partLo(c, open), num + partHi(c, open), 2 * all];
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
      if (statusActive && isRival[i] && (statusAllowed![i]! & ST_L) === 0) return false;
      const lo = s.pctNum(i);
      return lo * tG <= tNum * games(i) && (lo + 2 * left[i]!) * tG >= tNum * games(i);
    };
    levelSettled.fill(0);
    blocking.fill(0);
    if (statusActive) {
      toLevel!.fill(-1);
      for (const i of rivals) {
        const lv = tNum * games(i);
        if (canBeLevel(i) && lv % tG === 0) toLevel![i] = lv / tG - s.pctNum(i);
      }
    }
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
      const canBeAhead = (i: number) =>
        ((!statusActive || (statusAllowed![i]! & ST_A) !== 0) && (s.pctNum(i) + 2 * left[i]!) * tG > tNum * games(i)) ||
        (canBeLevel(i) && levelSettled[i] !== -1);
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
          const [cLo, cHi, cDen] = conferenceRange(z);
          return cLo * teamConf.den <= teamConf.num * cDen && cHi * teamConf.den >= teamConf.num * cDen;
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
        const [cLo, cHi, cDen] = conferenceRange(x);
        const teamWon = s.h2hW[team * n + x]!;
        const xWon = s.h2hW[x * n + team]!;
        const tied = s.h2hT[team * n + x]!;
        const [worst, best] = [cLo * teamConf.den, cHi * teamConf.den];
        const teamPct = teamConf.num * cDen;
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
  // A way through open strength-of-victory/schedule steps is a chain of exact outcomes (D82): whole-number conditions
  // on the open games, some of them equalities. When the multiplier bound can't decide them (feasible in fractions,
  // perhaps not in whole numbers), a small integer program at the leaf does: only for the questions whose solver
  // answers are marked and re-proved (not `allTies`, nor `winsOut`, whose destiny answers carry no mark), and its
  // "no solution" marks the answer as the solver's.
  const leafSolver = !opts.allTies && !opts.winsOut ? opts.solver : undefined;
  let leafBySolver = false; // some way was ruled out by the solver alone
  // Results of the open games meeting every condition, by the integer program.
  const solveConditions = (conditions: readonly LinearCondition[]): 'infeasible' | Map<number, Outcome> | null => {
    const column = new Map<number, number>();
    const games: number[] = [];
    const rows = conditions.map((c) => {
      const coef = new Map<number, number>();
      c.games.forEach((g, t) => {
        if (!column.has(g)) {
          column.set(g, games.length);
          games.push(g);
        }
        const v = column.get(g)!;
        coef.set(v, (coef.get(v) ?? 0) + c.coef[t]!);
      });
      return { coef, min: c.rhs };
    });
    if (games.length === 0) return null;
    const x = solveTernary(leafSolver!, games.length, rows, Math.min(LEAF_SECONDS, Math.max(0.02, (deadline - performance.now()) / 1000)));
    if (x === null || x === 'infeasible') return x;
    return new Map(games.map((g, v): [number, Outcome] => [g, x[v] === 2 ? HOME_WIN : x[v] === 0 ? AWAY_WIN : TIE]));
  };
  // The outcome set a run takes at an open step (`Projection.chooseSet`), set by each caller for its runs.
  let chooseSetImpl: (sets: number[][], clubs: readonly number[]) => number = () => 0;
  // For the division and the top seed, the team is in at most the ties that decide them (its division's title, then
  // the seeding of division winners), each picking one club: an outcome that leaves it out of one settles the run.
  const TEAM_OUT = Symbol('team out');
  const teamOutEnds = target !== 'playoffs';
  // The order a run tries a step's outcome sets in: where the team is first, the team alone, then sets with it.
  const setOrder = (sets: number[][]): number[] => {
    const teamFirst = make !== !!opts.allTies;
    const score = (set: number[]) => (set.includes(team) ? (set.length === 1 ? 2 : 1) : 0);
    return sets.map((_, k) => k).sort((x, y) => (teamFirst ? score(sets[y]!) - score(sets[x]!) : score(sets[x]!) - score(sets[y]!)) || x - y);
  };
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
      chooseSet: (sets, clubs) => chooseSetImpl(sets, clubs),
      relations: new Map<string, number>(),
      cache: new Map<string, unknown>(),
    };
    // Plays results meeting a hit's conditions and runs the procedure every way again, up to 4 times while the only
    // hits still choose at open steps (a later step can ask for other games). True when a hit without such a choice
    // turns up: a witness.
    const realizeAll = (first: Map<number, Outcome>): { found: boolean; lean?: Map<number, number> } => {
      const played: number[] = [];
      try {
        let results = first;
        for (let round = 1; ; round++) {
          for (const [g, outcome] of results) {
            if (s.result[g] !== UNPLAYED) continue;
            play(g, outcome);
            played.push(g);
          }
          projection.cache?.clear();
          const ch: { pick: number; arity: number }[] = [];
          let next: LinearCondition[] | null = null;
          for (;;) {
            check();
            let d = 0;
            let picked = false;
            const conds: LinearCondition[] = [];
            const resolver: TieResolver = {
              decide(clubs) {
                const ordered = orderOf(clubs);
                if (d === ch.length) ch.push({ pick: 0, arity: ordered.length });
                return ordered[ch[d++]!.pick]!;
              },
            };
            chooseSetImpl = (sets, clubs) => {
              const order = setOrder(sets);
              if (d === ch.length) ch.push({ pick: 0, arity: sets.length });
              const index = order[ch[d++]!.pick]!;
              picked = true;
              conds.push(...(askedStep?.conditionsForSet?.(index) ?? []));
              if (teamOutEnds && clubs.includes(team) && !sets[index]!.includes(team)) throw TEAM_OUT;
              return index;
            };
            let hit = false;
            try {
              projection.relations?.clear();
              hit = teamReaches(s, rules, resolver, team, target, projection) === make;
            } catch (e) {
              if (e === TEAM_OUT) hit = !make;
              else if (!(e instanceof NeedGames)) throw e;
            }
            if (hit && !picked) {
              capture();
              return { found: true };
            }
            if (hit && next === null) next = conds;
            ch.length = d;
            while (ch.length > 0 && ch.at(-1)!.pick === ch.at(-1)!.arity - 1) ch.pop();
            if (ch.length === 0) break;
            ch.at(-1)!.pick++;
          }
          if (next === null || next.length === 0 || round === 4) return { found: false };
          const answer = meetConditions(next);
          if (answer.feasible === false) return { found: false };
          if (answer.feasible === null) return { found: false, lean: answer.lean };
          results = answer.results;
        }
      } finally {
        for (const g of played.reverse()) undo(g);
        projection.cache?.clear();
      }
    };
    // The team last when looking for a miss, first when looking for a make; the reverse when every way must hold.
    const orderOf = (clubs: readonly number[]) => {
      const ordered = [...clubs].sort((x, y) => (x === team ? 1 : 0) - (y === team ? 1 : 0));
      if (make !== !!opts.allTies) ordered.reverse();
      return ordered;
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
      chooseSetImpl = (sets, clubs) => {
        const order = setOrder(sets);
        if (depth === choices.length) choices.push({ pick: 0, arity: order.length });
        const index = order[choices[depth++]!.pick]!;
        openChoice ??= asked;
        conditions.push(...(askedStep?.conditionsForSet?.(index) ?? []));
        if (teamOutEnds && clubs.includes(team) && !sets[index]!.includes(team)) throw TEAM_OUT;
        return index;
      };
      let hit = false;
      let pending: readonly number[] | null = null;
      try {
        projection.relations?.clear();
        hit = teamReaches(s, rules, resolver, team, target, projection) === make;
      } catch (e) {
        if (e === TEAM_OUT) hit = !make;
        // A tied club with games still open: can't happen when every club that can be level is decided.
        else if (!(e instanceof NeedGames)) throw e;
        else pending = e.games;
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
          const byProgram = answer.feasible === null && leafSolver ? solveConditions(conditions) : null;
          if (answer.feasible === false) {
            conditionsSettled.impossible++;
          } else if (byProgram === 'infeasible') {
            conditionsSettled.impossible++;
            leafBySolver = true;
          } else if (byProgram !== null && realizeAll(byProgram).found) {
            conditionsSettled.realized++;
            return true;
          } else {
            const tried = answer.feasible ? realizeAll(answer.results) : { found: false, lean: answer.lean };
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
  // For an elimination, a deep search (`refineDepth` over 3), a list's first search on a cube (D85) or one asking the
  // program first also has the programs with strength of victory (D84): asked once, after the first round of turns
  // below (the status-first search settles most combinations that reach it sooner), or straight after the others when
  // the program goes first.
  const sovTiers = make && (refineDepth > 3 || !!opts.strengthOfVictory || !!opts.solverFirst);
  let sovAsked = false;
  const solve = (phase: 'all' | 'base' | 'sov' = 'all'): boolean | undefined => {
    if (phase !== 'base') sovAsked = true;
    if (!opts.solver || opts.allTies) return undefined;
    if (make ? target !== 'top_seed' && target !== 'playoffs' : opts.winsOut) return undefined;
    // For an elimination, the program without most of D79's rows first (smaller and faster), and with them only when
    // its candidate fails; then the two with strength of victory, in the same order. Each solve gets 2 s, or 45% of the
    // time left up to 5 s once that's more (D80: some proofs take HiGHS 3–4.5 s, and a combination retried with a longer
    // budget gets them); its check with presolve off keeps its share of that and may run on, up to 5 s, to 0.1 s before
    // the deadline (D83). When the larger program without them runs out of time, the ones with them are still asked.
    const programs = make
      ? [{ full: false, sov: false }, { full: true, sov: false }, ...(sovTiers ? [{ full: false, sov: true }, { full: true, sov: true }] : [])]
      : [{ full: true, sov: false }];
    const tiers = programs.filter((t) => phase === 'all' || t.sov === (phase === 'sov'));
    for (const { full, sov } of tiers) {
      const remaining = (deadline - performance.now()) / 1000;
      const seconds = Math.min(5, Math.max(2, remaining * 0.45), remaining);
      if (seconds < 0.05) return undefined;
      const model = make ? eliminationModel(idx, s, rules, team, target, full, sov) : clinchModel(idx, s, rules, team, target);
      if (!model) return undefined;
      if (model.kind === 'impossible') return false;
      const answer = solveModel(opts.solver, model, seconds, { seconds: 5, until: deadline - 100 });
      if (answer === 'infeasible') {
        solverAnswer = 'infeasible';
        return false;
      }
      if (!answer) {
        if (full && !sov && tiers.some((t) => t.sov)) continue;
        return undefined;
      }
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
  // The status-first search (D80). Each rival has a mask of the places it may still take against the team when the
  // season ends: above (at least `aboveMin` points), level (exactly `levelPts`, when its schedule allows a whole
  // number) or below (at most `belowMax`); the team's own games are already played. The search splits masks, a
  // division at a time, until every rival has one place, and only then judges with the procedure, grouping clubs by
  // place rather than by percentage: clubs above (or below) the team rank above (below) it however their records
  // compare, and their order among themselves doesn't change its outcome. A tiebreaker step that would read an open
  // game of the clubs it compares asks for it (`lazy`), and the search branches on it. Every node checks with a max
  // flow that some completion of the open games gives every club a place it may take; every split and branch covers
  // all of the node's completions, so finding no witness settles the question. Arithmetic in every proof is exact.
  // Its state is built the first time a question needs it.
  const canStatusFallback = opts.fallback !== false && games(team) > 0 && rivals.every((i) => games(i) > 0);
  let runStatusAttempt: ((limit: number, useConditional: boolean) => boolean | undefined) | null = null;
  const initStatusFallback = () => {
    const allowed = new Uint8Array(n);
    const allowedConf = new Int32Array(n).fill(-1);
    const toLv = new Int32Array(n).fill(-1);
    statusAllowed = allowed;
    statusConf = allowedConf;
    toLevel = toLv;

    const tPts = s.pctNum(team);
    const tGames = games(team);
    const levelPts = new Int32Array(n);
    const aboveMin = new Int32Array(n);
    const belowMax = new Int32Array(n);
    for (const i of rivals) {
      const lv = tPts * games(i);
      levelPts[i] = lv % tGames === 0 ? lv / tGames : -1;
      aboveMin[i] = Math.floor(lv / tGames) + 1;
      belowMax[i] = Math.ceil(lv / tGames) - 1;
    }

    // Drops the places a rival's points so far and games left rule out (false when one has none left), and sets the
    // points each club may still take: the span of its places (exact once it has one), anything for other clubs. A
    // level club whose conference points are fixed gets two nodes in the flow, its conference games and the rest,
    // each taking an exact number of points.
    const needLo = new Int32Array(2 * n);
    const needHi = new Int32Array(2 * n);
    const fSplit = new Uint8Array(n);
    const filter = (): boolean => {
      for (let i = 0; i < n; i++) {
        fSplit[i] = 0;
        needLo[n + i] = 0;
        needHi[n + i] = 0;
        if (!isRival[i]) {
          needLo[i] = 0;
          needHi[i] = 2 * left[i]!;
          continue;
        }
        const cur = s.pctNum(i);
        const hi = cur + 2 * left[i]!;
        let m = allowed[i]!;
        let lo2 = Infinity;
        let hi2 = -Infinity;
        if (m & ST_B) {
          if (cur <= belowMax[i]!) {
            lo2 = Math.min(lo2, cur);
            hi2 = Math.max(hi2, Math.min(hi, belowMax[i]!));
          } else {
            m &= ~ST_B;
          }
        }
        if (m & ST_L) {
          const lv = levelPts[i]!;
          if (lv >= cur && lv <= hi) {
            lo2 = Math.min(lo2, lv);
            hi2 = Math.max(hi2, lv);
          } else {
            m &= ~ST_L;
          }
        }
        if (m & ST_A) {
          if (hi >= aboveMin[i]!) {
            lo2 = Math.min(lo2, Math.max(cur, aboveMin[i]!));
            hi2 = Math.max(hi2, hi);
          } else {
            m &= ~ST_A;
          }
        }
        if (m === 0) return false;
        allowed[i] = m;
        needLo[i] = lo2 - cur;
        needHi[i] = hi2 - cur;
        if (m === ST_L && allowedConf[i]! >= 0) {
          const openConf = confGames(i).open;
          const inConf = allowedConf[i]! - (2 * s.cw[i]! + s.ct[i]!);
          const outside = lo2 - cur - inConf;
          if (inConf < 0 || inConf > 2 * openConf || outside < 0 || outside > 2 * (left[i]! - openConf)) return false;
          fSplit[i] = 1;
          needLo[i] = needHi[i] = inConf;
          needLo[n + i] = needHi[n + i] = outside;
        }
      }
      return true;
    };

    const G = idx.gameIds.length;
    const fOpen = new Int32Array(G);
    const fPlaced = new Int8Array(G);
    const fToHome = new Int8Array(G);
    const fHold = new Int32Array(2 * n);
    const fGames: number[][] = Array.from({ length: 2 * n }, () => []);
    const fFrom = new Int32Array(2 * n);
    const fPrev = new Int32Array(2 * n);
    const fQueue = new Int32Array(2 * n);
    const fHomeNode = new Int32Array(G);
    const fAwayNode = new Int32Array(G);
    let fCount = 0;
    const homeOf = (k: number) => fHomeNode[k]!;
    const awayOf = (k: number) => fAwayNode[k]!;

    // The flow: each open game hands out two points (a win both to one club, a tie one each), and each club node takes
    // between `needLo` and `needHi`. `fToHome[k]` is the points game k gives its home node so far, of `fPlaced[k]`.
    // `pull(c)` gives club c one more point by an augmenting path from a game with points left: along it each club
    // passes a point of one of its games on and takes one of the next. `place(k)` hands one more point of game k to
    // a node with room, the same way. With no such path, the clubs reached are full and hold only points of games
    // among themselves, so no completion fits: `feasible` answers exactly.
    const pull = (c: number): boolean => {
      fFrom.fill(-2);
      fFrom[c] = -1;
      let head = 0;
      let tail = 0;
      fQueue[tail++] = c;
      while (head < tail) {
        const x = fQueue[head++]!;
        for (const k of fGames[x]!) {
          if (fPlaced[k]! < 2) {
            fPlaced[k]!++;
            if (homeOf(k) === x) fToHome[k]!++;
            for (let z = x; fFrom[z] !== -1; z = fPrev[z]!) {
              const via = fFrom[z]!;
              fToHome[via]! += homeOf(via) === z ? -1 : 1;
            }
            fHold[c]!++;
            return true;
          }
          const y = homeOf(k) === x ? awayOf(k) : homeOf(k);
          if (fFrom[y] !== -2) continue;
          const held = homeOf(k) === y ? fToHome[k]! : fPlaced[k]! - fToHome[k]!;
          if (held === 0) continue;
          fFrom[y] = k;
          fPrev[y] = x;
          fQueue[tail++] = y;
        }
      }
      return false;
    };

    // A nonzero seed shuffles the order points are handed out in, for different completions at a leaf.
    let flowSeed = 0;
    const flowRnd = (): number => {
      flowSeed = (Math.imul(flowSeed, 1103515245) + 12345) >>> 0;
      return flowSeed / 4294967296;
    };
    const place = (k: number): boolean => {
      fFrom.fill(-2);
      let head = 0;
      let tail = 0;
      const swap = flowSeed !== 0 && flowRnd() < 0.5;
      const h = homeOf(k);
      const a = awayOf(k);
      const first = swap ? a : h;
      const second = swap ? h : a;
      fFrom[first] = -1;
      fQueue[tail++] = first;
      fFrom[second] = -1;
      fQueue[tail++] = second;
      while (head < tail) {
        const c = fQueue[head++]!;
        if (fHold[c]! < needHi[c]!) {
          fHold[c]!++;
          for (let d = c; ; ) {
            const via = fFrom[d]!;
            if (via === -1) {
              fPlaced[k]!++;
              if (d === h) fToHome[k]!++;
              return true;
            }
            fToHome[via]! += homeOf(via) === d ? 1 : -1;
            d = fPrev[d]!;
          }
        }
        for (const x of fGames[c]!) {
          if (x === k) continue;
          const held = homeOf(x) === c ? fToHome[x]! : fPlaced[x]! - fToHome[x]!;
          const other = homeOf(x) === c ? awayOf(x) : homeOf(x);
          if (held === 0 || fFrom[other] !== -2) continue;
          fFrom[other] = x;
          fPrev[other] = c;
          fQueue[tail++] = other;
        }
      }
      return false;
    };

    // Whether some completion of the open games gives every node its points (after `filter`): every node's least
    // first, then the rest of every game's points. Points only move along augmenting paths, so no node drops below its
    // least once it has it.
    const feasible = (): boolean => {
      fCount = 0;
      for (let i = 0; i < 2 * n; i++) {
        fGames[i]!.length = 0;
        fHold[i] = 0;
      }
      for (let g = 0; g < G; g++) {
        if (s.result[g] !== UNPLAYED) continue;
        fPlaced[fCount] = 0;
        fToHome[fCount] = 0;
        const outside = idx.conferenceGame[g] ? 0 : n;
        const h = idx.home[g]! + (fSplit[idx.home[g]!] ? outside : 0);
        const a = idx.away[g]! + (fSplit[idx.away[g]!] ? outside : 0);
        fHomeNode[fCount] = h;
        fAwayNode[fCount] = a;
        fGames[h]!.push(fCount);
        fGames[a]!.push(fCount);
        fOpen[fCount++] = g;
      }
      for (let c = 0; c < 2 * n; c++) while (fHold[c]! < needLo[c]!) if (!pull(c)) return false;
      if (flowSeed !== 0) {
        for (let round = 0; round < 2; round++) {
          const offset = Math.floor(flowRnd() * fCount);
          for (let j = 0; j < fCount; j++) {
            const k = (j + offset) % fCount;
            if (fPlaced[k]! < 2 && !place(k)) return false;
          }
        }
      }
      for (let k = 0; k < fCount; k++) while (fPlaced[k]! < 2) if (!place(k)) return false;
      return true;
    };

    // The most a weighted sum of the points clubs still take can be over every completion that fits the flow, exactly
    // (BigInt). The points vectors those completions give form a base polyhedron (the total is fixed), over which the
    // greedy order is optimal: nodes from the highest weight down, each taking all it can from nodes not yet fixed
    // (`take`, an augmenting path that leaves fixed nodes as they are and no node below its least).
    const fFixed = new Uint8Array(2 * n);
    const take = (y: number): boolean => {
      fFrom.fill(-2);
      fFrom[y] = -1;
      let head = 0;
      let tail = 0;
      fQueue[tail++] = y;
      while (head < tail) {
        const x = fQueue[head++]!;
        for (const k of fGames[x]!) {
          const z = homeOf(k) === x ? awayOf(k) : homeOf(k);
          if (fFrom[z] !== -2) continue;
          const held = homeOf(k) === z ? fToHome[k]! : fPlaced[k]! - fToHome[k]!;
          if (held === 0) continue;
          fFrom[z] = k;
          fPrev[z] = x;
          if (!fFixed[z] && fHold[z]! > needLo[z]!) {
            for (let c = z; fFrom[c] !== -1; c = fPrev[c]!) {
              const via = fFrom[c]!;
              fToHome[via]! += homeOf(via) === c ? -1 : 1;
            }
            fHold[z]!--;
            fHold[y]!++;
            return true;
          }
          fQueue[tail++] = z;
        }
      }
      return false;
    };
    const byWeight: number[] = [];
    const optimizeBigInt = (w: BigInt64Array): bigint => {
      byWeight.length = 0;
      for (let c = 0; c < 2 * n; c++) if (fGames[c]!.length > 0) byWeight.push(c);
      byWeight.sort((a, b) => {
        const wa = w[a % n]!;
        const wb = w[b % n]!;
        return wb > wa ? 1 : wb < wa ? -1 : 0;
      });
      fFixed.fill(0);
      let total = 0n;
      for (const y of byWeight) {
        fFixed[y] = 1;
        while (fHold[y]! < needHi[y]! && take(y)) {}
        total += w[y % n]! * BigInt(fHold[y]!);
      }
      return total;
    };
    const linearMaxBigInt = (w: BigInt64Array): bigint => {
      if (!filter() || !feasible()) throw new Error('the flow was lost at a leaf');
      return optimizeBigInt(w);
    };

    // The bound on places alone, as `goal` counts clubs (problem.ts): in a make search the clubs that count against the
    // team whatever place they take, in a miss search those that can; false when those settle it the other way.
    const wildCards = rules.format.wildCards;
    const statusPerDiv = new Int32Array(idx.divTeams.length);
    const countBound = (): boolean => {
      let rivalsCount = 0;
      let total = 0;
      statusPerDiv.fill(0);
      for (const i of rivals) {
        const m = allowed[i]!;
        const countsHere = make
          ? (m & ST_B) === 0 && ((m & ST_L) === 0 || levelSettled[i] === 1)
          : (m & ST_A) !== 0 || ((m & ST_L) !== 0 && levelSettled[i] !== -1);
        if (!countsHere) continue;
        total++;
        statusPerDiv[idx.divOf[i]!]!++;
        if (idx.divOf[i] === ownDivision) rivalsCount++;
      }
      let asWildCards = total;
      for (const k of statusPerDiv) if (k > 0) asWildCards--;
      if (make) {
        if (target === 'division') return rivalsCount === 0;
        if (target === 'top_seed') return total === 0;
        return rivalsCount === 0 || asWildCards <= wildCards - 1;
      }
      if (target === 'division') return rivalsCount > 0;
      if (target === 'top_seed') return total > 0;
      return rivalsCount > 0 && asWildCards >= wildCards;
    };

    const statusOf = (i: number): number => (isRival[i] ? allowed[i]! : 7);
    const ownRivals = idx.divTeams[ownDivision]!.filter((i) => i !== team);
    const ownSettles = target !== 'playoffs' || wildCard.pruneToDivisionLeaders;

    // Once every rival in the team's division has one place: the division order run for every way the unknowable steps
    // go (up to 200 ways), giving each rival +1 if it ranks ahead of the team in all of them, -1 if behind in all, else
    // 0; or the open game a step asks for. A level rival always ahead counts against the team, one always behind doesn't
    // (the division order decides any tie between them, for a playoff spot too when wild-card ties start with each
    // division's highest-ranked club).
    const ownDivisionOrder = (): Int8Array | number => {
      const projection: Projection = {
        open: open > 0,
        irrelevant: (clubs) => clubs.every((c) => c !== team && allowed[c] !== ST_L),
        refine: () => false,
        lazy: true,
        side: (c: number) => (!isRival[c] ? 0 : allowed[c] === ST_A ? 1 : allowed[c] === ST_B ? -1 : 0),
      };
      const size = idx.divTeams[ownDivision]!.length;
      const before = new Int8Array(n).fill(1);
      const after = new Int8Array(n).fill(1);
      const choices: { pick: number; arity: number }[] = [];
      for (let ways = 0; ; ways++) {
        if (ways === 200) return new Int8Array(n);
        let depth = 0;
        const resolver: TieResolver = {
          decide(clubs) {
            if (depth === choices.length) choices.push({ pick: 0, arity: clubs.length });
            return clubs[choices[depth++]!.pick]!;
          },
        };
        try {
          const order = seedingContext(s, rules, resolver, null, projection).ensureDivision(ownDivision, size, 'division_order');
          const at = order.indexOf(team);
          for (const i of ownRivals) {
            if (order.indexOf(i) < at) after[i] = 0;
            else before[i] = 0;
          }
        } catch (e) {
          if (!(e instanceof NeedGames)) throw e;
          const g = e.games.find((x) => s.result[x] === UNPLAYED);
          if (g !== undefined) return g;
          throw e;
        }
        choices.length = depth;
        while (choices.length > 0 && choices.at(-1)!.pick === choices.at(-1)!.arity - 1) choices.pop();
        if (choices.length === 0) break;
        choices.at(-1)!.pick++;
      }
      const out = new Int8Array(n);
      for (const i of ownRivals) out[i] = before[i] ? 1 : after[i] ? -1 : 0;
      return out;
    };

    // A make search for the division or the top seed: a rival above the team, or level and settled ahead of it, keeps
    // the team out, so each has a most it may finish with. One already there loses every open game (none if two such
    // meet: null, no witness), as `propagate` does for the classic search (D67).
    const forcesLossesStatus = make && target !== 'playoffs';
    const noRoom = new Uint8Array(n);
    const forceLossesStatus = (forced: number[]): boolean | null => {
      const tNum = s.pctNum(team);
      const tG = games(team);
      noRoom.fill(0);
      for (const i of rivals) {
        const limit = tNum * games(i);
        const most = levelSettled[i] === 1 || (allowed[i]! & ST_L) === 0 ? Math.ceil(limit / tG) - 1 : Math.floor(limit / tG);
        if (s.pctNum(i) > most) return null;
        if (s.pctNum(i) === most && left[i]! > 0) noRoom[i] = 1;
      }
      let progressed = false;
      for (const i of rivals) {
        if (!noRoom[i]) continue;
        for (const g of idx.teamGames[i]!) {
          if (s.result[g] !== UNPLAYED) continue;
          if (noRoom[idx.home[g] === i ? idx.away[g]! : idx.home[g]!]) return null;
          play(g, idx.home[g] === i ? AWAY_WIN : HOME_WIN);
          forced.push(g);
          progressed = true;
        }
      }
      return progressed;
    };

    // The next game of a level rival (of `only`, if given: one in its division or against another level club) to branch
    // on, by `pick`'s order.
    const pickStatus = (only = -1): number => {
      weight.fill(0);
      for (const i of rivals) {
        if (left[i]! > 0 && allowed[i] === ST_L && (only < 0 || i === only)) weight[i] = 1;
      }
      let best = -1;
      let bestScore = -Infinity;
      for (let i = 0; i < s.n; i++) {
        if (!weight[i]) continue;
        for (const g of idx.teamGames[i]!) {
          if (s.result[g] !== UNPLAYED) continue;
          const h = idx.home[g]!;
          const a = idx.away[g]!;
          if (only >= 0 && !idx.divisionGame[g] && allowed[h === i ? a : h] !== ST_L) continue;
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

    // The witness at a leaf: the games still open take the flow's results, which give every club its place.
    const captureFlow = () => {
      if (!opts.witness || witness) return;
      witness = Int8Array.from(s.result);
      if (open > 0) {
        if (!filter() || !feasible()) throw new Error('the flow was lost at a leaf');
        for (let k = 0; k < fCount; k++) witness[fOpen[k]!] = fToHome[k] === 2 ? HOME_WIN : fToHome[k] === 1 ? TIE : AWAY_WIN;
      }
      for (let g = 0; g < witness.length; g++) if (witness[g] === UNPLAYED) witness[g] = HOME_WIN;
    };

    // Divisions in the order their rivals' places are split: the team's, then by their best club's percentage so far.
    const divisionOrder: number[] = [...idx.divsOfConf[idx.confOf[team]!]!].sort((x, y) => {
      if (x === ownDivision || y === ownDivision) return x === ownDivision ? -1 : 1;
      const best = (d: number) => Math.max(...idx.divTeams[d]!.map((i) => (s.pctNum(i) * 1000) / Math.max(1, games(i))));
      return best(y) - best(x);
    });

    const orderOf = (clubs: readonly number[]) => {
      const ordered = [...clubs].sort((x, y) => (x === team ? 1 : 0) - (y === team ? 1 : 0));
      if (make !== !!opts.allTies) ordered.reverse();
      return ordered;
    };

    // `concrete`: the leaf being judged has every open game played (a completion from the flow).
    let searchDepth = 0;
    let concrete = false;
    let concreteTries = 0;

    // Level club x's conference record decides a tie while it has conference games open: each conference points total
    // its games allow, in turn (the flow then holds it to that total).
    const splitConf = (x: number): boolean => {
      const openConf = confGames(x).open;
      const needPts = levelPts[x]! - s.pctNum(x);
      const lo = Math.max(0, needPts - 2 * (left[x]! - openConf));
      const hi = Math.min(2 * openConf, needPts);
      const base = 2 * s.cw[x]! + s.ct[x]!;
      const savedA = Uint8Array.from(allowed);
      const savedC = Int32Array.from(allowedConf);
      try {
        for (let k = 0; k <= hi - lo; k++) {
          const v = make !== !!flipped[x] ? lo + k : hi - k;
          allowed.set(savedA);
          allowedConf.set(savedC);
          allowedConf[x] = base + v;
          if (searchStatus()) return true;
        }
        return false;
      } finally {
        allowed.set(savedA);
        allowedConf.set(savedC);
      }
    };

    const branchStatus = (g: number, outcomes: readonly Outcome[] = HOME_FIRST): boolean => {
      const savedA = Uint8Array.from(allowed);
      const savedC = Int32Array.from(allowedConf);
      for (const outcome of outcomes) {
        play(g, outcome);
        let hit: boolean;
        try {
          hit = searchStatus();
        } finally {
          undo(g);
          allowed.set(savedA);
          allowedConf.set(savedC);
        }
        if (hit) return true;
      }
      return false;
    };

    // Judges the leaf with every open game played as the flow (shuffled by `seedVal`, if not 0) has it.
    const tryConcrete = (seedVal: number): boolean => {
      flowSeed = seedVal;
      let ok: boolean;
      try {
        ok = filter() && feasible();
      } finally {
        flowSeed = 0;
      }
      if (!ok) throw new Error('the flow was lost at a leaf');
      const filled: [number, Outcome][] = [];
      for (let k = 0; k < fCount; k++) filled.push([fOpen[k]!, fToHome[k] === 2 ? HOME_WIN : fToHome[k] === 1 ? TIE : AWAY_WIN]);
      const savedA = Uint8Array.from(allowed);
      const savedC = Int32Array.from(allowedConf);
      for (const [g, o] of filled) play(g, o);
      concrete = true;
      try {
        return judgeStatus();
      } finally {
        concrete = false;
        for (const [g] of filled) undo(g);
        allowed.set(savedA);
        allowedConf.set(savedC);
      }
    };

    // A way the unknowable steps go that picked at strength of victory or schedule with games open (D71) asks that the
    // club it picked finish at least level with each other one there: `start + weight · points` at least 0 for each,
    // a linear form in the points each club still takes. Multipliers of at least 1 combine them into one: if its most
    // over the flow (exact) is below 0, no completion that fits the leaf's places meets them all, and the way can't
    // happen ('impossible'). A completion meeting them all is played and judged ('witness' if the team then reaches
    // its goal). Otherwise the multipliers move toward the comparisons that fall short, for another round.
    type Comparison = { weight: Int32Array; start: number };
    const realiseExact = (comparisons: Comparison[], judgeIt: boolean): 'witness' | 'impossible' | 'unknown' => {
      if (concrete || open === 0) return 'unknown';
      const m = comparisons.length;
      const lambda = new Float64Array(m).fill(1024);
      const W = new BigInt64Array(n);
      const vals = new Array<bigint>(m);
      let judged = 0;
      for (let round = 0; round < REALISE_ROUNDS; round++) {
        W.fill(0n);
        let startSum = 0n;
        for (let k = 0; k < m; k++) {
          const lam = BigInt(Math.max(1, Math.round(lambda[k]!)));
          startSum += lam * BigInt(comparisons[k]!.start);
          const w = comparisons[k]!.weight;
          for (let o = 0; o < n; o++) if (w[o] !== 0) W[o]! += lam * BigInt(w[o]!);
        }
        if (!filter() || !feasible()) throw new Error('the flow was lost at a leaf');
        const opt = optimizeBigInt(W);
        if (startSum + opt < 0n) return 'impossible';
        let lowest = 0n;
        let hasLow = false;
        let biggest = 1;
        for (let k = 0; k < m; k++) {
          const w = comparisons[k]!.weight;
          let v = BigInt(comparisons[k]!.start);
          for (let o = 0; o < n; o++) if (w[o] !== 0) v += BigInt(w[o]!) * BigInt(fHold[o]! + fHold[n + o]!);
          vals[k] = v;
          if (!hasLow || v < lowest) {
            lowest = v;
            hasLow = true;
          }
          const av = Math.abs(Number(v));
          if (av > biggest) biggest = av;
        }
        if (lowest >= 0n && judgeIt && judged < 3) {
          judged++;
          const filled: [number, Outcome][] = [];
          for (let k = 0; k < fCount; k++) filled.push([fOpen[k]!, fToHome[k] === 2 ? HOME_WIN : fToHome[k] === 1 ? TIE : AWAY_WIN]);
          const savedA = Uint8Array.from(allowed);
          const savedC = Int32Array.from(allowedConf);
          for (const [g, o] of filled) play(g, o);
          concrete = true;
          let ok: boolean;
          try {
            ok = judgeStatus();
          } finally {
            concrete = false;
            for (const [g] of filled) undo(g);
            allowed.set(savedA);
            allowedConf.set(savedC);
          }
          if (ok) return 'witness';
        }
        if (m === 1) break;
        const shift = lowest >= 0n ? 1 : 0;
        for (let k = 0; k < m; k++) {
          const next = Math.round(lambda[k]! * Math.exp((-1.5 * (Number(vals[k]!) - shift)) / biggest));
          lambda[k] = Math.min(1 << 20, Math.max(1, next));
        }
      }
      return 'unknown';
    };

    // The same question by the leaf integer program (D82): a result for every open game, every club node within its
    // points (the flow's rows), every comparison at least 0. A solution is played, checked against the places it must
    // give, and judged; "no solution" (presolve on and off) rules the way out, as the solver's answer.
    const solveComparisons = (comparisons: Comparison[], judgeIt: boolean): 'witness' | 'impossible' | 'unknown' => {
      if (!filter() || !feasible()) throw new Error('the flow was lost at a leaf');
      const rows: { coef: Map<number, number>; min: number }[] = [];
      for (let c = 0; c < 2 * n; c++) {
        const gs = fGames[c]!;
        if (gs.length === 0 || (needLo[c] === 0 && needHi[c]! >= 2 * gs.length)) continue;
        const coef = new Map<number, number>();
        let away = 0;
        for (const k of gs) {
          if (homeOf(k) === c) coef.set(k, (coef.get(k) ?? 0) + 1);
          else {
            coef.set(k, (coef.get(k) ?? 0) - 1);
            away += 2;
          }
        }
        if (needLo[c]! > 0) rows.push({ coef, min: needLo[c]! - away });
        if (needHi[c]! < 2 * gs.length) rows.push({ coef: new Map([...coef].map(([k, v]) => [k, -v])), min: away - needHi[c]! });
      }
      for (const cmp of comparisons) {
        const coef = new Map<number, number>();
        let constant = cmp.start;
        for (let k = 0; k < fCount; k++) {
          const g = fOpen[k]!;
          const hw = cmp.weight[idx.home[g]!]!;
          const aw = cmp.weight[idx.away[g]!]!;
          constant += 2 * aw;
          if (hw !== aw) coef.set(k, hw - aw);
        }
        rows.push({ coef, min: -constant });
      }
      const x = solveTernary(leafSolver!, fCount, rows, Math.min(LEAF_SECONDS, Math.max(0.02, (deadline - performance.now()) / 1000)));
      if (x === 'infeasible') return 'impossible';
      if (x === null || !judgeIt) return 'unknown';
      const filled: [number, Outcome][] = [];
      for (let k = 0; k < fCount; k++) filled.push([fOpen[k]!, x[k] === 2 ? HOME_WIN : x[k] === 1 ? TIE : AWAY_WIN]);
      const savedA = Uint8Array.from(allowed);
      const savedC = Int32Array.from(allowedConf);
      for (const [g, o] of filled) play(g, o);
      concrete = true;
      try {
        // Every rival where its place puts it, and a fixed conference total as fixed, in whole numbers.
        for (const i of rivals) {
          const pts = s.pctNum(i);
          const place = levelPts[i]! >= 0 && pts === levelPts[i] ? ST_L : pts >= aboveMin[i]! ? ST_A : ST_B;
          if (allowed[i] !== place) return 'unknown';
          if (place === ST_L && allowedConf[i]! >= 0 && 2 * s.cw[i]! + s.ct[i]! !== allowedConf[i]) return 'unknown';
        }
        return judgeStatus() ? 'witness' : 'unknown';
      } finally {
        concrete = false;
        for (const [g] of filled) undo(g);
        allowed.set(savedA);
        allowedConf.set(savedC);
      }
    };

    // Every rival has one place: run the procedure for every way the unknowable steps go, as `judge` does, with clubs
    // grouped by place. A step that reads an open game of the clubs it compares asks for it, and a way that asks can't
    // be judged until the search branches on that game; likewise a level club's conference record until the search
    // fixes its total. Strength of victory or schedule left open is a choice, tightened by the flow's exact range (in
    // steps.ts) and settled where it can be by its conditions (`meetConditions`, then `realiseExact`); past that the
    // search branches on its games, up to `refineDepth` deep, as `judge` does. First the flow's own completion, and
    // with a choice left open a few shuffled ones, are played and judged as they are.
    const judgeStatus = (): boolean => {
      if (!concrete && open > 0 && tryConcrete(0)) return true;
      leaves++;
      const tNum = s.pctNum(team);
      const tDen = s.pctDen(team);
      const settledByRange = (c: number) => (s.pctNum(c) + 2 * left[c]!) * tDen < tNum * 2 * games(c) || s.pctNum(c) * tDen > tNum * 2 * games(c);
      const isSettled = (c: number) => (isRival[c] ? allowed[c] !== ST_L : c !== team && settledByRange(c));
      let asked: readonly number[] = [];
      let askedStep: OpenStep | undefined;
      let runAim: Comparison[] = [];
      const projection: Projection = {
        open: open > 0,
        irrelevant: (clubs) => clubs.every(isSettled),
        refine: (gamesList, step) => {
          asked = gamesList;
          askedStep = step;
          return false;
        },
        lazy: true,
        side: (c: number) => (!isRival[c] ? 0 : allowed[c] === ST_A ? 1 : allowed[c] === ST_B ? -1 : 0),
        chooseSet: (sets, clubs) => chooseSetImpl(sets, clubs),
        relations: new Map<string, number>(),
        cache: new Map<string, unknown>(),
        ...(!concrete
          ? {
              confPoints: (c: number) => {
                if (allowedConf[c]! < 0 || allowed[c] !== ST_L) throw new NeedConf(c);
                return allowedConf[c]!;
              },
            }
          : {}),
        ...(!concrete && open > 0
          ? {
              linearMax: linearMaxBigInt,
              chose: (comparisons) => {
                for (const c of comparisons) runAim.push(c);
              },
            }
          : {}),
      };
      const choices: { pick: number; arity: number }[] = [];
      let need: readonly number[] | null = null;
      let needMandatory = false;
      let needConf = -1;
      let lean: Map<number, number> | undefined;
      for (;;) {
        check();
        let depth = 0;
        let openChoice: readonly number[] | null = null;
        const conditions: LinearCondition[] = [];
        runAim = [];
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
        chooseSetImpl = (sets, clubs) => {
          const order = setOrder(sets);
          if (depth === choices.length) choices.push({ pick: 0, arity: order.length });
          const index = order[choices[depth++]!.pick]!;
          openChoice ??= asked;
          conditions.push(...(askedStep?.conditionsForSet?.(index) ?? []));
          if (teamOutEnds && clubs.includes(team) && !sets[index]!.includes(team)) throw TEAM_OUT;
          return index;
        };
        let hit = false;
        let pending: readonly number[] | null = null;
        try {
          projection.relations?.clear();
          hit = teamReaches(s, rules, resolver, team, target, projection) === make;
        } catch (e) {
          if (e === TEAM_OUT) hit = !make;
          else if (e instanceof NeedConf) {
            pending = [];
            if (need === null) needConf = e.club;
          } else {
            if (!(e instanceof NeedGames)) throw e;
            pending = e.games;
          }
        }
        let rests: 'witness' | 'impossible' | 'unknown' = 'unknown';
        if (openChoice !== null && pending === null && useConditions && (opts.allTies ? !hit : hit)) {
          if (conditions.length > 0) {
            const ans = meetConditions(conditions);
            if (ans.feasible === false) {
              conditionsSettled.impossible++;
              rests = 'impossible';
            } else if (ans.feasible === null) {
              lean ??= ans.lean;
            }
          }
          if (rests === 'unknown' && runAim.length > 0) {
            rests = realiseExact(runAim, !opts.allTies && hit);
            if (rests === 'unknown' && leafSolver && !concrete) {
              rests = solveComparisons(runAim, hit);
              if (rests === 'impossible') leafBySolver = true;
            }
            if (rests === 'impossible') conditionsSettled.impossible++;
            else if (rests === 'witness') conditionsSettled.realized++;
          }
        }
        if (rests === 'witness') return true;
        if (rests === 'impossible') {
          // No completion at this leaf goes this way.
        } else if (!opts.allTies) {
          if (hit && openChoice === null) {
            captureFlow();
            return true;
          }
          if (need === null) {
            need = hit ? openChoice : pending;
            needMandatory = !hit && pending !== null;
          }
        } else if (!hit) {
          const undecided = pending ?? openChoice;
          if (undecided === null) return false;
          if (need === null) {
            need = undecided;
            needMandatory = pending !== null;
          }
        }
        choices.length = depth;
        while (choices.length > 0 && choices.at(-1)!.pick === choices.at(-1)!.arity - 1) choices.pop();
        if (choices.length === 0) break;
        choices.at(-1)!.pick++;
      }
      if (need === null) {
        if (!opts.allTies) return false;
        captureFlow();
        return true;
      }
      if (needMandatory) {
        if (need.length === 0) return splitConf(needConf);
        const g = need.find((x) => s.result[x] === UNPLAYED)!;
        return branchStatus(g, tryOrder(g));
      }
      if (!concrete && open > 0) {
        for (let k = 0; k < CONCRETE_TRIES; k++) {
          if (tryConcrete(++concreteTries * 2654435761 + 1)) return true;
        }
      }
      if (refined >= refineDepth) {
        unverified = true;
        captureFlow();
        return true;
      }
      needs++;
      refined++;
      try {
        const g = need.find((x) => s.result[x] === UNPLAYED)!;
        return branchStatus(g, (lean?.get(g) ?? 0) < -0.1 ? AWAY_FIRST : HOME_FIRST);
      } finally {
        refined--;
      }
    };

    // A node: the places' filter and the forced losses, the points-only bounds (the classic ones at the root, then with
    // places), the flow, and the bound on places. Then the next split: a rival of the team's division with more than
    // one place (its division order settles level ties once none has); a rival whose tie with the team the bounds
    // need settled (`blocking`), level or not, then its games or its conference points; any other rival with more than
    // one place, a division at a time, splitting first between the places that count against the team and those that
    // don't; and once every rival has one place, the leaf.
    const searchStatusBody = (forced: number[]): boolean => {
      if (!filter()) return false;
      let ties = settleTies();
      for (let progressed = forcesLossesStatus; progressed; ) {
        const r = forceLossesStatus(forced);
        if (r === null) return false;
        progressed = r;
        if (r) {
          if (!filter()) return false;
          ties = settleTies();
        }
      }
      if (searchDepth === 1) {
        if (branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'search', ties), deadline).found === false) return false;
        if (branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'other'), deadline).found === true) {
          if (opts.witness) name();
          return true;
        }
      }
      if (!feasible()) return false;
      const settle0 = ties;
      let ownNeed = -1;
      let dynamic = false;
      if (ownSettles) {
        let single = true;
        let anyLevel = false;
        for (const i of ownRivals) {
          const m = allowed[i]!;
          if ((m & (m - 1)) !== 0) single = false;
          if (m === ST_L) anyLevel = true;
        }
        if (single && anyLevel) {
          const r = ownDivisionOrder();
          if (typeof r === 'number') ownNeed = r;
          else {
            for (const i of ownRivals) {
              if (allowed[i] !== ST_L) continue;
              const v = r[i]!;
              if (v !== 0) {
                levelSettled[i] = v;
                dynamic = true;
              }
            }
          }
        }
      }
      const settle = settle0 ?? (dynamic ? settled : undefined);
      if (!countBound()) return false;
      if (searchDepth > 1 && branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'search', settle, undefined, statusOf), deadline).found === false) {
        return false;
      }
      if (ownSettles) {
        let club = -1;
        for (const i of ownRivals) {
          const m = allowed[i]!;
          if ((m & (m - 1)) !== 0 && (club < 0 || s.pctNum(i) > s.pctNum(club))) club = i;
        }
        if (club >= 0) {
          const savedA = Uint8Array.from(allowed);
          const savedC = Int32Array.from(allowedConf);
          const parts = (make ? [ST_B, ST_L, ST_A] : [ST_A, ST_L, ST_B]).filter((x) => (savedA[club]! & x) !== 0);
          if (flipped[club]) parts.reverse();
          try {
            for (const part of parts) {
              allowed.set(savedA);
              allowedConf.set(savedC);
              allowed[club] = part;
              if (searchStatus()) return true;
            }
            return false;
          } finally {
            allowed.set(savedA);
            allowedConf.set(savedC);
          }
        }
        if (ownNeed >= 0) return branchStatus(ownNeed, tryOrder(ownNeed));
      }
      for (const division of divisionOrder) {
        const here = (i: number) => idx.divOf[i] === division;
        const blockers: number[] = [];
        const canAdvance = (i: number) => pickStatus(i) >= 0 || (allowedConf[i]! < 0 && confGames(i).open > 0);
        for (const i of rivals) if (here(i) && blocking[i] && (allowed[i]! & ST_L) !== 0 && (allowed[i] !== ST_L || canAdvance(i))) blockers.push(i);
        let blocker = -1;
        if (blockers.length > 0) {
          blockers.sort((x, y) => s.pctNum(x) - s.pctNum(y));
          const against = new Uint8Array(n);
          for (const i of blockers) against[i] = 1;
          const bound = () =>
            branchAndBound(buildProblem(idx, s, rules, team, target, question, false, 'search', (i) => (against[i] ? make : settle?.(i)), undefined, statusOf), deadline).found;
          if (bound() === false) {
            for (const i of blockers) {
              against[i] = 0;
              if (bound() !== false) against[i] = 1;
            }
            for (const i of blockers) if (against[i] && (blocker < 0 || s.pctNum(i) > s.pctNum(blocker))) blocker = i;
          }
        }
        if (blocker >= 0 && allowed[blocker] !== ST_L) {
          const savedA = Uint8Array.from(allowed);
          const savedC = Int32Array.from(allowedConf);
          const parts = [savedA[blocker]! & ~ST_L, ST_L];
          if (flipped[blocker]) parts.reverse();
          try {
            for (const part of parts) {
              allowed.set(savedA);
              allowedConf.set(savedC);
              allowed[blocker] = part;
              if (searchStatus()) return true;
            }
            return false;
          } finally {
            allowed.set(savedA);
            allowedConf.set(savedC);
          }
        }
        if (blocker >= 0) {
          const levelGame = pickStatus(blocker);
          if (levelGame >= 0) return branchStatus(levelGame, tryOrder(levelGame));
          if (allowedConf[blocker]! < 0 && confGames(blocker).open > 0) return splitConf(blocker);
        }
        const preferred = (i: number): number => (make ? (levelSettled[i] === 1 ? ST_B : ST_B | ST_L) : levelSettled[i] === -1 ? ST_A : ST_A | ST_L);
        let club = -1;
        let clubScore = -Infinity;
        for (const i of rivals) {
          const m = allowed[i]!;
          if ((m & (m - 1)) === 0 || !here(i)) continue;
          const coarse = (m & preferred(i)) !== 0 && (m & ~preferred(i)) !== 0;
          const score = (coarse ? 1e7 : 0) + blocking[i]! * 100000 + s.pctNum(i) * 64 - left[i]! + clubNoise[i]!;
          if (score > clubScore) {
            clubScore = score;
            club = i;
          }
        }
        if (club >= 0) {
          const savedA = Uint8Array.from(allowed);
          const savedC = Int32Array.from(allowedConf);
          const m = savedA[club]!;
          const first = m & preferred(club);
          const second = m & ~preferred(club);
          const parts = first !== 0 && second !== 0 ? [first, second] : (make ? [ST_B, ST_L, ST_A] : [ST_A, ST_L, ST_B]).filter((st) => (m & st) !== 0);
          if (flipped[club]) parts.reverse();
          try {
            for (const part of parts) {
              allowed.set(savedA);
              allowedConf.set(savedC);
              allowed[club] = part;
              if (searchStatus()) return true;
            }
            return false;
          } finally {
            allowed.set(savedA);
            allowedConf.set(savedC);
          }
        }
      }
      return judgeStatus();
    };

    const searchStatus = (): boolean => {
      check();
      const forced: number[] = [];
      searchDepth++;
      try {
        return searchStatusBody(forced);
      } finally {
        searchDepth--;
        for (let k = forced.length - 1; k >= 0; k--) undo(forced[k]!);
      }
    };

    return (limit: number, useConditional: boolean): boolean | undefined => {
      for (const i of rivals) allowed[i] = make && target !== 'playoffs' ? ST_L | ST_B : 7;
      allowedConf.fill(-1);
      statusConditional = useConditional;
      statusActive = true;
      attemptLimit = limit;
      try {
        return searchStatus();
      } catch (e) {
        if (e === RESTART) return undefined;
        throw e;
      } finally {
        statusActive = false;
      }
    };
  };
  const attemptStatus = (limit: number, useConditional: boolean): boolean | undefined => {
    runStatusAttempt ??= initStatusFallback();
    return runStatusAttempt(limit, useConditional);
  };

  let byFallback = false;
  try {
    let found: boolean | undefined;
    if (opts.fallbackFirst && canStatusFallback) {
      found = attemptStatus(Infinity, opts.fallbackConditional !== false);
      byFallback = true;
    } else {
      if (opts.solverFirst) found = solve();
      if (found === undefined && maxNodes > 1000) {
        found = attempt(200);
        const restartNodes = Math.min(4000, Math.floor(maxNodes / 3));
        for (let k = 0; found === undefined && k < LUBY.length && nodes < restartNodes; k++) {
          perturb(k);
          found = attempt(Math.min(nodes + LUBY[k]!, restartNodes));
        }
        ownOrder();
      }
      if (found === undefined && !opts.solverFirst) found = solve('base');
      if (found === undefined && canStatusFallback && maxNodes > 1000) {
        // Turns until one ends within its node limit (D80): the classic search (4,000 more nodes, then growing fourfold
        // from 8,000), the status-first search with level clubs' points conditioned (40,000, growing fourfold, so proofs
        // of about 30,000 nodes finish in the first turn) and without (8,000, doubling). Each turn starts afresh, and
        // the limits grow, so one of them ends.
        for (let k = 0; found === undefined; k++) {
          found = attempt(nodes + (k === 0 ? 4000 : 8000 * 4 ** (k - 1)));
          if (found !== undefined) break;
          found = attemptStatus(nodes + 40000 * 4 ** k, true);
          if (found !== undefined) {
            byFallback = true;
            break;
          }
          found = attemptStatus(nodes + 8000 * 2 ** k, false);
          if (found !== undefined) {
            byFallback = true;
            break;
          }
          if (!sovAsked && !opts.solverFirst) {
            found = solve('sov');
            if (found !== undefined) break;
          }
        }
      }
      if (found === undefined && !sovAsked && !opts.solverFirst) found = solve('sov');
      found ??= attempt(Infinity)!;
    }
    return {
      found: found!,
      nodes,
      leaves,
      needs,
      conditions: conditionsSettled,
      ...(found ? { witness, unverified } : {}),
      ...(solverAnswer !== undefined && found === (solverAnswer === 'candidate') ? { solver: solverAnswer } : found === false && leafBySolver ? { solver: 'infeasible' as const } : {}),
      ...(byFallback ? { byFallback: true } : {}),
    };
  } catch (e) {
    if (e === TIMEOUT) return { found: null, nodes, leaves, needs, conditions: conditionsSettled };
    throw e;
  }
}
