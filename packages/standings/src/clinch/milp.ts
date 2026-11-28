// An integer program that proves a team out of the top seed or the playoffs when the exact search can't (D73). It
// holds only conditions every completion in which the team reaches the target meets, so "no solution" proves it
// eliminated; a solution is only a candidate, which the exact search then judges with the full procedure.
//
// From Gemini's round-2 research (its "Tier 2"), with no cuts between rounds, and with one fix: in a wild-card tie a
// club that keeps the tie from coming down to the team and a club that beat it may be any level club outside the
// division winners, not only its division's first representative, since wild cards are named one at a time and a
// division's next club takes the place of one named. Its round 3 added the steps that follow head-to-head (D75): a
// two-club division tie's division record, common games and conference record in turn; three or more clubs level at
// head-to-head going to division record; a three-club division tie restarting with the two left; and a seeding or
// wild-card tie's conference record or common games where a third club or a two-club restart decides it. Its round 4
// (D79) carried the two-club restart to four clubs and past division record, added the restart after division record
// when all were level at head-to-head, three clubs of the team's division going to division record, and three-club
// seeding ties at common games, and relaxes the third club's sweep by its open games instead of leaving it out.
// Those rows make the program two or three times the size and its solves slower, and they settle few cases, so the
// search asks without them first (`full` false) and with them only when that one's candidate fails. Its round 6 (D83)
// asks the smaller program, too, for the third club's sweep relaxed by its open games, and carries three or more clubs
// of the team's division, level at head-to-head and division record, on to common games. Its round 6 also gives a
// level rival of a seeding or wild-card tie at most the team's strength of victory (D84, `withSov`, an exact product
// form with the open games of every club whose record counts), and narrows which clubs a wild-card tie holds: a club
// counted ahead of the team, or of a division whose first club is still unpicked, isn't in it, and one there with at
// least the team's conference record is flagged so; with that, wild-card ties of two and three go to common games too.
//
// The solver (HiGHS) is passed in: the package doesn't depend on one, and without it nothing here runs. Its "no
// solution" is trusted only when it says so with presolve on and with presolve off (owner, 2026-11-24).
import type { RulesModule } from '../core/rules';
import { SeasonState, type SeasonIndex } from '../core/season';
import { AWAY_WIN, HOME_WIN, TIE, UNPLAYED, type Outcome } from '../types';
import type { ClinchTarget } from './problem';

/** An integer-program solver taking CPLEX LP format, like HiGHS's `solve`. */
export interface IntegerSolver {
  solve(lp: string, options?: Record<string, unknown>): { Status: string; Columns?: Record<string, { Primal: number }> };
}

/**
 * Whole numbers x0..x(count-1), each 0, 1 or 2, meeting every row (sum of coef * x at least `min`), within `seconds`:
 * the values; 'infeasible' only when HiGHS says so with presolve on and with it off; or null.
 */
export function solveTernary(solver: IntegerSolver, count: number, rows: { coef: Map<number, number>; min: number }[], seconds: number): 'infeasible' | number[] | null {
  const names = Array.from({ length: count }, (_, k) => `x${k}`);
  const lines = rows.map((r, i) => {
    const parts: string[] = [];
    for (const [v, c] of r.coef) {
      if (c === 0) continue;
      parts.push(`${c < 0 ? '- ' : parts.length > 0 ? '+ ' : ''}${Math.abs(c)} x${v}`);
    }
    return ` r${i}: ${parts.length > 0 ? parts.join(' ') : '0 x0'} >= ${r.min}`;
  });
  const lp = ['Minimize', ` obj: ${names.map((x) => `0 ${x}`).join(' + ')}`, 'Subject To', ...lines, 'Bounds', ...names.map((x) => ` 0 <= ${x} <= 2`), 'General', ` ${names.join(' ')}`, 'End', ''].join('\n');
  const end = performance.now() + seconds * 1000;
  const run = (presolve: 'on' | 'off') => {
    const left = (end - performance.now()) / 1000;
    if (left < 0.01) return null;
    try {
      return solver.solve(lp, { time_limit: left, output_flag: false, presolve });
    } catch {
      return null;
    }
  };
  const first = run('on');
  if (!first) return null;
  if (first.Status === 'Optimal' && first.Columns) {
    const x = names.map((name) => Math.round(first.Columns![name]?.Primal ?? 0));
    // Checked in whole numbers: rounding in the solver may only cost the answer.
    const meets = x.every((v) => v >= 0 && v <= 2) && rows.every((r) => {
      let total = 0n;
      for (const [v, c] of r.coef) total += BigInt(c) * BigInt(x[v]!);
      return total >= BigInt(r.min);
    });
    return meets ? x : null;
  }
  if (first.Status !== 'Infeasible') return null;
  return run('off')?.Status === 'Infeasible' ? 'infeasible' : null;
}

/** A linear expression: variable to coefficient. */
type Linear = Map<string, number>;

function add(target: Linear, source: Linear, factor = 1): Linear {
  for (const [v, c] of source) target.set(v, (target.get(v) ?? 0) + c * factor);
  return target;
}

function term(v: string, c: number): Linear {
  return new Map([[v, c]]);
}

function sum(...parts: Linear[]): Linear {
  const out: Linear = new Map();
  for (const p of parts) add(out, p);
  return out;
}

/** One constraint row in LP format. */
function row(name: string, lin: Linear, op: '<=' | '>=' | '=', rhs: number): string {
  const parts: string[] = [];
  for (const [v, c] of lin) {
    if (c === 0) continue;
    const abs = Math.abs(c);
    parts.push(`${parts.length === 0 ? (c < 0 ? '- ' : '') : c < 0 ? '- ' : '+ '}${abs} ${v}`);
  }
  return `${name}: ${parts.length > 0 ? parts.join(' ') : '0 z0'} ${op} ${rhs}`;
}

function gcd(a: number, b: number): number {
  let x = Math.abs(a);
  let y = Math.abs(b);
  while (y !== 0) {
    const t = x % y;
    x = y;
    y = t;
  }
  return x || 1;
}

/**
 * Strength of victory against the team's, for a rival exactly level with it (D84, from Gemini's round 6). The team's
 * games are decided (it wins out), so its denominator D_T is fixed and its numerator N_T is linear in the open games'
 * results. For rival i, with `levelPoints` its points when level, the sign of SoV(i) − SoV(team) is that of
 * D_T·N_i − D_i·N_T, here divided by a common factor of the denominators. Where `levelPoints` settles i's open wins
 * (none from at most one point, all from two a game) that is linear; with one tie and the rest wins against opponents
 * of equal schedules, D_i is still fixed; otherwise each open game's win w enters as w·(the opponent's points) and
 * w·N_T, each an exact product of a binary and a bounded integer (four McCormick rows on a continuous variable, shared
 * between rivals). Rows using it may assume i exactly level only when they hold just then. `big` bounds its absolute
 * value under any results.
 */
function sovAgainstTeam(idx: SeasonIndex, s: SeasonState, team: number, column: Map<number, number>, points: Map<number, Linear>, rows: string[], bounds: string[]) {
  const left = (c: number) => idx.teamGames[c]!.filter((g) => s.result[g] === UNPLAYED).length;
  const opponent = (g: number, c: number) => (idx.home[g] === c ? idx.away[g]! : idx.home[g]!);
  const full = (o: number) => 2 * idx.teamGames[o]!.length;
  let tBase = 0;
  let tDenRaw = 0;
  let tHi = 0;
  const tOpen: Linear = new Map();
  for (const g of idx.teamGames[team]!) {
    if (s.result[g] === UNPLAYED || s.gameResultFor(g, team) !== 1) continue;
    const o = opponent(g, team);
    tBase += s.pctNum(o);
    tDenRaw += full(o);
    tHi += s.pctNum(o) + 2 * left(o);
    add(tOpen, points.get(o)!, 1);
  }
  const tDen = tDenRaw === 0 ? 1 : tDenRaw;
  // w·(o's points) and w·N_T, for a win variable w.
  const timesPoints = new Map<string, string>();
  const winTimes = (w: string, o: number): string => {
    const key = `${w}_${o}`;
    const existing = timesPoints.get(key);
    if (existing) return existing;
    const name = `zv_${key}`;
    timesPoints.set(key, name);
    const lo = s.pctNum(o);
    const hi = lo + 2 * left(o);
    bounds.push(`0 <= ${name} <= ${hi}`);
    rows.push(row(`${name}_1`, sum(term(name, 1), term(w, -lo)), '>=', 0));
    rows.push(row(`${name}_2`, sum(term(name, 1), term(w, -hi)), '<=', 0));
    rows.push(row(`${name}_3`, sum(term(name, 1), add(new Map(), points.get(o)!, -1), term(w, -hi)), '>=', lo - hi));
    rows.push(row(`${name}_4`, sum(term(name, 1), add(new Map(), points.get(o)!, -1), term(w, -lo)), '<=', 0));
    return name;
  };
  const timesTeam = new Map<string, string>();
  const winTimesTeam = (w: string): string => {
    const existing = timesTeam.get(w);
    if (existing) return existing;
    const name = `qv_${w}`;
    timesTeam.set(w, name);
    bounds.push(`0 <= ${name} <= ${tHi}`);
    rows.push(row(`${name}_1`, sum(term(name, 1), term(w, -tBase)), '>=', 0));
    rows.push(row(`${name}_2`, sum(term(name, 1), term(w, -tHi)), '<=', 0));
    rows.push(row(`${name}_3`, sum(term(name, 1), add(new Map(), tOpen, -1), term(w, -tHi)), '>=', tBase - tHi));
    rows.push(row(`${name}_4`, sum(term(name, 1), add(new Map(), tOpen, -1), term(w, -tBase)), '<=', 0));
    return name;
  };

  return (i: number, levelPoints: number) => {
    let iBase = 0;
    let iDen = 0;
    let iMax = 0;
    const iOpen: Linear = new Map();
    const open: number[] = [];
    for (const g of idx.teamGames[i]!) {
      if (s.result[g] === UNPLAYED) {
        open.push(g);
        continue;
      }
      if (s.gameResultFor(g, i) !== 1) continue;
      const o = opponent(g, i);
      iBase += s.pctNum(o);
      iDen += full(o);
      iMax += s.pctNum(o) + 2 * left(o);
      add(iOpen, points.get(o)!, 1);
    }
    const need = levelPoints - s.pctNum(i);
    let factor = tDen;
    if (iDen > 0) factor = gcd(factor, iDen);
    for (const g of open) factor = gcd(factor, full(opponent(g, i)));
    const dt = tDen / factor;
    const di = iDen / factor;
    const lin: Linear = new Map();
    let constant = dt * iBase - di * tBase;
    add(lin, iOpen, dt);
    add(lin, tOpen, -di);
    let maxPos = dt * iMax;
    let maxNeg = di * tHi;
    if (open.length > 0 && need >= 2) {
      if (need === 2 * open.length) {
        // Every open game a win.
        for (const g of open) {
          const o = opponent(g, i);
          const so = full(o) / factor;
          constant += dt * s.pctNum(o) - so * tBase;
          add(lin, points.get(o)!, dt);
          add(lin, tOpen, -so);
          maxPos += dt * (s.pctNum(o) + 2 * left(o));
          maxNeg += so * tHi;
        }
      } else {
        const s0 = full(opponent(open[0]!, i));
        const fixedDen = need === 2 * open.length - 1 && open.every((g) => full(opponent(g, i)) === s0);
        if (fixedDen) {
          const extra = ((open.length - 1) * s0) / factor;
          constant -= extra * tBase;
          add(lin, tOpen, -extra);
          maxNeg += extra * tHi;
        }
        for (const g of open) {
          const o = opponent(g, i);
          const k = column.get(g)!;
          const w = idx.home[g] === i ? `h${k}` : `a${k}`;
          const lo = s.pctNum(o);
          const hi = lo + 2 * left(o);
          if (lo === hi) add(lin, term(w, dt * lo));
          else add(lin, term(winTimes(w, o), dt));
          maxPos += dt * hi;
          if (!fixedDen) {
            const so = full(o) / factor;
            if (tBase === tHi) add(lin, term(w, -so * tBase));
            else add(lin, term(winTimesTeam(w), -so));
            maxNeg += so * tHi;
          }
        }
      }
    }
    return { lin, constant, big: Math.max(maxPos, maxNeg) + 10 };
  };
}

/** The model for `team` reaching `target` from state `s`, or what can be said without one. */
export type EliminationModel = { kind: 'model'; lp: string; games: number[] } | { kind: 'impossible' } | null;

/**
 * Builds the model from `s`, the exact search's root: the team's own games already won. Null when it doesn't apply
 * (other targets, a club without games); `impossible` when a rival is already past the team (top seed).
 */
export function eliminationModel(
  idx: SeasonIndex,
  base: SeasonState,
  rules: RulesModule,
  team: number,
  target: ClinchTarget,
  full = true,
  withSov = false,
): EliminationModel {
  if (target !== 'top_seed' && target !== 'playoffs') return null;
  const s = new SeasonState(idx);
  s.copyFrom(base);
  for (const g of idx.teamGames[team]!) {
    if (s.result[g] === UNPLAYED) s.apply(g, idx.home[g] === team ? HOME_WIN : AWAY_WIN);
  }
  const n = s.n;
  const tPts = s.pctNum(team);
  const tG = idx.teamGames[team]!.length;
  if (tG === 0) return null;
  const conf = idx.confOf[team]!;
  const ownDiv = idx.divOf[team]!;
  const confTeams = idx.confTeams[conf]!;
  const rivals = confTeams.filter((i) => i !== team);
  if (rivals.some((i) => idx.teamGames[i]!.length === 0)) return null;
  const { twoClub, multiClub } = rules.division;
  const divH2h = twoClub[0]?.id === 'head_to_head' && multiClub[0]?.id === 'head_to_head';
  const divRecordNext = divH2h && twoClub[1]?.id === 'division_record' && multiClub[1]?.id === 'division_record';
  const divCommonThird = divRecordNext && twoClub[2]?.id === 'common_games' && multiClub[2]?.id === 'common_games';
  const divConfFourth = divCommonThird && twoClub[3]?.id === 'conference_record' && multiClub[3]?.id === 'conference_record';
  const wc = rules.wildCard;
  const wcConfAfterH2h =
    wc.pruneToDivisionLeaders &&
    wc.twoClub[0]?.id === 'head_to_head' &&
    wc.twoClub[1]?.id === 'conference_record' &&
    wc.multiClub[0]?.id === 'head_to_head_sweep' &&
    wc.multiClub[1]?.id === 'conference_record';
  const wcCommonMin4Third = wcConfAfterH2h && wc.twoClub[2]?.id === 'common_games_min_4';
  const wcSovFourth =
    wcCommonMin4Third &&
    wc.twoClub[3]?.id === 'strength_of_victory' &&
    wc.multiClub[2]?.id === 'common_games_min_4' &&
    wc.multiClub[3]?.id === 'strength_of_victory';
  const confAll = (c: number) => idx.teamGames[c]!.filter((g) => idx.conferenceGame[g]).length;
  const divAll = (c: number) => idx.teamGames[c]!.filter((g) => idx.divisionGame[g]).length;
  const oppSet = (c: number) => new Set(idx.teamGames[c]!.map((g) => (idx.home[g] === c ? idx.away[g]! : idx.home[g]!)));
  const left = (c: number) => idx.teamGames[c]!.filter((g) => s.result[g] === UNPLAYED).length;
  const commonRec = (c: number, commonOps: Set<number>) => {
    let base = 0;
    let den = 0;
    const open: Linear = new Map();
    for (const g of idx.teamGames[c]!) {
      const o = idx.home[g] === c ? idx.away[g]! : idx.home[g]!;
      if (!commonOps.has(o)) continue;
      den += 2;
      if (s.result[g] === UNPLAYED) {
        const k = column.get(g)!;
        add(open, sum(term(idx.home[g] === c ? `h${k}` : `a${k}`, 2), term(`t${k}`, 1)));
      } else {
        const r = s.gameResultFor(g, c);
        if (r > 0) base += 2;
        else if (r === 0) base += 1;
      }
    }
    return { base, den, open };
  };
  const tConfDen = 2 * confAll(team);
  const tConfNum = 2 * s.cw[team]! + s.ct[team]!;

  // With the strength-of-victory rows (D84), the open games of every opponent of the team and of each rival of another
  // division that can finish level, inside the conference or not: their records make up those clubs' values.
  const sovOpps = new Set<number>();
  if (withSov && wcSovFourth) {
    const addOpps = (c: number) => {
      for (const g of idx.teamGames[c]!) {
        sovOpps.add(idx.home[g] === c ? idx.away[g]! : idx.home[g]!);
      }
    };
    let anyTarget = false;
    for (const i of rivals) {
      if (idx.divOf[i] === ownDiv) continue;
      const gI = idx.teamGames[i]!.length;
      const limit = tPts * gI;
      const most = Math.floor(limit / tG);
      if (limit % tG === 0 && s.pctNum(i) <= most && s.pctNum(i) + 2 * left(i) >= most) {
        anyTarget = true;
        addOpps(i);
      }
    }
    if (anyTarget) addOpps(team);
  }

  // One variable per result of each open game touching the conference or one of those opponents.
  const games: number[] = [];
  const column = new Map<number, number>();
  for (let g = 0; g < idx.gameIds.length; g++) {
    if (s.result[g] !== UNPLAYED) continue;
    const h = idx.home[g]!;
    const a = idx.away[g]!;
    if (idx.confOf[h] !== conf && idx.confOf[a] !== conf && !sovOpps.has(h) && !sovOpps.has(a)) continue;
    column.set(g, games.length);
    games.push(g);
  }
  if (games.length === 0) return null;
  const rows: string[] = [];
  const bounds: string[] = ['z0 = 0'];
  const binaries = new Set<string>();
  const binary = (...names: string[]) => names.forEach((v) => binaries.add(v));
  // Points each club takes from open games, and the conference's clubs' division and conference points.
  const points = new Map<number, Linear>();
  for (let i = 0; i < n; i++) points.set(i, new Map());
  const divPoints = new Map<number, Linear>(confTeams.map((i) => [i, new Map()]));
  const confPoints = new Map<number, Linear>(confTeams.map((i) => [i, new Map()]));
  games.forEach((g, k) => {
    binary(`h${k}`, `a${k}`, `t${k}`);
    rows.push(row(`g${k}`, sum(term(`h${k}`, 1), term(`a${k}`, 1), term(`t${k}`, 1)), '=', 1));
    for (const [c, win] of [
      [idx.home[g]!, `h${k}`],
      [idx.away[g]!, `a${k}`],
    ] as const) {
      const got = sum(term(win, 2), term(`t${k}`, 1));
      add(points.get(c)!, got);
      if (divPoints.has(c) && idx.divisionGame[g]) add(divPoints.get(c)!, got);
      if (confPoints.has(c) && idx.conferenceGame[g]) add(confPoints.get(c)!, got);
    }
  });
  // Head-to-head among `set` for club c: points so far, the full denominator, and the open games' points.
  const h2h = (c: number, set: readonly number[]) => {
    let base = 0;
    let den = 0;
    const open: Linear = new Map();
    for (const o of set) {
      if (o === c) continue;
      const w = s.h2hW[c * n + o]!;
      const l = s.h2hW[o * n + c]!;
      const t = s.h2hT[c * n + o]!;
      base += 2 * w + t;
      den += 2 * (w + l + t);
    }
    for (const g of idx.teamGames[c]!) {
      if (s.result[g] !== UNPLAYED) continue;
      const o = idx.home[g] === c ? idx.away[g]! : idx.home[g]!;
      if (!set.includes(o)) continue;
      den += 2;
      const k = column.get(g)!;
      add(open, sum(term(idx.home[g] === c ? `h${k}` : `a${k}`, 2), term(`t${k}`, 1)));
    }
    return { base, den, open };
  };
  const beatOnly = (a: number, b: number) => s.h2hW[a * n + b]! > 0 && s.h2hW[b * n + a] === 0 && s.h2hT[a * n + b] === 0;
  const openBetween = (a: number, b: number) => idx.teamGames[a]!.some((g) => s.result[g] === UNPLAYED && (idx.home[g] === b || idx.away[g] === b));
  const divisions = idx.divsOfConf[conf]!;
  const sovOf = withSov && wcSovFourth ? sovAgainstTeam(idx, s, team, column, points, rows, bounds) : null;
  // Strength of victory (D84). Rival i, of another division, level, never beaten by the team, and in the team's tie with
  // at least its conference record (`active` reaches `activeCount`). No step before strength of victory drops i except
  // common games of at least four each: the team can't win head-to-head or a sweep against i, i can't be swept, and
  // the team needs i's conference record, so i's is the same. A restart drops no club the team needs dropped. So the
  // team needs at least i's strength of victory unless it is strictly ahead of i at common games: of the two (in a
  // two-club restart; not when i beat the team, which then wins it), of the three with a third club z in the tie, or
  // of four (with two such clubs of different divisions; four clubs' common games are no more than any three's, so
  // the first one's flag relaxes it).
  const addSovRow = (prefix: string, i: number, active: Linear, activeCount: number, pool: readonly number[], d: number) => {
    if (!sovOf) return;
    const sov = sovOf(i, Math.floor((tPts * idx.teamGames[i]!.length) / tG));
    const relax: Linear = new Map();
    const opsT = oppSet(team);
    const opsI = oppSet(i);
    const common2 = new Set([...opsT].filter((o) => opsI.has(o)));
    const ct2 = commonRec(team, common2);
    const ci2 = commonRec(i, common2);
    if (ct2.den >= 8 && ci2.den >= 8) {
      if (!beatOnly(i, team)) {
        const comgt2 = `${prefix}cgt2_${i}`;
        binary(comgt2);
        const bigC2 = ci2.den * ct2.den + 10;
        const diff2 = sum(add(new Map(), ct2.open, ci2.den), add(new Map(), ci2.open, -ct2.den));
        rows.push(row(`${comgt2}_lo`, sum(diff2, term(comgt2, -bigC2)), '>=', ci2.base * ct2.den - ct2.base * ci2.den + 1 - bigC2));
        add(relax, term(comgt2, 1));
      }
      const common3Clubs: number[] = [];
      for (const z of pool.filter((x) => idx.divOf[x] !== d)) {
        const opsZ = oppSet(z);
        const common3 = new Set([...common2].filter((o) => opsZ.has(o)));
        const ct3 = commonRec(team, common3);
        const ci3 = commonRec(i, common3);
        const cz3 = commonRec(z, common3);
        if (ct3.den < 8 || ci3.den < 8 || cz3.den < 8) continue;
        common3Clubs.push(z);
        const comgt3 = `${prefix}cgt3_${i}_${z}`;
        binary(comgt3);
        const bigC3 = ci3.den * ct3.den + 10;
        const diff3 = sum(add(new Map(), ct3.open, ci3.den), add(new Map(), ci3.open, -ct3.den));
        rows.push(row(`${comgt3}_z`, sum(term(comgt3, 1), term(`ceq_${z}`, -1)), '<=', 0));
        rows.push(row(`${comgt3}_lo`, sum(diff3, term(comgt3, -bigC3)), '>=', ci3.base * ct3.den - ct3.base * ci3.den + 1 - bigC3));
        add(relax, term(comgt3, 1));
      }
      const relaxed4 = new Set<number>();
      for (let a = 0; a < common3Clubs.length; a++) {
        const z1 = common3Clubs[a]!;
        const opsZ1 = oppSet(z1);
        for (let b = a + 1; b < common3Clubs.length; b++) {
          const z2 = common3Clubs[b]!;
          if (idx.divOf[z1] === idx.divOf[z2] || relaxed4.has(z1)) continue;
          const opsZ2 = oppSet(z2);
          const common4 = new Set([...common2].filter((o) => opsZ1.has(o) && opsZ2.has(o)));
          if ([team, i, z1, z2].every((c) => commonRec(c, common4).den >= 8)) {
            relaxed4.add(z1);
            add(relax, term(`ceq_${z1}`, 1));
          }
        }
      }
    }
    rows.push(
      row(
        `${prefix}sov_${i}`,
        sum(add(new Map(), sov.lin, 1), add(new Map(), active, sov.big), add(new Map(), relax, -sov.big)),
        '<=',
        -sov.constant + sov.big * activeCount,
      ),
    );
  };

  // A club's conference percentage at least the team's, when `flag` is 1: conf·tDen − big·flag ≥ tNum·cDen − big − base·tDen.
  const confAtLeast = (name: string, i: number, flag: string) => {
    const cDen = 2 * confAll(i);
    const cBase = 2 * s.cw[i]! + s.ct[i]!;
    const big = cDen * tConfDen + 10;
    rows.push(row(name, sum(add(new Map(), confPoints.get(i)!, tConfDen), term(flag, -big)), '>=', tConfNum * cDen - big - cBase * tConfDen));
  };
  // Club i's conference percentage below the team's (strictly, `strict`), unless `relax` (a sum of 0/1 flags) is
  // positive: conf·tDen + big·(active − 1) − big·relax ≤ tNum·cDen − base·tDen (− 1 when strict).
  const confAtMost = (name: string, i: number, active: Linear, activeCount: number, relax: Linear, strict: boolean) => {
    const cDen = 2 * confAll(i);
    const cBase = 2 * s.cw[i]! + s.ct[i]!;
    const big = cDen * tConfDen + 10;
    const lin = sum(add(new Map(), confPoints.get(i)!, tConfDen), add(new Map(), active, big), add(new Map(), relax, -big));
    rows.push(row(name, lin, '<=', tConfNum * cDen - (strict ? 1 : 0) + big * activeCount - cBase * tConfDen));
  };
  // Within division d, the clubs of `level` at the team's percentage (`eq` flags; the team itself, if listed, is
  // level by definition): for every set of them that is exactly the level set, the winner `w` (when `winnerFlag` is
  // 1, or always without one) has at least every other club's head-to-head percentage among them, and for two clubs
  // with the same, at least the other's division record.
  const divisionOrder = (label: string, level: readonly number[], winners: readonly number[], winnerFlag: ((w: number) => string) | null) => {
    if (!divH2h || level.length > 5) return;
    const eqFlag = (x: number) => (x === team ? null : `eq_${x}`);
    for (let mask = 1; mask < 1 << level.length; mask++) {
      const set = level.filter((_, b) => (mask & (1 << b)) !== 0);
      if (set.length < 2) continue;
      if (level.includes(team) && !set.includes(team)) continue;
      const out = level.filter((_, b) => (mask & (1 << b)) === 0);
      const records = new Map(set.map((x) => [x, h2h(x, set)]));
      if (![...records.values()].every((r) => r.den > 0)) continue;
      for (const w of winners) {
        if (!set.includes(w)) continue;
        const rw = records.get(w)!;
        // Active when every club of `set` is level, none of `out` is, and w is the winner.
        const active: Linear = new Map();
        let count = 0;
        for (const x of set) {
          const f = eqFlag(x);
          if (f) {
            add(active, term(f, 1));
            count++;
          }
        }
        for (const y of out) {
          const f = eqFlag(y);
          if (f) add(active, term(f, -1));
        }
        if (winnerFlag) {
          add(active, term(winnerFlag(w), 1));
          count++;
        }
        for (const j of set) {
          if (j === w) continue;
          const rj = records.get(j)!;
          const big = rw.den * rj.den + 10;
          // rw·dj − rj·dw ≥ 0 when active: open_w·dj − open_j·dw − big·active ≥ base_j·dw − base_w·dj − big·count.
          const lin = sum(add(new Map(), rw.open, rj.den), add(new Map(), rj.open, -rw.den), add(new Map(), active, -big));
          rows.push(row(`${label}h_${mask}_${w}_${j}`, lin, '>=', rj.base * rw.den - rw.base * rj.den - big * count));
          if (divRecordNext && set.length === 2 && divAll(w) > 0 && divAll(j) > 0) {
            // Two clubs: head-to-head, then division record, common games and conference record in turn, each binding
            // only when the ones before are level. In an active set th is 1 exactly when w is strictly ahead of j at
            // head-to-head, and td and tc likewise at division record and common games when the steps before are level.
            const th = `${label}th_${mask}_${w}_${j}`;
            binary(th);
            const hDiff = sum(add(new Map(), rw.open, rj.den), add(new Map(), rj.open, -rw.den));
            const hBaseRhs = rj.base * rw.den - rw.base * rj.den;
            // th is 1 when w is strictly ahead at head-to-head, and 0 when they're level in an active set.
            rows.push(row(`${th}_hi`, sum(hDiff, term(th, -big)), '<=', hBaseRhs));
            rows.push(row(`${th}_lo`, sum(hDiff, term(th, -1), add(new Map(), active, -big)), '>=', hBaseRhs - big * count));
            const dDenW = 2 * divAll(w);
            const dDenJ = 2 * divAll(j);
            const dw = 2 * s.dw[w]! + s.dt[w]!;
            const dj = 2 * s.dw[j]! + s.dt[j]!;
            const bigD = dDenW * dDenJ + 10;
            const dDiff = sum(add(new Map(), divPoints.get(w)!, dDenJ), add(new Map(), divPoints.get(j)!, -dDenW));
            const dBaseRhs = dj * dDenW - dw * dDenJ;
            // Level at head-to-head: w has at least j's division record.
            rows.push(row(`${label}d_${mask}_${w}_${j}`, sum(dDiff, term(th, bigD), add(new Map(), active, -bigD)), '>=', dBaseRhs - bigD * count));

            if (divCommonThird) {
              const opsW = oppSet(w);
              const opsJ = oppSet(j);
              const commonOps = new Set([...opsW].filter((o) => opsJ.has(o)));
              const cw = commonRec(w, commonOps);
              const cj = commonRec(j, commonOps);
              if (cw.den > 0 && cj.den > 0) {
                const td = `${label}td_${mask}_${w}_${j}`;
                binary(td);
                rows.push(row(`${td}_hi`, sum(dDiff, term(td, -bigD)), '<=', dBaseRhs));
                rows.push(row(`${td}_lo`, sum(dDiff, term(td, -1), term(th, bigD), add(new Map(), active, -bigD)), '>=', dBaseRhs - bigD * count));
                const bigC = cw.den * cj.den + 10;
                const cDiff = sum(add(new Map(), cw.open, cj.den), add(new Map(), cj.open, -cw.den));
                const cBaseRhs = cj.base * cw.den - cw.base * cj.den;
                rows.push(
                  row(`${label}c_${mask}_${w}_${j}`, sum(cDiff, term(th, bigC), term(td, bigC), add(new Map(), active, -bigC)), '>=', cBaseRhs - bigC * count),
                );
                if (divConfFourth && confAll(w) > 0 && confAll(j) > 0) {
                  const tc = `${label}tc_${mask}_${w}_${j}`;
                  binary(tc);
                  rows.push(row(`${tc}_hi`, sum(cDiff, term(tc, -bigC)), '<=', cBaseRhs));
                  rows.push(row(`${tc}_lo`, sum(cDiff, term(tc, -1), term(th, bigC), term(td, bigC), add(new Map(), active, -bigC)), '>=', cBaseRhs - bigC * count));
                  const kDenW = 2 * confAll(w);
                  const kDenJ = 2 * confAll(j);
                  const kw = 2 * s.cw[w]! + s.ct[w]!;
                  const kj = 2 * s.cw[j]! + s.ct[j]!;
                  const bigK = kDenW * kDenJ + 10;
                  const kDiff = sum(add(new Map(), confPoints.get(w)!, kDenJ), add(new Map(), confPoints.get(j)!, -kDenW));
                  rows.push(
                    row(
                      `${label}k_${mask}_${w}_${j}`,
                      sum(kDiff, term(th, bigK), term(td, bigK), term(tc, bigK), add(new Map(), active, -bigK)),
                      '>=',
                      kj * kDenW - kw * kDenJ - bigK * count,
                    ),
                  );
                }
              }
            }
          }
          if (divRecordNext && set.length >= 3 && set.every((x) => divAll(x) > 0)) {
            // Three or more clubs: when none drops out at head-to-head, division record comes next, so w has at least
            // j's. anyDrop is 1 when w is strictly ahead of some club of the set (the head-to-head rows have it at least
            // level with each, so their sum is 0 only when all are level).
            const anyDrop = `${label}ad_${mask}_${w}`;
            if (!binaries.has(anyDrop)) {
              binary(anyDrop);
              let sumMax = 0;
              let sumRhs = 0;
              const sumOpen: Linear = new Map();
              for (const q of set) {
                if (q === w) continue;
                const rq = records.get(q)!;
                sumMax += rw.den * rq.den;
                add(sumOpen, rw.open, rq.den);
                add(sumOpen, rq.open, -rw.den);
                sumRhs += rq.base * rw.den - rw.base * rq.den;
              }
              const bigS = sumMax + 10;
              rows.push(row(`${anyDrop}_hi`, sum(sumOpen, term(anyDrop, -bigS)), '<=', sumRhs));
              rows.push(row(`${anyDrop}_lo`, sum(sumOpen, term(anyDrop, -1), add(new Map(), active, -bigS)), '>=', sumRhs - bigS * count));
            }
            const dDenW = 2 * divAll(w);
            const dDenJ = 2 * divAll(j);
            const dw = 2 * s.dw[w]! + s.dt[w]!;
            const dj = 2 * s.dw[j]! + s.dt[j]!;
            const bigD = dDenW * dDenJ + 10;
            rows.push(
              row(
                `${label}dm_${mask}_${w}_${j}`,
                sum(add(new Map(), divPoints.get(w)!, dDenJ), add(new Map(), divPoints.get(j)!, -dDenW), term(anyDrop, bigD), add(new Map(), active, -bigD)),
                '>=',
                dj * dDenW - dw * dDenJ - bigD * count,
              ),
            );
          }
          if (set.length === 3 || (full && set.length === 4)) {
            // Three or four clubs: when every club but w and j drops out at head-to-head (strictly behind w) and w and
            // j are level, the procedure restarts with the two (D79), so w is at least level with j in their own games,
            // then at division record, common games and conference record in turn.
            const dropped = set.filter((x) => x !== w && x !== j);
            const r2w = h2h(w, [w, j]);
            const r2j = h2h(j, [w, j]);
            const dropFlags: string[] = [];
            for (const kClub of dropped) {
              const rk = records.get(kClub)!;
              const kStays = `${label}ks_${mask}_${w}_${kClub}`;
              dropFlags.push(kStays);
              if (!binaries.has(kStays)) {
                binary(kStays);
                const bigK = rw.den * rk.den + 10;
                const kDiff = sum(add(new Map(), rw.open, rk.den), add(new Map(), rk.open, -rw.den));
                const kRhs = rk.base * rw.den - rw.base * rk.den;
                rows.push(row(`${kStays}_hi`, sum(kDiff, term(kStays, bigK)), '>=', 1 + kRhs));
                rows.push(row(`${kStays}_lo`, sum(kDiff, term(kStays, bigK), add(new Map(), active, bigK)), '<=', kRhs + bigK + bigK * count));
              }
            }
            if (r2w.den > 0 && r2j.den > 0) {
              const wBeatsJ = `${label}bj_${mask}_${w}_${j}`;
              binary(wBeatsJ);
              const bigJ = rw.den * rj.den + 10;
              const jDiff = sum(add(new Map(), rw.open, rj.den), add(new Map(), rj.open, -rw.den));
              const jRhs = rj.base * rw.den - rw.base * rj.den;
              rows.push(row(`${wBeatsJ}_hi`, sum(jDiff, term(wBeatsJ, -bigJ)), '<=', jRhs));
              rows.push(row(`${wBeatsJ}_lo`, sum(jDiff, term(wBeatsJ, -1), add(new Map(), active, -bigJ)), '>=', jRhs - bigJ * count));
              const big2 = r2w.den * r2j.den + 10;
              const r2Diff = sum(add(new Map(), r2w.open, r2j.den), add(new Map(), r2j.open, -r2w.den));
              const r2Rhs = r2j.base * r2w.den - r2w.base * r2j.den;
              const rel2 = [...dropFlags.map((f) => term(f, big2)), term(wBeatsJ, big2)];
              rows.push(row(`${label}r2h_${mask}_${w}_${j}`, sum(r2Diff, ...rel2, add(new Map(), active, -big2)), '>=', r2Rhs - big2 * count));
              if (divRecordNext && divAll(w) > 0 && divAll(j) > 0) {
                const wBeatsJ2 = `${label}bj2_${mask}_${w}_${j}`;
                binary(wBeatsJ2);
                rows.push(row(`${wBeatsJ2}_hi`, sum(r2Diff, term(wBeatsJ2, -big2)), '<=', r2Rhs));
                rows.push(row(`${wBeatsJ2}_lo`, sum(r2Diff, term(wBeatsJ2, -1), ...rel2, add(new Map(), active, -big2)), '>=', r2Rhs - big2 * count));
                const dDenW = 2 * divAll(w);
                const dDenJ = 2 * divAll(j);
                const dw = 2 * s.dw[w]! + s.dt[w]!;
                const dj = 2 * s.dw[j]! + s.dt[j]!;
                const bigD = dDenW * dDenJ + 10;
                const dDiff2 = sum(add(new Map(), divPoints.get(w)!, dDenJ), add(new Map(), divPoints.get(j)!, -dDenW));
                const dRhs2 = dj * dDenW - dw * dDenJ;
                const relD = [...dropFlags.map((f) => term(f, bigD)), term(wBeatsJ, bigD), term(wBeatsJ2, bigD)];
                rows.push(row(`${label}r2d_${mask}_${w}_${j}`, sum(dDiff2, ...relD, add(new Map(), active, -bigD)), '>=', dRhs2 - bigD * count));
                if (full && divCommonThird) {
                  const opsW = oppSet(w);
                  const opsJ = oppSet(j);
                  const commonOps = new Set([...opsW].filter((o) => opsJ.has(o)));
                  const cw = commonRec(w, commonOps);
                  const cj = commonRec(j, commonOps);
                  if (cw.den > 0 && cj.den > 0) {
                    const wBeatsJ2d = `${label}bj2d_${mask}_${w}_${j}`;
                    binary(wBeatsJ2d);
                    rows.push(row(`${wBeatsJ2d}_hi`, sum(dDiff2, term(wBeatsJ2d, -bigD)), '<=', dRhs2));
                    rows.push(row(`${wBeatsJ2d}_lo`, sum(dDiff2, term(wBeatsJ2d, -1), ...relD, add(new Map(), active, -bigD)), '>=', dRhs2 - bigD * count));
                    const bigC = cw.den * cj.den + 10;
                    const cDiff2 = sum(add(new Map(), cw.open, cj.den), add(new Map(), cj.open, -cw.den));
                    const cRhs2 = cj.base * cw.den - cw.base * cj.den;
                    const relC = [...dropFlags.map((f) => term(f, bigC)), term(wBeatsJ, bigC), term(wBeatsJ2, bigC), term(wBeatsJ2d, bigC)];
                    rows.push(row(`${label}r2c_${mask}_${w}_${j}`, sum(cDiff2, ...relC, add(new Map(), active, -bigC)), '>=', cRhs2 - bigC * count));
                    if (divConfFourth && confAll(w) > 0 && confAll(j) > 0) {
                      const wBeatsJ2c = `${label}bj2c_${mask}_${w}_${j}`;
                      binary(wBeatsJ2c);
                      rows.push(row(`${wBeatsJ2c}_hi`, sum(cDiff2, term(wBeatsJ2c, -bigC)), '<=', cRhs2));
                      rows.push(row(`${wBeatsJ2c}_lo`, sum(cDiff2, term(wBeatsJ2c, -1), ...relC, add(new Map(), active, -bigC)), '>=', cRhs2 - bigC * count));
                      const kDenW = 2 * confAll(w);
                      const kDenJ = 2 * confAll(j);
                      const kw = 2 * s.cw[w]! + s.ct[w]!;
                      const kj = 2 * s.cw[j]! + s.ct[j]!;
                      const bigCf = kDenW * kDenJ + 10;
                      const cfDiff2 = sum(add(new Map(), confPoints.get(w)!, kDenJ), add(new Map(), confPoints.get(j)!, -kDenW));
                      const relCf = [...dropFlags.map((f) => term(f, bigCf)), term(wBeatsJ, bigCf), term(wBeatsJ2, bigCf), term(wBeatsJ2d, bigCf), term(wBeatsJ2c, bigCf)];
                      rows.push(row(`${label}r2k_${mask}_${w}_${j}`, sum(cfDiff2, ...relCf, add(new Map(), active, -bigCf)), '>=', kj * kDenW - kw * kDenJ - bigCf * count));
                    }
                  }
                }
              }
            }
            // And when all are level at head-to-head (anyDrop 0), every club but w and j drops out at division record
            // and w and j are level there, the procedure restarts with the two: head-to-head in their own games, then
            // division record, common games and conference record in turn.
            if (full && divRecordNext && set.every((x) => divAll(x) > 0)) {
              const anyDrop = `${label}ad_${mask}_${w}`;
              const dDenW = 2 * divAll(w);
              const dDenJ = 2 * divAll(j);
              const dw = 2 * s.dw[w]! + s.dt[w]!;
              const dj = 2 * s.dw[j]! + s.dt[j]!;
              const dropDivFlags: string[] = [];
              for (const kClub of dropped) {
                const dDenK = 2 * divAll(kClub);
                const dk = 2 * s.dw[kClub]! + s.dt[kClub]!;
                const kdStays = `${label}kds_${mask}_${w}_${kClub}`;
                dropDivFlags.push(kdStays);
                if (!binaries.has(kdStays)) {
                  binary(kdStays);
                  const bigDk = dDenW * dDenK + 10;
                  const dkDiff = sum(add(new Map(), divPoints.get(w)!, dDenK), add(new Map(), divPoints.get(kClub)!, -dDenW));
                  const dkRhs = dk * dDenW - dw * dDenK;
                  rows.push(row(`${kdStays}_hi`, sum(dkDiff, term(kdStays, bigDk)), '>=', 1 + dkRhs));
                  rows.push(
                    row(
                      `${kdStays}_lo`,
                      sum(dkDiff, term(kdStays, bigDk), add(new Map(), active, bigDk), term(anyDrop, -bigDk)),
                      '<=',
                      dkRhs + bigDk + bigDk * count,
                    ),
                  );
                }
              }
              const wBeatsJd = `${label}bjd_${mask}_${w}_${j}`;
              binary(wBeatsJd);
              const bigDj = dDenW * dDenJ + 10;
              const djDiff = sum(add(new Map(), divPoints.get(w)!, dDenJ), add(new Map(), divPoints.get(j)!, -dDenW));
              const djRhs = dj * dDenW - dw * dDenJ;
              rows.push(row(`${wBeatsJd}_hi`, sum(djDiff, term(wBeatsJd, -bigDj)), '<=', djRhs));
              rows.push(row(`${wBeatsJd}_lo`, sum(djDiff, term(wBeatsJd, -1), term(anyDrop, bigDj), add(new Map(), active, -bigDj)), '>=', djRhs - bigDj * count));
              let h2Skip: string | null = null;
              if (r2w.den > 0 && r2j.den > 0) {
                const big2 = r2w.den * r2j.den + 10;
                const r2Diff = sum(add(new Map(), r2w.open, r2j.den), add(new Map(), r2j.open, -r2w.den));
                const r2Rhs = r2j.base * r2w.den - r2w.base * r2j.den;
                const rel2 = [term(anyDrop, big2), ...dropDivFlags.map((f) => term(f, big2)), term(wBeatsJd, big2)];
                rows.push(row(`${label}d2h_${mask}_${w}_${j}`, sum(r2Diff, ...rel2, add(new Map(), active, -big2)), '>=', r2Rhs - big2 * count));
                h2Skip = `${label}bjd2_${mask}_${w}_${j}`;
                binary(h2Skip);
                rows.push(row(`${h2Skip}_hi`, sum(r2Diff, term(h2Skip, -big2)), '<=', r2Rhs));
                rows.push(row(`${h2Skip}_lo`, sum(r2Diff, term(h2Skip, -1), ...rel2, add(new Map(), active, -big2)), '>=', r2Rhs - big2 * count));
              }
              if (divCommonThird) {
                const opsW = oppSet(w);
                const opsJ = oppSet(j);
                const commonOps = new Set([...opsW].filter((o) => opsJ.has(o)));
                const cw = commonRec(w, commonOps);
                const cj = commonRec(j, commonOps);
                if (cw.den > 0 && cj.den > 0) {
                  const bigC = cw.den * cj.den + 10;
                  const cDiff = sum(add(new Map(), cw.open, cj.den), add(new Map(), cj.open, -cw.den));
                  const cRhs = cj.base * cw.den - cw.base * cj.den;
                  const relC = [term(anyDrop, bigC), ...dropDivFlags.map((f) => term(f, bigC)), term(wBeatsJd, bigC), ...(h2Skip ? [term(h2Skip, bigC)] : [])];
                  rows.push(row(`${label}d2c_${mask}_${w}_${j}`, sum(cDiff, ...relC, add(new Map(), active, -bigC)), '>=', cRhs - bigC * count));
                  if (divConfFourth && confAll(w) > 0 && confAll(j) > 0) {
                    const cSkip = `${label}bjdc_${mask}_${w}_${j}`;
                    binary(cSkip);
                    rows.push(row(`${cSkip}_hi`, sum(cDiff, term(cSkip, -bigC)), '<=', cRhs));
                    rows.push(row(`${cSkip}_lo`, sum(cDiff, term(cSkip, -1), ...relC, add(new Map(), active, -bigC)), '>=', cRhs - bigC * count));
                    const kDenW = 2 * confAll(w);
                    const kDenJ = 2 * confAll(j);
                    const kw = 2 * s.cw[w]! + s.ct[w]!;
                    const kj = 2 * s.cw[j]! + s.ct[j]!;
                    const bigCf = kDenW * kDenJ + 10;
                    const cfDiff = sum(add(new Map(), confPoints.get(w)!, kDenJ), add(new Map(), confPoints.get(j)!, -kDenW));
                    const relCf = [
                      term(anyDrop, bigCf),
                      ...dropDivFlags.map((f) => term(f, bigCf)),
                      term(wBeatsJd, bigCf),
                      ...(h2Skip ? [term(h2Skip, bigCf)] : []),
                      term(cSkip, bigCf),
                    ];
                    rows.push(
                      row(`${label}d2k_${mask}_${w}_${j}`, sum(cfDiff, ...relCf, add(new Map(), active, -bigCf)), '>=', kj * kDenW - kw * kDenJ - bigCf * count),
                    );
                  }
                }
              }
            }
          }
        }
      }
    }
  };

  const levelCapable: number[] = [];
  if (target === 'top_seed') {
    // No rival above the team; eq_i for a rival exactly level.
    for (const i of rivals) {
      const gI = idx.teamGames[i]!.length;
      const most = Math.floor((tPts * gI) / tG);
      if (s.pctNum(i) > most) return { kind: 'impossible' };
      rows.push(row(`cap_${i}`, points.get(i)!, '<=', most - s.pctNum(i)));
      if ((tPts * gI) % tG === 0 && s.pctNum(i) + 2 * left(i) >= most) {
        levelCapable.push(i);
        binary(`eq_${i}`);
        const big = 2 * gI + 2;
        rows.push(row(`eqhi_${i}`, sum(points.get(i)!, term(`eq_${i}`, -1)), '<=', most - 1 - s.pctNum(i)));
        rows.push(row(`eqlo_${i}`, sum(points.get(i)!, term(`eq_${i}`, -big)), '>=', most - big - s.pctNum(i)));
      }
    }
    const withConf = wcConfAfterH2h && tConfDen > 0 && levelCapable.every((i) => confAll(i) > 0);
    // Division winners level with the team (dw_i), one per division with a level club. A seeding tie among them is
    // one round for the top seed: the team must come out first.
    const seeded: number[] = []; // level clubs that may be in that tie with conference record at least the team's
    for (const d of divisions) {
      const level = d === ownDiv ? [team, ...levelCapable.filter((i) => idx.divOf[i] === d)] : levelCapable.filter((i) => idx.divOf[i] === d);
      if (level.length === 0) continue;
      if (d !== ownDiv) {
        for (const i of level) {
          binary(`dw_${i}`);
          rows.push(row(`dwle_${i}`, sum(term(`dw_${i}`, 1), term(`eq_${i}`, -1)), '<=', 0));
          if (!withConf) continue;
          binary(`ceq_${i}`);
          confAtLeast(`ceqlo_${i}`, i, `ceq_${i}`);
          rows.push(row(`ceqdw_${i}`, sum(term(`ceq_${i}`, 1), term(`dw_${i}`, -1)), '<=', 0));
          seeded.push(i);
          // The team never beat a level division winner: it must be sure of at least its conference record.
          if (s.h2hW[team * n + i] === 0) confAtMost(`confcap_${i}`, i, term(`dw_${i}`, 1), 1, new Map(), false);
        }
        const winners = sum(...level.map((i) => term(`dw_${i}`, 1)));
        rows.push(row(`dwsum_${d}`, winners, '<=', 1));
        for (const j of level) rows.push(row(`dwcov_${d}_${j}`, sum(winners, term(`eq_${j}`, -1)), '>=', 0));
      }
      divisionOrder(`d${d}`, level, d === ownDiv ? [team] : level, d === ownDiv ? null : (w) => `dw_${w}`);
    }
    // A level division winner that beat the team: below it at conference record, unless a third such winner with at
    // least its record keeps the tie from coming down to the two (one that didn't beat the team, so it isn't swept;
    // and one the winner didn't surely beat, so the winner doesn't sweep).
    if (withConf) {
      // ceq_i is 1 whenever i is a level winner with at least the team's conference record (ceqlo and ceqdw have it
      // 0 otherwise), for the rows on common games below; once per club.
      const ceqHiEmitted = new Set<number>();
      const ensureCeqHi = (i: number) => {
        if (ceqHiEmitted.has(i)) return;
        ceqHiEmitted.add(i);
        const cDen = 2 * confAll(i);
        const cBase = 2 * s.cw[i]! + s.ct[i]!;
        const bigC = cDen * tConfDen + 10;
        rows.push(
          row(
            `ceqhi_${i}`,
            sum(add(new Map(), confPoints.get(i)!, tConfDen), term(`ceq_${i}`, -bigC), term(`dw_${i}`, bigC)),
            '<=',
            tConfNum * cDen - 1 + bigC - cBase * tConfDen,
          ),
        );
      };
      for (const i of seeded) {
        const d = idx.divOf[i]!;
        if (beatOnly(i, team)) {
          const notBeating = sum(...seeded.filter((z) => idx.divOf[z] !== d && !beatOnly(z, team)).map((z) => term(`ceq_${z}`, 1)));
          confAtMost(`swp1_${i}`, i, term(`dw_${i}`, 1), 1, notBeating, true);
          const notSwept = sum(...seeded.filter((z) => idx.divOf[z] !== d && !(beatOnly(i, z) && !openBetween(i, z))).map((z) => term(`ceq_${z}`, 1)));
          confAtMost(`swp2_${i}`, i, term(`dw_${i}`, 1), 1, notSwept, true);
        } else if (wcCommonMin4Third && s.h2hW[team * n + i] === 0) {
          // The team never beat i, a level winner with at least its conference record. Unless another division's
          // level winner has that record too, a tie the team comes out of first comes down to the two (i can't be
          // swept, and conference record keeps only them) and reaches common games, at least four each, where i has
          // at most the team's percentage.
          const opsT = oppSet(team);
          const opsI = oppSet(i);
          const commonOps = new Set([...opsT].filter((o) => opsI.has(o)));
          const ct = commonRec(team, commonOps);
          const ci = commonRec(i, commonOps);
          if (ct.den >= 8 && ci.den >= 8) {
            ensureCeqHi(i);
            const others = seeded.filter((z) => idx.divOf[z] !== d);
            const bigCom = ci.den * ct.den + 10;
            rows.push(
              row(
                `wccom2_${i}`,
                sum(
                  add(new Map(), ci.open, ct.den),
                  add(new Map(), ct.open, -ci.den),
                  term(`ceq_${i}`, bigCom),
                  ...others.map((z) => term(`ceq_${z}`, -bigCom)),
                ),
                '<=',
                ct.base * ci.den - ci.base * ct.den + bigCom,
              ),
            );
          }
        } else if (s.h2hW[team * n + i]! > 0) {
          // The team beat i, z is another division's level winner the team didn't beat in every game, and z didn't
          // beat i (if they still have an open game, relaxed when z wins it): no club of the three can sweep or be
          // swept, so the tie reaches conference record and i has at most the team's.
          for (const z of seeded) {
            if (idx.divOf[z] === d || beatOnly(team, z)) continue;
            if (s.h2hW[z * n + i]! > 0) continue;
            const zWinsI: Linear = new Map();
            for (const g of idx.teamGames[z]!) {
              if (s.result[g] !== UNPLAYED) continue;
              if (idx.home[g] !== i && idx.away[g] !== i) continue;
              const k = column.get(g)!;
              add(zWinsI, term(idx.home[g] === z ? `h${k}` : `a${k}`, 1));
            }
            confAtMost(`swp3c_${i}_${z}`, i, sum(term(`dw_${i}`, 1), term(`dw_${z}`, 1)), 2, zWinsI, false);
            // With the strength-of-victory rows, each one's flag for its conference record is exact (D84).
            if (sovOf) {
              ensureCeqHi(i);
              ensureCeqHi(z);
            }
          }
        }
        if (sovOf && s.h2hW[team * n + i] === 0) {
          ensureCeqHi(i);
          addSovRow('ts', i, term(`ceq_${i}`, 1), 1, seeded, d);
        }
      }
      // Two level winners of other divisions, i and z, both at the team's conference record, and no third one there:
      // their seeding tie with the team reaches common games (at least four each, over opponents common to the three)
      // unless a club sweeps or is swept, and the team needs at least each one's percentage (D79). Skipped when the
      // team beat both in every game (it sweeps) or one could be swept out; relaxed when an open game could make one.
      if (full && wcCommonMin4Third && wc.multiClub[2]?.id === 'common_games_min_4') {
        const opsT = oppSet(team);
        const openWins = (a: number, b: number): Linear => {
          const out: Linear = new Map();
          for (const g of idx.teamGames[a]!) {
            if (s.result[g] !== UNPLAYED) continue;
            if (idx.home[g] !== b && idx.away[g] !== b) continue;
            const k = column.get(g)!;
            add(out, term(idx.home[g] === a ? `h${k}` : `a${k}`, 1));
          }
          return out;
        };
        for (let a = 0; a < seeded.length; a++) {
          const i = seeded[a]!;
          const di = idx.divOf[i]!;
          const opsI = oppSet(i);
          for (let b = a + 1; b < seeded.length; b++) {
            const z = seeded[b]!;
            const dz = idx.divOf[z]!;
            if (dz === di) continue;
            if (beatOnly(team, i) && beatOnly(team, z)) continue;
            if (beatOnly(team, i) && s.h2hW[z * n + i]! > 0) continue;
            if (beatOnly(team, z) && s.h2hW[i * n + z]! > 0) continue;
            const opsZ = oppSet(z);
            const common3 = new Set([...opsT].filter((o) => opsI.has(o) && opsZ.has(o)));
            const ct = commonRec(team, common3);
            const ci = commonRec(i, common3);
            const cz = commonRec(z, common3);
            if (ct.den < 8 || ci.den < 8 || cz.den < 8) continue;
            ensureCeqHi(i);
            ensureCeqHi(z);
            const others = seeded.filter((u) => idx.divOf[u] !== di && idx.divOf[u] !== dz);
            const sweepRel: Linear = new Map();
            if (beatOnly(team, i)) add(sweepRel, openWins(z, i), 1);
            if (beatOnly(team, z)) add(sweepRel, openWins(i, z), 1);
            const bigI = ci.den * ct.den + 10;
            rows.push(
              row(
                `wccom3i_${i}_${z}`,
                sum(
                  add(new Map(), ci.open, ct.den),
                  add(new Map(), ct.open, -ci.den),
                  term(`ceq_${i}`, bigI),
                  term(`ceq_${z}`, bigI),
                  add(new Map(), sweepRel, -bigI),
                  ...others.map((u) => term(`ceq_${u}`, -bigI)),
                ),
                '<=',
                ct.base * ci.den - ci.base * ct.den + 2 * bigI,
              ),
            );
            const bigZ = cz.den * ct.den + 10;
            rows.push(
              row(
                `wccom3z_${i}_${z}`,
                sum(
                  add(new Map(), cz.open, ct.den),
                  add(new Map(), ct.open, -cz.den),
                  term(`ceq_${i}`, bigZ),
                  term(`ceq_${z}`, bigZ),
                  add(new Map(), sweepRel, -bigZ),
                  ...others.map((u) => term(`ceq_${u}`, -bigZ)),
                ),
                '<=',
                ct.base * cz.den - cz.base * ct.den + 2 * bigZ,
              ),
            );
          }
        }
      }
    }
  } else {
    // Playoffs. gt_i: above the team; cnt_i: ahead of it (above, or level and ranked ahead); eq_i: exactly level.
    const canCount: number[] = [];
    for (const i of rivals) {
      const gI = idx.teamGames[i]!.length;
      const p = s.pctNum(i);
      const limit = tPts * gI;
      const mostLevel = Math.floor(limit / tG);
      if (p + 2 * left(i) <= Math.ceil(limit / tG) - 1) continue;
      canCount.push(i);
      binary(`gt_${i}`, `cnt_${i}`);
      const big = 2 * gI + 4;
      const pts = points.get(i)!;
      rows.push(row(`gthi_${i}`, sum(pts, term(`gt_${i}`, -big)), '<=', mostLevel - p));
      rows.push(row(`gtlo_${i}`, sum(pts, term(`gt_${i}`, -big)), '>=', mostLevel + 1 - big - p));
      rows.push(row(`cgt_${i}`, sum(term(`cnt_${i}`, 1), term(`gt_${i}`, -1)), '>=', 0));
      if (limit % tG === 0 && p <= mostLevel && p + 2 * left(i) >= mostLevel) {
        levelCapable.push(i);
        binary(`eq_${i}`);
        rows.push(row(`eq1_${i}`, sum(pts, term(`eq_${i}`, -1), term(`gt_${i}`, -big)), '<=', mostLevel - 1 - p));
        rows.push(row(`eq2_${i}`, sum(pts, term(`eq_${i}`, -big)), '>=', mostLevel - big - p));
        rows.push(row(`eq3_${i}`, sum(term(`eq_${i}`, 1), term(`gt_${i}`, 1)), '<=', 1));
      }
    }
    // u_own: a club of the team's division is ahead, so it needs a wild card: the clubs ahead, less one division
    // winner per division with any, must leave one.
    binary('u_own');
    const ownAhead = canCount.filter((i) => idx.divOf[i] === ownDiv);
    if (ownAhead.length > 0) rows.push(row('uown', sum(...ownAhead.map((i) => term(`cnt_${i}`, 1)), term('u_own', -ownAhead.length)), '<=', 0));
    else rows.push(row('uown', term('u_own', 1), '=', 0));
    const hasAhead: Linear = new Map();
    for (const d of divisions) {
      const inD = canCount.filter((i) => idx.divOf[i] === d);
      if (inD.length === 0) continue;
      binary(`w_${d}`);
      add(hasAhead, term(`w_${d}`, 1));
      rows.push(row(`wd_${d}`, sum(term(`w_${d}`, 1), ...inD.map((i) => term(`cnt_${i}`, -1))), '<=', 0));
    }
    const bigG = canCount.length + 2;
    rows.push(row('goal', sum(...canCount.map((i) => term(`cnt_${i}`, 1)), add(new Map(), hasAhead, -1), term('u_own', bigG)), '<=', rules.format.wildCards - 1 + bigG));

    const withConf = wcConfAfterH2h && tConfDen > 0 && levelCapable.every((i) => confAll(i) > 0);
    // The team's division: ranked ahead of every level rival that isn't ahead of it, so first in the division's order.
    const ownLevel = levelCapable.filter((i) => idx.divOf[i] === ownDiv);
    if (divH2h && ownLevel.length <= 4) {
      const all = [team, ...ownLevel];
      for (let mask = 1; mask < 1 << all.length; mask++) {
        const set = all.filter((_, b) => (mask & (1 << b)) !== 0);
        if (set.length < 2 || !set.includes(team)) continue;
        const others = set.filter((x) => x !== team);
        const out = ownLevel.filter((x) => !set.includes(x));
        // Head-to-head applies only when every club of the set has games among them (Gemini's model checked only
        // the two compared, which a sweep of random schedules caught).
        if (set.some((x) => h2h(x, set).den === 0)) continue;
        const rt = h2h(team, set);
        for (const r of others) {
          const rr = h2h(r, set);
          const big = rr.den * rt.den + 10;
          // Active when every club of the set is level, none of `out` is, and none of the set is ahead of the team.
          const active = sum(...others.map((x) => term(`eq_${x}`, 1)), ...out.map((y) => term(`eq_${y}`, -1)), ...others.map((x) => term(`cnt_${x}`, -1)));
          const lin = sum(add(new Map(), rr.open, rt.den), add(new Map(), rt.open, -rr.den), add(new Map(), active, big));
          rows.push(row(`ownh_${mask}_${r}`, lin, '<=', rt.base * rr.den - rr.base * rt.den + others.length * big));
          if (divRecordNext && set.length === 2 && divAll(r) > 0 && divAll(team) > 0) {
            // Two clubs, a rival r and the team: head-to-head, then division record, common games and conference
            // record in turn.
            const th = `ownth_${r}`;
            binary(th);
            const hDiff = sum(add(new Map(), rt.open, rr.den), add(new Map(), rr.open, -rt.den));
            const hBaseRhs = rr.base * rt.den - rt.base * rr.den;
            // th is 1 when the team is strictly ahead of r at head-to-head, and 0 when they're level in an active set.
            rows.push(row(`${th}_hi`, sum(hDiff, term(th, -big)), '<=', hBaseRhs));
            rows.push(row(`${th}_lo`, sum(hDiff, term(th, -1), add(new Map(), active, -big)), '>=', hBaseRhs - big * others.length));
            const dDenR = 2 * divAll(r);
            const dDenT = 2 * divAll(team);
            const dr = 2 * s.dw[r]! + s.dt[r]!;
            const dt = 2 * s.dw[team]! + s.dt[team]!;
            const bigD = dDenR * dDenT + 10;
            // Level at head-to-head: r has at most the team's division record.
            rows.push(row(`own2d_${r}`, sum(add(new Map(), divPoints.get(r)!, dDenT), term(th, -bigD), add(new Map(), active, bigD)), '<=', dt * dDenR - dr * dDenT + bigD * others.length));
            if (divCommonThird) {
              const opsR = oppSet(r);
              const opsT = oppSet(team);
              const commonOps = new Set([...opsR].filter((o) => opsT.has(o)));
              const cr = commonRec(r, commonOps);
              const ct = commonRec(team, commonOps);
              if (cr.den > 0 && ct.den > 0) {
                const td = `owntd_${r}`;
                binary(td);
                const dDiffT = add(new Map(), divPoints.get(r)!, -dDenT); // the team's games are set, so only r's are open
                const dRhsT = dr * dDenT - dt * dDenR;
                rows.push(row(`${td}_hi`, sum(dDiffT, term(td, -bigD)), '<=', dRhsT));
                rows.push(row(`${td}_lo`, sum(dDiffT, term(td, -1), term(th, bigD), add(new Map(), active, -bigD)), '>=', dRhsT - bigD * others.length));
                const bigC = cr.den * ct.den + 10;
                const cDiff = sum(add(new Map(), cr.open, ct.den), add(new Map(), ct.open, -cr.den));
                const cBaseRhs = ct.base * cr.den - cr.base * ct.den;
                rows.push(row(`own2c_${r}`, sum(cDiff, term(th, -bigC), term(td, -bigC), add(new Map(), active, bigC)), '<=', cBaseRhs + bigC * others.length));
                if (divConfFourth && confAll(r) > 0 && confAll(team) > 0) {
                  const tc = `owntc_${r}`;
                  binary(tc);
                  const cDiffT = sum(add(new Map(), ct.open, cr.den), add(new Map(), cr.open, -ct.den));
                  const cRhsT = cr.base * ct.den - ct.base * cr.den;
                  rows.push(row(`${tc}_hi`, sum(cDiffT, term(tc, -bigC)), '<=', cRhsT));
                  rows.push(row(`${tc}_lo`, sum(cDiffT, term(tc, -1), term(th, bigC), term(td, bigC), add(new Map(), active, -bigC)), '>=', cRhsT - bigC * others.length));
                  const kDenR = 2 * confAll(r);
                  const kDenT = 2 * confAll(team);
                  const kr = 2 * s.cw[r]! + s.ct[r]!;
                  const kt = 2 * s.cw[team]! + s.ct[team]!;
                  const bigK = kDenR * kDenT + 10;
                  rows.push(
                    row(
                      `own2k_${r}`,
                      sum(add(new Map(), confPoints.get(r)!, kDenT), term(th, -bigK), term(td, -bigK), term(tc, -bigK), add(new Map(), active, bigK)),
                      '<=',
                      kt * kDenR - kr * kDenT + bigK * others.length,
                    ),
                  );
                }
              }
            }
          }
          // Three or more clubs level at head-to-head (anyDrop 0) go to division record: r has at most the team's (D79).
          if (full && divRecordNext && set.length >= 3 && set.every((x) => divAll(x) > 0)) {
            const anyDrop = `ownad_${mask}`;
            if (!binaries.has(anyDrop)) {
              binary(anyDrop);
              let sumMax = 0;
              let sumRhs = 0;
              const sumOpen: Linear = new Map();
              for (const q of others) {
                const rq = h2h(q, set);
                sumMax += rt.den * rq.den;
                add(sumOpen, rt.open, rq.den);
                add(sumOpen, rq.open, -rt.den);
                sumRhs += rq.base * rt.den - rt.base * rq.den;
              }
              const bigS = sumMax + 10;
              rows.push(row(`${anyDrop}_hi`, sum(sumOpen, term(anyDrop, -bigS)), '<=', sumRhs));
              rows.push(row(`${anyDrop}_lo`, sum(sumOpen, term(anyDrop, -1), add(new Map(), active, -bigS)), '>=', sumRhs - bigS * others.length));
            }
            const dDenR = 2 * divAll(r);
            const dDenT = 2 * divAll(team);
            const dr = 2 * s.dw[r]! + s.dt[r]!;
            const dt = 2 * s.dw[team]! + s.dt[team]!;
            const bigD = dDenR * dDenT + 10;
            rows.push(
              row(
                `owndm_${mask}_${r}`,
                sum(add(new Map(), divPoints.get(r)!, dDenT), term(anyDrop, -bigD), add(new Map(), active, bigD)),
                '<=',
                dt * dDenR - dr * dDenT + bigD * others.length,
              ),
            );
            // And level at division record too (anyDivDrop 0; in an active set with anyDrop 0 it is 1 exactly when
            // the team is strictly ahead of some club there, and otherwise free), they go on to common games, over
            // the opponents all of them played: r has at most the team's (D83).
            if (divCommonThird) {
              const opponents = set.map((x) => oppSet(x));
              const commonAll = new Set([...opponents[0]!].filter((o) => opponents.every((ops) => ops.has(o))));
              const ct = commonRec(team, commonAll);
              const cr = commonRec(r, commonAll);
              if (set.every((x) => commonRec(x, commonAll).den > 0)) {
                const anyDivDrop = `ownadd_${mask}`;
                if (!binaries.has(anyDivDrop)) {
                  binary(anyDivDrop);
                  let sumMax = 0;
                  let sumRhs = 0;
                  const sumOpen: Linear = new Map();
                  for (const q of others) {
                    const dDenQ = 2 * divAll(q);
                    const dq = 2 * s.dw[q]! + s.dt[q]!;
                    sumMax += dDenT * dDenQ;
                    add(sumOpen, divPoints.get(q)!, -dDenT);
                    sumRhs += dq * dDenT - dt * dDenQ;
                  }
                  const bigS = sumMax + 10;
                  rows.push(row(`${anyDivDrop}_hi`, sum(sumOpen, term(anyDivDrop, -bigS)), '<=', sumRhs));
                  rows.push(
                    row(`${anyDivDrop}_lo`, sum(sumOpen, term(anyDivDrop, -1), term(anyDrop, bigS), add(new Map(), active, -bigS)), '>=', sumRhs - bigS * others.length),
                  );
                }
                const bigC = cr.den * ct.den + 10;
                rows.push(
                  row(
                    `owncm_${mask}_${r}`,
                    sum(add(new Map(), cr.open, ct.den), add(new Map(), ct.open, -cr.den), term(anyDrop, -bigC), term(anyDivDrop, -bigC), add(new Map(), active, bigC)),
                    '<=',
                    ct.base * cr.den - cr.base * ct.den + bigC * others.length,
                  ),
                );
              }
            }
          }
        }
      }
    }

    // Other divisions. hgt_d: a club of d above the team. rep_i: d's first among its level clubs (its winner when
    // none is above). wc2_i: the next, when rep is the winner. wcr_i: d's club in a wild-card tie at the team's
    // percentage, when the team is in one (rep when a club above won d, else wc2).
    const pooled: number[] = []; // level clubs outside the division winners with conference record at least the team's
    for (const d of divisions) {
      if (d === ownDiv) continue;
      const level = levelCapable.filter((i) => idx.divOf[i] === d);
      if (level.length === 0) continue;
      const inD = canCount.filter((i) => idx.divOf[i] === d);
      binary(`hgt_${d}`);
      rows.push(row(`hgtlo_${d}`, sum(term(`hgt_${d}`, 1), ...inD.map((i) => term(`gt_${i}`, -1))), '<=', 0));
      for (const j of inD) rows.push(row(`hgthi_${d}_${j}`, sum(term(`hgt_${d}`, 1), term(`gt_${j}`, -1)), '>=', 0));
      for (const i of level) {
        binary(`rep_${i}`, `wc2_${i}`, `wcr_${i}`, `ceq_${i}`);
        rows.push(row(`reple_${i}`, sum(term(`rep_${i}`, 1), term(`eq_${i}`, -1)), '<=', 0));
        rows.push(row(`wc2le_${i}`, sum(term(`wc2_${i}`, 1), term(`eq_${i}`, -1)), '<=', 0));
        rows.push(row(`wc2disj_${i}`, sum(term(`wc2_${i}`, 1), term(`rep_${i}`, 1)), '<=', 1));
        rows.push(row(`wc2nogt_${i}`, sum(term(`wc2_${i}`, 1), term(`hgt_${d}`, 1)), '<=', 1));
        // A level winner of d counts (it's then one of the division winners taken off).
        rows.push(row(`divwin_${i}`, sum(term(`cnt_${i}`, 1), term(`rep_${i}`, -1), term(`hgt_${d}`, 1)), '>=', 0));
        rows.push(row(`wcr1_${i}`, sum(term(`wcr_${i}`, 1), term(`rep_${i}`, -1), term(`hgt_${d}`, -1)), '>=', -1));
        rows.push(row(`wcr2_${i}`, sum(term(`wcr_${i}`, 1), term(`wc2_${i}`, -1)), '>=', 0));
        rows.push(row(`wcr3_${i}`, sum(term(`wcr_${i}`, 1), term(`rep_${i}`, -1), term(`wc2_${i}`, -1)), '<=', 0));
        rows.push(row(`wcr4_${i}`, sum(term(`wcr_${i}`, 1), term(`hgt_${d}`, -1), term(`wc2_${i}`, -1)), '<=', 0));
        // ceq_i: i, level and not d's winner, has at least the team's conference record. Any such club can be in a
        // later round's tie (the fix above), not only d's first representative; but not one counted ahead of the team,
        // nor one whose division's first club in the tie is still unpicked then (D84).
        rows.push(row(`ceqlv_${i}`, sum(term(`ceq_${i}`, 1), term(`eq_${i}`, -1)), '<=', 0));
        rows.push(row(`ceqpool_${i}`, sum(term(`ceq_${i}`, 1), term(`rep_${i}`, 1), term(`hgt_${d}`, -1)), '<=', 1));
        rows.push(row(`ceqcnt_${i}`, sum(term(`ceq_${i}`, 1), term(`cnt_${i}`, 1)), '<=', 1));
        for (const r of level) {
          if (r !== i) rows.push(row(`ceqord_${i}_${r}`, sum(term(`ceq_${i}`, 1), term(`wcr_${r}`, 1), term(`cnt_${r}`, -1)), '<=', 1));
        }
        if (!withConf) continue;
        confAtLeast(`ceqlo_${i}`, i, `ceq_${i}`);
        pooled.push(i);
        // The team never beat d's club in its tie and that club isn't ahead: the team at least its conference record.
        if (s.h2hW[team * n + i] === 0) confAtMost(`wcrconf_${i}`, i, sum(term(`wcr_${i}`, 1), term(`cnt_${i}`, -1)), 1, new Map(), false);
      }
      const reps = sum(...level.map((i) => term(`rep_${i}`, 1)));
      const nexts = sum(...level.map((i) => term(`wc2_${i}`, 1)));
      rows.push(row(`repsum_${d}`, reps, '<=', 1));
      rows.push(row(`wc2sum_${d}`, nexts, '<=', 1));
      for (const j of level) {
        rows.push(row(`repcov_${d}_${j}`, sum(reps, term(`eq_${j}`, -1)), '>=', 0));
        rows.push(row(`wc2cov_${d}_${j}`, sum(nexts, term(`hgt_${d}`, 1), term(`rep_${j}`, 1), term(`eq_${j}`, -1)), '>=', 0));
      }
      if (level.length <= 4) divisionOrder(`r${d}`, level, level, (w) => `rep_${w}`);
    }
    // d's club in the team's tie that beat the team and isn't ahead of it: below it at conference record, unless a
    // third club with at least its record keeps the tie from coming down to the two (as for the top seed).
    if (withConf) {
      // ceq_i is 1 whenever i is d's first club in the team's tie, not ahead of it, with at least its conference record
      // (ceqlo has it 0 otherwise), for the rows on common games and strength of victory below; once per club (D84).
      const ceqHiEmitted = new Set<number>();
      const ensureCeqHi = (i: number) => {
        if (ceqHiEmitted.has(i)) return;
        ceqHiEmitted.add(i);
        const cDen = 2 * confAll(i);
        const cBase = 2 * s.cw[i]! + s.ct[i]!;
        const bigC = cDen * tConfDen + 10;
        rows.push(
          row(
            `ceqhi_${i}`,
            sum(add(new Map(), confPoints.get(i)!, tConfDen), term(`ceq_${i}`, -bigC), term(`wcr_${i}`, bigC), term(`cnt_${i}`, -bigC)),
            '<=',
            tConfNum * cDen - 1 + bigC - cBase * tConfDen,
          ),
        );
      };
      for (const i of pooled) {
        const d = idx.divOf[i]!;
        if (beatOnly(i, team)) {
          const active = sum(term(`wcr_${i}`, 1), term(`cnt_${i}`, -1));
          const notBeating = sum(...pooled.filter((z) => idx.divOf[z] !== d && !beatOnly(z, team)).map((z) => term(`ceq_${z}`, 1)));
          confAtMost(`swp1_${i}`, i, active, 1, notBeating, true);
          const notSwept = sum(...pooled.filter((z) => idx.divOf[z] !== d && !(beatOnly(i, z) && !openBetween(i, z))).map((z) => term(`ceq_${z}`, 1)));
          confAtMost(`swp2_${i}`, i, active, 1, notSwept, true);
        } else if (wcCommonMin4Third && s.h2hW[team * n + i] === 0) {
          // d's first club in the team's tie, not ahead of it, at least its conference record, never beaten by it and
          // not beating it in every game, and no other club of another division in the tie with at least its record:
          // the tie comes down to the two at conference record, and the team needs at least i's percentage in their
          // common games (at least four each). As for the top seed (D84).
          const opsT = oppSet(team);
          const opsI = oppSet(i);
          const commonOps = new Set([...opsT].filter((o) => opsI.has(o)));
          const ct = commonRec(team, commonOps);
          const ci = commonRec(i, commonOps);
          if (ct.den >= 8 && ci.den >= 8) {
            ensureCeqHi(i);
            const others = pooled.filter((z) => idx.divOf[z] !== d);
            const bigCom = ci.den * ct.den + 10;
            const active2 = sum(term(`wcr_${i}`, 1), term(`cnt_${i}`, -1), term(`ceq_${i}`, 1));
            rows.push(
              row(
                `wccom2_${i}`,
                sum(
                  add(new Map(), ci.open, ct.den),
                  add(new Map(), ct.open, -ci.den),
                  add(new Map(), active2, bigCom),
                  ...others.map((z) => term(`ceq_${z}`, -bigCom)),
                ),
                '<=',
                ct.base * ci.den - ci.base * ct.den + 2 * bigCom,
              ),
            );
          }
        }
        // The team beat i, and z, another division's club in the team's tie and not ahead of it, is one the team
        // didn't beat in every game and that didn't beat i (relaxed when z wins an open game against i): no club of
        // the three can sweep or be swept, so the tie reaches conference record and i has at most the team's.
        if (s.h2hW[team * n + i]! > 0) {
          for (const z of pooled) {
            if (idx.divOf[z] === d || beatOnly(team, z)) continue;
            if (s.h2hW[z * n + i]! > 0) continue;
            const zWinsI: Linear = new Map();
            for (const g of idx.teamGames[z]!) {
              if (s.result[g] !== UNPLAYED) continue;
              if (idx.home[g] !== i && idx.away[g] !== i) continue;
              const k = column.get(g)!;
              add(zWinsI, term(idx.home[g] === z ? `h${k}` : `a${k}`, 1));
            }
            const active3 = sum(term(`wcr_${i}`, 1), term(`cnt_${i}`, -1), term(`wcr_${z}`, 1), term(`cnt_${z}`, -1));
            confAtMost(`swp3c_${i}_${z}`, i, active3, 2, zWinsI, false);
            // With the strength-of-victory rows, each one's flag for its conference record is exact (D84).
            if (sovOf) {
              ensureCeqHi(i);
              ensureCeqHi(z);
            }
          }
        }
        if (sovOf && s.h2hW[team * n + i] === 0) {
          ensureCeqHi(i);
          addSovRow('wc', i, sum(term(`wcr_${i}`, 1), term(`cnt_${i}`, -1), term(`ceq_${i}`, 1)), 2, pooled, d);
        }
      }
      // Two clubs of other divisions, i and z, each its division's first in the team's tie, not ahead of it, with at
      // least its conference record, and no third club of another division there: the three reach common games
      // (at least four each, over opponents common to the three) unless a club sweeps or is swept, and the team needs
      // at least each one's percentage. Skipped when the team beat both in every game or one could be swept out;
      // relaxed when an open game could make one. As for the top seed (D84); with the larger program or the one with
      // strength of victory.
      if ((full || withSov) && wcCommonMin4Third && wc.multiClub[2]?.id === 'common_games_min_4') {
        const opsT = oppSet(team);
        const openWins = (a: number, b: number): Linear => {
          const out: Linear = new Map();
          for (const g of idx.teamGames[a]!) {
            if (s.result[g] !== UNPLAYED) continue;
            if (idx.home[g] !== b && idx.away[g] !== b) continue;
            const k = column.get(g)!;
            add(out, term(idx.home[g] === a ? `h${k}` : `a${k}`, 1));
          }
          return out;
        };
        for (let a = 0; a < pooled.length; a++) {
          const i = pooled[a]!;
          const di = idx.divOf[i]!;
          const opsI = oppSet(i);
          for (let b = a + 1; b < pooled.length; b++) {
            const z = pooled[b]!;
            const dz = idx.divOf[z]!;
            if (dz === di) continue;
            if (beatOnly(team, i) && beatOnly(team, z)) continue;
            if (beatOnly(team, i) && s.h2hW[z * n + i]! > 0) continue;
            if (beatOnly(team, z) && s.h2hW[i * n + z]! > 0) continue;
            const opsZ = oppSet(z);
            const common3 = new Set([...opsT].filter((o) => opsI.has(o) && opsZ.has(o)));
            const ct = commonRec(team, common3);
            const ci = commonRec(i, common3);
            const cz = commonRec(z, common3);
            if (ct.den < 8 || ci.den < 8 || cz.den < 8) continue;
            ensureCeqHi(i);
            ensureCeqHi(z);
            const others = pooled.filter((u) => idx.divOf[u] !== di && idx.divOf[u] !== dz);
            const sweepRel: Linear = new Map();
            if (beatOnly(team, i)) add(sweepRel, openWins(z, i), 1);
            if (beatOnly(team, z)) add(sweepRel, openWins(i, z), 1);
            const actIZ = sum(term(`wcr_${i}`, 1), term(`cnt_${i}`, -1), term(`ceq_${i}`, 1), term(`wcr_${z}`, 1), term(`cnt_${z}`, -1), term(`ceq_${z}`, 1));
            const bigI = ci.den * ct.den + 10;
            rows.push(
              row(
                `pwccom3i_${i}_${z}`,
                sum(
                  add(new Map(), ci.open, ct.den),
                  add(new Map(), ct.open, -ci.den),
                  add(new Map(), actIZ, bigI),
                  add(new Map(), sweepRel, -bigI),
                  ...others.map((u) => term(`ceq_${u}`, -bigI)),
                ),
                '<=',
                ct.base * ci.den - ci.base * ct.den + 4 * bigI,
              ),
            );
            const bigZ = cz.den * ct.den + 10;
            rows.push(
              row(
                `pwccom3z_${i}_${z}`,
                sum(
                  add(new Map(), cz.open, ct.den),
                  add(new Map(), ct.open, -cz.den),
                  add(new Map(), actIZ, bigZ),
                  add(new Map(), sweepRel, -bigZ),
                  ...others.map((u) => term(`ceq_${u}`, -bigZ)),
                ),
                '<=',
                ct.base * cz.den - cz.base * ct.den + 4 * bigZ,
              ),
            );
          }
        }
      }
    }
  }

  const lp = ['Minimize', ' obj: 0 z0', 'Subject To', ...rows.map((r) => ` ${r}`), 'Bounds', ...bounds.map((b) => ` ${b}`), 'Binary', ` ${[...binaries].join(' ')}`, 'End', ''].join('\n');
  return { kind: 'model', lp, games };
}

/**
 * The clinch question's integer program (D78), the counterpart of `eliminationModel`: it holds only conditions every
 * completion in which the team misses the target meets, with the team losing out (as the search has it: a worse
 * result for the team loses no completion in which it misses). No solution, with presolve on and with it off, proves
 * the team has clinched; a solution is a candidate, which the exact search judges. From Gemini's round-4 research.
 *
 * The team misses the division when a club of its division is above it, or level and first in the division order. It
 * misses the top seed when it misses the division, a club of another division is above it, or a level division winner
 * comes out of the seeding tie ahead of it. It misses the playoffs when it misses the division and clubs ahead of it,
 * outside the division winners, take every wild card.
 */
export function clinchModel(idx: SeasonIndex, base: SeasonState, rules: RulesModule, team: number, target: ClinchTarget): EliminationModel {
  if (target !== 'playoffs' && target !== 'top_seed' && target !== 'division') return null;
  const s = new SeasonState(idx);
  s.copyFrom(base);
  for (const g of idx.teamGames[team]!) {
    if (s.result[g] === UNPLAYED) s.apply(g, idx.home[g] === team ? AWAY_WIN : HOME_WIN);
  }
  const n = s.n;
  const tPts = s.pctNum(team);
  const tG = idx.teamGames[team]!.length;
  if (tG === 0) return null;
  const conf = idx.confOf[team]!;
  const ownDiv = idx.divOf[team]!;
  const confTeams = idx.confTeams[conf]!;
  const rivals = confTeams.filter((i) => i !== team && (target !== 'division' || idx.divOf[i] === ownDiv));
  if (rivals.some((i) => idx.teamGames[i]!.length === 0)) return null;

  const { twoClub, multiClub } = rules.division;
  const divH2h = twoClub[0]?.id === 'head_to_head' && multiClub[0]?.id === 'head_to_head';
  const divRecordNext = divH2h && twoClub[1]?.id === 'division_record' && multiClub[1]?.id === 'division_record';
  const divCommonThird = divRecordNext && twoClub[2]?.id === 'common_games' && multiClub[2]?.id === 'common_games';
  const divConfFourth = divCommonThird && twoClub[3]?.id === 'conference_record' && multiClub[3]?.id === 'conference_record';
  const wc = rules.wildCard;
  const wcConfAfterH2h =
    wc.pruneToDivisionLeaders &&
    wc.twoClub[0]?.id === 'head_to_head' &&
    wc.twoClub[1]?.id === 'conference_record' &&
    wc.multiClub[0]?.id === 'head_to_head_sweep' &&
    wc.multiClub[1]?.id === 'conference_record';
  const wcCommonMin4Third = wcConfAfterH2h && wc.twoClub[2]?.id === 'common_games_min_4';
  const wcSovFourth =
    wcCommonMin4Third &&
    wc.twoClub[3]?.id === 'strength_of_victory' &&
    wc.multiClub[2]?.id === 'common_games_min_4' &&
    wc.multiClub[3]?.id === 'strength_of_victory';

  const confAll = (c: number) => idx.teamGames[c]!.filter((g) => idx.conferenceGame[g]).length;
  const divAll = (c: number) => idx.teamGames[c]!.filter((g) => idx.divisionGame[g]).length;
  const oppSet = (c: number) => new Set(idx.teamGames[c]!.map((g) => (idx.home[g] === c ? idx.away[g]! : idx.home[g]!)));
  const left = (c: number) => idx.teamGames[c]!.filter((g) => s.result[g] === UNPLAYED).length;

  // Strength of victory is linear where both clubs' wins are settled. The team loses out, and a club of another
  // division already at the team's final percentage can be level only by losing out too, so each one's defeated
  // opponents are fixed and only those opponents' open games move it: those games are in the program, even outside
  // the conference. Only clubs that never beat the team, for whom head-to-head can't decide it against the team.
  const sovTargets = new Set<number>();
  if (wcSovFourth && target !== 'division') {
    for (const i of rivals) {
      if (idx.divOf[i] === ownDiv) continue;
      const gI = idx.teamGames[i]!.length;
      const limit = tPts * gI;
      if (limit % tG === 0 && s.pctNum(i) === limit / tG && s.h2hW[i * n + team] === 0) sovTargets.add(i);
    }
  }
  const sovOpps = new Set<number>();
  if (sovTargets.size > 0) {
    const collectBeaten = (c: number) => {
      for (const g of idx.teamGames[c]!) {
        if (s.result[g] === UNPLAYED) continue;
        if (s.gameResultFor(g, c) === 1) sovOpps.add(idx.home[g] === c ? idx.away[g]! : idx.home[g]!);
      }
    };
    collectBeaten(team);
    for (const i of sovTargets) collectBeaten(i);
  }

  const games: number[] = [];
  const column = new Map<number, number>();
  for (let g = 0; g < idx.gameIds.length; g++) {
    if (s.result[g] !== UNPLAYED) continue;
    const h = idx.home[g]!;
    const a = idx.away[g]!;
    if (idx.confOf[h] !== conf && idx.confOf[a] !== conf && !sovOpps.has(h) && !sovOpps.has(a)) continue;
    column.set(g, games.length);
    games.push(g);
  }
  if (games.length === 0) return null;

  const rows: string[] = [];
  const binaries = new Set<string>();
  const binary = (...names: string[]) => names.forEach((v) => binaries.add(v));

  const points = new Map<number, Linear>();
  for (let i = 0; i < n; i++) points.set(i, new Map());
  const divPoints = new Map<number, Linear>(confTeams.map((i) => [i, new Map()]));
  const confPoints = new Map<number, Linear>(confTeams.map((i) => [i, new Map()]));
  games.forEach((g, k) => {
    binary(`h${k}`, `a${k}`, `t${k}`);
    rows.push(row(`g${k}`, sum(term(`h${k}`, 1), term(`a${k}`, 1), term(`t${k}`, 1)), '=', 1));
    for (const [c, win] of [
      [idx.home[g]!, `h${k}`],
      [idx.away[g]!, `a${k}`],
    ] as const) {
      const got = sum(term(win, 2), term(`t${k}`, 1));
      add(points.get(c)!, got);
      if (divPoints.has(c) && idx.divisionGame[g]) add(divPoints.get(c)!, got);
      if (confPoints.has(c) && idx.conferenceGame[g]) add(confPoints.get(c)!, got);
    }
  });

  // A club's strength of victory with its wins settled, as `steps.ts` counts it: its defeated opponents' points over
  // their full schedules, one entry per win, tie games not counted, none at all counting as zero.
  const fixedSov = (c: number) => {
    let basePts = 0;
    let den = 0;
    const open: Linear = new Map();
    for (const g of idx.teamGames[c]!) {
      if (s.result[g] === UNPLAYED || s.gameResultFor(g, c) !== 1) continue;
      const o = idx.home[g] === c ? idx.away[g]! : idx.home[g]!;
      basePts += s.pctNum(o);
      den += 2 * idx.teamGames[o]!.length;
      add(open, points.get(o)!, 1);
    }
    return { base: basePts, den: den === 0 ? 1 : den, open };
  };

  const commonRec = (c: number, commonOps: Set<number>) => {
    let basePts = 0;
    let den = 0;
    const open: Linear = new Map();
    for (const g of idx.teamGames[c]!) {
      const o = idx.home[g] === c ? idx.away[g]! : idx.home[g]!;
      if (!commonOps.has(o)) continue;
      den += 2;
      if (s.result[g] === UNPLAYED) {
        const k = column.get(g)!;
        add(open, sum(term(idx.home[g] === c ? `h${k}` : `a${k}`, 2), term(`t${k}`, 1)));
      } else {
        const r = s.gameResultFor(g, c);
        if (r > 0) basePts += 2;
        else if (r === 0) basePts += 1;
      }
    }
    return { base: basePts, den, open };
  };

  const h2h = (c: number, set: readonly number[]) => {
    let basePts = 0;
    let den = 0;
    const open: Linear = new Map();
    for (const o of set) {
      if (o === c) continue;
      const w = s.h2hW[c * n + o]!;
      const l = s.h2hW[o * n + c]!;
      const t = s.h2hT[c * n + o]!;
      basePts += 2 * w + t;
      den += 2 * (w + l + t);
    }
    for (const g of idx.teamGames[c]!) {
      if (s.result[g] !== UNPLAYED) continue;
      const o = idx.home[g] === c ? idx.away[g]! : idx.home[g]!;
      if (!set.includes(o)) continue;
      den += 2;
      const k = column.get(g)!;
      add(open, sum(term(idx.home[g] === c ? `h${k}` : `a${k}`, 2), term(`t${k}`, 1)));
    }
    return { base: basePts, den, open };
  };

  const beatOnly = (a: number, b: number) => s.h2hW[a * n + b]! > 0 && s.h2hW[b * n + a] === 0 && s.h2hT[a * n + b] === 0;
  const openBetween = (a: number, b: number) => idx.teamGames[a]!.some((g) => s.result[g] === UNPLAYED && (idx.home[g] === b || idx.away[g] === b));
  const divisions = idx.divsOfConf[conf]!;
  const tConfDen = 2 * confAll(team);
  const tConfNum = 2 * s.cw[team]! + s.ct[team]!;

  // i's conference percentage at least the team's (more than, when `strict`), when `active` reaches `activeCount`
  // and `relax` is 0.
  const confAtLeastCond = (name: string, i: number, active: Linear, activeCount: number, relax: Linear, strict: boolean) => {
    const cDen = 2 * confAll(i);
    const cBase = 2 * s.cw[i]! + s.ct[i]!;
    const big = cDen * tConfDen + 10;
    const lin = sum(add(new Map(), confPoints.get(i)!, tConfDen), add(new Map(), active, -big), add(new Map(), relax, big));
    rows.push(row(name, lin, '>=', tConfNum * cDen + (strict ? 1 : 0) - big * activeCount - cBase * tConfDen));
  };

  // i's conference percentage exactly the team's, when `flag` is 1.
  const confEquals = (name: string, i: number, flag: string) => {
    const cDen = 2 * confAll(i);
    const cBase = 2 * s.cw[i]! + s.ct[i]!;
    const big = cDen * tConfDen + 10;
    rows.push(row(`${name}_lo`, sum(add(new Map(), confPoints.get(i)!, tConfDen), term(flag, -big)), '>=', tConfNum * cDen - big - cBase * tConfDen));
    rows.push(row(`${name}_hi`, sum(add(new Map(), confPoints.get(i)!, tConfDen), term(flag, big)), '<=', tConfNum * cDen + big - cBase * tConfDen));
  };

  // The division order among level clubs, as in `eliminationModel`: the club `winnerFlag` names comes first in its
  // tie (head-to-head, then division record, common games and conference record for two clubs; division record and
  // the restart with two for more). `memberFlag` says which clubs are in the tie (the team always is, when it's in
  // `level`), and `extraActive` adds a condition every row needs.
  const divisionOrder = (
    label: string,
    level: readonly number[],
    winners: readonly number[],
    winnerFlag: (w: number) => string,
    memberFlag: (x: number) => string | null = (x) => (x === team ? null : `eq_${x}`),
    extraActive: { lin: Linear; count: number } | null = null,
  ) => {
    if (!divH2h || level.length > 5) return;
    for (let mask = 1; mask < 1 << level.length; mask++) {
      const set = level.filter((_, b) => (mask & (1 << b)) !== 0);
      if (set.length < 2) continue;
      if (level.includes(team) && !set.includes(team)) continue;
      const out = level.filter((_, b) => (mask & (1 << b)) === 0);
      const records = new Map(set.map((x) => [x, h2h(x, set)]));
      if (![...records.values()].every((r) => r.den > 0)) continue;
      for (const w of winners) {
        if (!set.includes(w)) continue;
        const rw = records.get(w)!;
        const active: Linear = new Map();
        let count = 0;
        if (extraActive) {
          add(active, extraActive.lin, 1);
          count += extraActive.count;
        }
        for (const x of set) {
          const f = memberFlag(x);
          if (f) {
            add(active, term(f, 1));
            count++;
          }
        }
        for (const y of out) {
          const f = memberFlag(y);
          if (f) add(active, term(f, -1));
        }
        add(active, term(winnerFlag(w), 1));
        count++;
        for (const j of set) {
          if (j === w) continue;
          const rj = records.get(j)!;
          const big = rw.den * rj.den + 10;
          const lin = sum(add(new Map(), rw.open, rj.den), add(new Map(), rj.open, -rw.den), add(new Map(), active, -big));
          rows.push(row(`${label}h_${mask}_${w}_${j}`, lin, '>=', rj.base * rw.den - rw.base * rj.den - big * count));
          if (divRecordNext && set.length === 2 && divAll(w) > 0 && divAll(j) > 0) {
            const th = `${label}th_${mask}_${w}_${j}`;
            binary(th);
            const hDiff = sum(add(new Map(), rw.open, rj.den), add(new Map(), rj.open, -rw.den));
            const hBaseRhs = rj.base * rw.den - rw.base * rj.den;
            rows.push(row(`${th}_hi`, sum(hDiff, term(th, -big)), '<=', hBaseRhs));
            rows.push(row(`${th}_lo`, sum(hDiff, term(th, -1), add(new Map(), active, -big)), '>=', hBaseRhs - big * count));
            const dDenW = 2 * divAll(w);
            const dDenJ = 2 * divAll(j);
            const dw = 2 * s.dw[w]! + s.dt[w]!;
            const dj = 2 * s.dw[j]! + s.dt[j]!;
            const bigD = dDenW * dDenJ + 10;
            const dDiff = sum(add(new Map(), divPoints.get(w)!, dDenJ), add(new Map(), divPoints.get(j)!, -dDenW));
            const dBaseRhs = dj * dDenW - dw * dDenJ;
            rows.push(row(`${label}d_${mask}_${w}_${j}`, sum(dDiff, term(th, bigD), add(new Map(), active, -bigD)), '>=', dBaseRhs - bigD * count));
            if (divCommonThird) {
              const opsW = oppSet(w);
              const opsJ = oppSet(j);
              const commonOps = new Set([...opsW].filter((o) => opsJ.has(o)));
              const cw = commonRec(w, commonOps);
              const cj = commonRec(j, commonOps);
              if (cw.den > 0 && cj.den > 0) {
                const td = `${label}td_${mask}_${w}_${j}`;
                binary(td);
                rows.push(row(`${td}_hi`, sum(dDiff, term(td, -bigD)), '<=', dBaseRhs));
                rows.push(row(`${td}_lo`, sum(dDiff, term(td, -1), term(th, bigD), add(new Map(), active, -bigD)), '>=', dBaseRhs - bigD * count));
                const bigC = cw.den * cj.den + 10;
                const cDiff = sum(add(new Map(), cw.open, cj.den), add(new Map(), cj.open, -cw.den));
                const cBaseRhs = cj.base * cw.den - cw.base * cj.den;
                rows.push(row(`${label}c_${mask}_${w}_${j}`, sum(cDiff, term(th, bigC), term(td, bigC), add(new Map(), active, -bigC)), '>=', cBaseRhs - bigC * count));
                if (divConfFourth && confAll(w) > 0 && confAll(j) > 0) {
                  const tc = `${label}tc_${mask}_${w}_${j}`;
                  binary(tc);
                  rows.push(row(`${tc}_hi`, sum(cDiff, term(tc, -bigC)), '<=', cBaseRhs));
                  rows.push(row(`${tc}_lo`, sum(cDiff, term(tc, -1), term(th, bigC), term(td, bigC), add(new Map(), active, -bigC)), '>=', cBaseRhs - bigC * count));
                  const kDenW = 2 * confAll(w);
                  const kDenJ = 2 * confAll(j);
                  const kw = 2 * s.cw[w]! + s.ct[w]!;
                  const kj = 2 * s.cw[j]! + s.ct[j]!;
                  const bigK = kDenW * kDenJ + 10;
                  const kDiff = sum(add(new Map(), confPoints.get(w)!, kDenJ), add(new Map(), confPoints.get(j)!, -kDenW));
                  rows.push(
                    row(
                      `${label}k_${mask}_${w}_${j}`,
                      sum(kDiff, term(th, bigK), term(td, bigK), term(tc, bigK), add(new Map(), active, -bigK)),
                      '>=',
                      kj * kDenW - kw * kDenJ - bigK * count,
                    ),
                  );
                }
              }
            }
          }
          if (divRecordNext && set.length >= 3 && set.every((x) => divAll(x) > 0)) {
            const anyDrop = `${label}ad_${mask}_${w}`;
            if (!binaries.has(anyDrop)) {
              binary(anyDrop);
              let sumMax = 0;
              let sumRhs = 0;
              const sumOpen: Linear = new Map();
              for (const q of set) {
                if (q === w) continue;
                const rq = records.get(q)!;
                sumMax += rw.den * rq.den;
                add(sumOpen, rw.open, rq.den);
                add(sumOpen, rq.open, -rw.den);
                sumRhs += rq.base * rw.den - rw.base * rq.den;
              }
              const bigS = sumMax + 10;
              rows.push(row(`${anyDrop}_hi`, sum(sumOpen, term(anyDrop, -bigS)), '<=', sumRhs));
              rows.push(row(`${anyDrop}_lo`, sum(sumOpen, term(anyDrop, -1), add(new Map(), active, -bigS)), '>=', sumRhs - bigS * count));
            }
            const dDenW = 2 * divAll(w);
            const dDenJ = 2 * divAll(j);
            const dw = 2 * s.dw[w]! + s.dt[w]!;
            const dj = 2 * s.dw[j]! + s.dt[j]!;
            const bigD = dDenW * dDenJ + 10;
            rows.push(
              row(
                `${label}dm_${mask}_${w}_${j}`,
                sum(add(new Map(), divPoints.get(w)!, dDenJ), add(new Map(), divPoints.get(j)!, -dDenW), term(anyDrop, bigD), add(new Map(), active, -bigD)),
                '>=',
                dj * dDenW - dw * dDenJ - bigD * count,
              ),
            );
          }
          if (set.length === 3) {
            const kClub = set.find((x) => x !== w && x !== j)!;
            const rk = records.get(kClub)!;
            const r2w = h2h(w, [w, j]);
            const r2j = h2h(j, [w, j]);
            if (r2w.den > 0 && r2j.den > 0) {
              const kStays = `${label}ks_${mask}_${w}_${kClub}`;
              if (!binaries.has(kStays)) {
                binary(kStays);
                const bigK = rw.den * rk.den + 10;
                const kDiff = sum(add(new Map(), rw.open, rk.den), add(new Map(), rk.open, -rw.den));
                const kRhs = rk.base * rw.den - rw.base * rk.den;
                rows.push(row(`${kStays}_hi`, sum(kDiff, term(kStays, bigK)), '>=', 1 + kRhs));
                rows.push(row(`${kStays}_lo`, sum(kDiff, term(kStays, bigK), add(new Map(), active, bigK)), '<=', kRhs + bigK + bigK * count));
              }
              const wBeatsJ = `${label}bj_${mask}_${w}_${j}`;
              binary(wBeatsJ);
              const bigJ = rw.den * rj.den + 10;
              const jDiff = sum(add(new Map(), rw.open, rj.den), add(new Map(), rj.open, -rw.den));
              const jRhs = rj.base * rw.den - rw.base * rj.den;
              rows.push(row(`${wBeatsJ}_hi`, sum(jDiff, term(wBeatsJ, -bigJ)), '<=', jRhs));
              rows.push(row(`${wBeatsJ}_lo`, sum(jDiff, term(wBeatsJ, -1), add(new Map(), active, -bigJ)), '>=', jRhs - bigJ * count));
              const big2 = r2w.den * r2j.den + 10;
              const r2Diff = sum(add(new Map(), r2w.open, r2j.den), add(new Map(), r2j.open, -r2w.den));
              const r2Rhs = r2j.base * r2w.den - r2w.base * r2j.den;
              rows.push(row(`${label}r2h_${mask}_${w}_${j}`, sum(r2Diff, term(kStays, big2), term(wBeatsJ, big2), add(new Map(), active, -big2)), '>=', r2Rhs - big2 * count));
              if (divRecordNext && divAll(w) > 0 && divAll(j) > 0) {
                const wBeatsJ2 = `${label}bj2_${mask}_${w}_${j}`;
                binary(wBeatsJ2);
                rows.push(row(`${wBeatsJ2}_hi`, sum(r2Diff, term(wBeatsJ2, -big2)), '<=', r2Rhs));
                rows.push(row(`${wBeatsJ2}_lo`, sum(r2Diff, term(wBeatsJ2, -1), term(kStays, big2), term(wBeatsJ, big2), add(new Map(), active, -big2)), '>=', r2Rhs - big2 * count));
                const dDenW = 2 * divAll(w);
                const dDenJ = 2 * divAll(j);
                const dw = 2 * s.dw[w]! + s.dt[w]!;
                const dj = 2 * s.dw[j]! + s.dt[j]!;
                const bigD = dDenW * dDenJ + 10;
                rows.push(
                  row(
                    `${label}r2d_${mask}_${w}_${j}`,
                    sum(
                      add(new Map(), divPoints.get(w)!, dDenJ),
                      add(new Map(), divPoints.get(j)!, -dDenW),
                      term(kStays, bigD),
                      term(wBeatsJ, bigD),
                      term(wBeatsJ2, bigD),
                      add(new Map(), active, -bigD),
                    ),
                    '>=',
                    dj * dDenW - dw * dDenJ - bigD * count,
                  ),
                );
              }
            }
          }
        }
      }
    }
  };

  // gt_i: above the team's final percentage; eq_i: exactly level with it.
  const canCount: number[] = [];
  const levelCapable: number[] = [];
  for (const i of rivals) {
    const gI = idx.teamGames[i]!.length;
    const p = s.pctNum(i);
    const limit = tPts * gI;
    const mostLevel = Math.floor(limit / tG);
    if (p + 2 * left(i) <= Math.ceil(limit / tG) - 1) continue;
    canCount.push(i);
    binary(`gt_${i}`);
    const big = 2 * gI + 4;
    const pts = points.get(i)!;
    rows.push(row(`gthi_${i}`, sum(pts, term(`gt_${i}`, -big)), '<=', mostLevel - p));
    rows.push(row(`gtlo_${i}`, sum(pts, term(`gt_${i}`, -big)), '>=', mostLevel + 1 - big - p));
    if (limit % tG === 0 && p <= mostLevel && p + 2 * left(i) >= mostLevel) {
      levelCapable.push(i);
      binary(`eq_${i}`);
      rows.push(row(`eq1_${i}`, sum(pts, term(`eq_${i}`, -1), term(`gt_${i}`, -big)), '<=', mostLevel - 1 - p));
      rows.push(row(`eq2_${i}`, sum(pts, term(`eq_${i}`, -big)), '>=', mostLevel - big - p));
      rows.push(row(`eq3_${i}`, sum(term(`eq_${i}`, 1), term(`gt_${i}`, 1)), '<=', 1));
    }
  }

  // hgt_own: a club of the team's division above it. odw_r: r, level, first in the division order over the team and
  // its level rivals; ob: one is (at most one can be).
  const ownCan = canCount.filter((i) => idx.divOf[i] === ownDiv);
  const ownLevel = levelCapable.filter((i) => idx.divOf[i] === ownDiv);
  binary('hgt_own', 'ob');
  if (ownCan.length > 0) {
    rows.push(row('hgtown_lo', sum(term('hgt_own', 1), ...ownCan.map((i) => term(`gt_${i}`, -1))), '<=', 0));
    for (const i of ownCan) rows.push(row(`hgtown_hi_${i}`, sum(term('hgt_own', 1), term(`gt_${i}`, -1)), '>=', 0));
  } else {
    rows.push(row('hgtown_z', term('hgt_own', 1), '=', 0));
  }
  for (const r of ownLevel) {
    binary(`odw_${r}`);
    rows.push(row(`odwle_${r}`, sum(term(`odw_${r}`, 1), term(`eq_${r}`, -1)), '<=', 0));
  }
  rows.push(row('ob_def', sum(term('ob', 1), ...ownLevel.map((r) => term(`odw_${r}`, -1))), '=', 0));
  if (ownLevel.length > 0) divisionOrder(`do`, [team, ...ownLevel], ownLevel, (w) => `odw_${w}`);

  // A club i that never beat the team, ahead of it in a tie that comes down to the two (activeFlag): head-to-head
  // can't put i ahead, so it does by conference record (cgt), common games of at least four each (comgt), or else
  // strength of victory, where it needs at least the team's. Unless a third club at exactly the team's conference
  // record, with four common games among the three, keeps the tie to more than two, or the team is shielded.
  const addSovRow = (prefix: string, i: number, activeFlag: string, shieldTerm: Linear | null, pooled: number[], d: number) => {
    if (!wcSovFourth || !sovTargets.has(i)) return;
    const sovT = fixedSov(team);
    const sovI = fixedSov(i);
    const opsT = oppSet(team);
    const opsI = oppSet(i);
    const commonOps2 = new Set([...opsT].filter((o) => opsI.has(o)));
    const ct = commonRec(team, commonOps2);
    const ci = commonRec(i, commonOps2);
    const cgtName = `cgt_${i}`;
    if (!binaries.has(cgtName)) {
      binary(cgtName);
      confAtLeastCond(`cgtlo_${i}`, i, term(cgtName, 1), 1, new Map(), true);
    }
    const relax: Linear = new Map();
    add(relax, term(cgtName, 1));
    if (shieldTerm) add(relax, shieldTerm, 1);
    if (ct.den >= 8 && ci.den >= 8) {
      const comgt = `${prefix}comgt_${i}`;
      binary(comgt);
      const bigCom = ci.den * ct.den + 10;
      const comDiff = sum(add(new Map(), ci.open, ct.den), add(new Map(), ct.open, -ci.den));
      rows.push(row(`${comgt}_lo`, sum(comDiff, term(comgt, -bigCom)), '>=', ct.base * ci.den - ci.base * ct.den + 1 - bigCom));
      add(relax, term(comgt, 1));
      for (const z of pooled) {
        if (idx.divOf[z] === d) continue;
        const opsZ = oppSet(z);
        const common3 = new Set([...commonOps2].filter((o) => opsZ.has(o)));
        if (commonRec(team, common3).den >= 8 && commonRec(i, common3).den >= 8 && commonRec(z, common3).den >= 8) {
          add(relax, term(`cexeq_${z}`, 1));
        }
      }
    }
    const bigSov = sovI.den * sovT.den + 10;
    const sovDiff = sum(add(new Map(), sovI.open, sovT.den), add(new Map(), sovT.open, -sovI.den));
    rows.push(
      row(`${prefix}sov_${i}`, sum(sovDiff, term(activeFlag, -bigSov), add(new Map(), relax, bigSov)), '>=', sovT.base * sovI.den - sovI.base * sovT.den - bigSov),
    );
  };

  if (target === 'division') {
    // Missing the division: a club of the team's division above it, or level and first.
    if (ownCan.length === 0) return { kind: 'impossible' };
    rows.push(row('miss_div', sum(term('hgt_own', 1), term('ob', 1)), '>=', 1));
  } else if (target === 'top_seed') {
    // Missing the top seed: the division, a club of another division above the team, or a level division winner of
    // another division (dw_i, when none of d is above) that comes out of the seeding tie first (sw_i).
    if (canCount.length === 0) return { kind: 'impossible' };
    const withConf = wcConfAfterH2h && tConfDen > 0 && levelCapable.every((i) => confAll(i) > 0);
    const otherDivs = divisions.filter((d) => d !== ownDiv);
    const otherCan = canCount.filter((i) => idx.divOf[i] !== ownDiv);
    const seedWinVars: string[] = [];
    const pooled: number[] = [];
    for (const d of otherDivs) {
      const level = levelCapable.filter((i) => idx.divOf[i] === d);
      const inD = canCount.filter((i) => idx.divOf[i] === d);
      if (level.length === 0) continue;
      binary(`hgt_${d}`);
      rows.push(row(`hgtlo_${d}`, sum(term(`hgt_${d}`, 1), ...inD.map((i) => term(`gt_${i}`, -1))), '<=', 0));
      for (const j of inD) rows.push(row(`hgthi_${d}_${j}`, sum(term(`hgt_${d}`, 1), term(`gt_${j}`, -1)), '>=', 0));
      for (const i of level) {
        binary(`dw_${i}`, `sw_${i}`);
        rows.push(row(`dwle_${i}`, sum(term(`dw_${i}`, 1), term(`eq_${i}`, -1)), '<=', 0));
        rows.push(row(`dwnogt_${i}`, sum(term(`dw_${i}`, 1), term(`hgt_${d}`, 1)), '<=', 1));
        rows.push(row(`swle_${i}`, sum(term(`sw_${i}`, 1), term(`dw_${i}`, -1)), '<=', 0));
        seedWinVars.push(`sw_${i}`);
        if (withConf) {
          binary(`cexeq_${i}`);
          rows.push(row(`cexeqdw_${i}`, sum(term(`cexeq_${i}`, 1), term(`dw_${i}`, -1)), '<=', 0));
          confEquals(`cexeq_${i}`, i, `cexeq_${i}`);
          pooled.push(i);
          // A winner that never beat the team can't sweep or sweep it out, so the tie reaches conference record with
          // both, and the winner has at least the team's.
          if (s.h2hW[i * n + team] === 0) confAtLeastCond(`swconf_${i}`, i, term(`sw_${i}`, 1), 1, new Map(), false);
        }
      }
      const dws = sum(...level.map((i) => term(`dw_${i}`, 1)));
      rows.push(row(`dwsum_${d}`, dws, '<=', 1));
      for (const j of level) rows.push(row(`dwcov_${d}_${j}`, sum(dws, term(`hgt_${d}`, 1), term(`eq_${j}`, -1)), '>=', 0));
      divisionOrder(`d${d}`, level, level, (w) => `dw_${w}`);
    }
    if (withConf) {
      for (const i of pooled) {
        const d = idx.divOf[i]!;
        if (beatOnly(team, i)) {
          // The team beat i in every game: i comes out first only if a third club is in the tie that the team didn't
          // beat in every game (so the team doesn't sweep) and one that didn't beat i in every game (so i isn't swept
          // out), and i has more than the team's conference record, or that club exactly the team's (with more, it
          // would knock i out; with less, it drops and the two-club restart goes to the team at head-to-head).
          const notBeatingPool = pooled.filter((z) => idx.divOf[z] !== d && !beatOnly(team, z));
          const notSweepingPool = pooled.filter((z) => idx.divOf[z] !== d && !(beatOnly(z, i) && !openBetween(z, i)));
          rows.push(row(`swp1p_${i}`, sum(term(`sw_${i}`, 1), ...notBeatingPool.map((z) => term(`dw_${z}`, -1))), '<=', 0));
          rows.push(row(`swp2p_${i}`, sum(term(`sw_${i}`, 1), ...notSweepingPool.map((z) => term(`dw_${z}`, -1))), '<=', 0));
          confAtLeastCond(`swp1c_${i}`, i, term(`sw_${i}`, 1), 1, sum(...notBeatingPool.map((z) => term(`cexeq_${z}`, 1))), true);
          confAtLeastCond(`swp2c_${i}`, i, term(`sw_${i}`, 1), 1, sum(...notSweepingPool.map((z) => term(`cexeq_${z}`, 1))), true);
        } else if (wcCommonMin4Third && s.h2hW[i * n + team] === 0) {
          // i never beat the team (nor did it beat i in every game): with at least four common games each, i comes out
          // first with more than the team's conference record (cgt), or with at least its common-games percentage,
          // unless a third club at exactly the team's conference record keeps the tie to more than two; past that,
          // strength of victory where it's linear (`addSovRow`).
          const opsT = oppSet(team);
          const opsI = oppSet(i);
          const commonOps = new Set([...opsT].filter((o) => opsI.has(o)));
          const ct = commonRec(team, commonOps);
          const ci = commonRec(i, commonOps);
          if (ct.den >= 8 && ci.den >= 8) {
            binary(`cgt_${i}`);
            confAtLeastCond(`cgtlo_${i}`, i, term(`cgt_${i}`, 1), 1, new Map(), true);
            const others = pooled.filter((z) => idx.divOf[z] !== d);
            const bigCom = ci.den * ct.den + 10;
            rows.push(
              row(
                `swcom2_${i}`,
                sum(
                  add(new Map(), ci.open, ct.den),
                  add(new Map(), ct.open, -ci.den),
                  term(`sw_${i}`, -bigCom),
                  term(`cgt_${i}`, bigCom),
                  ...others.map((z) => term(`cexeq_${z}`, bigCom)),
                ),
                '>=',
                ct.base * ci.den - ci.base * ct.den - bigCom,
              ),
            );
          }
          addSovRow('sw', i, `sw_${i}`, null, pooled, d);
        }
      }
    }
    rows.push(row('miss_top', sum(term('hgt_own', 1), term('ob', 1), ...otherCan.map((i) => term(`gt_${i}`, 1)), ...seedWinVars.map((v) => term(v, 1))), '>=', 1));
  } else {
    // Missing the playoffs: the division, and every wild card to clubs ahead of the team.
    if (ownCan.length === 0) return { kind: 'impossible' };
    rows.push(row('miss_own', sum(term('hgt_own', 1), term('ob', 1)), '>=', 1));

    // shld: the team is shielded from wild-card ties, because a club of its own division is ranked ahead of it in the
    // division order and stays in the wild-card pool, so the team is never its division's club in a wild-card tie.
    // With a club of the division above the team (it wins the division), the level club first in the order (ob)
    // shields it. With none above, that club wins the division and leaves the pool, so the next one does: own2_x, a
    // level rival still in the pool (ownwc_x) first in the order over the team and the others in the pool.

    binary('shld');
    for (const r of ownLevel) {
      binary(`ownwc_${r}`, `own2_${r}`);
      rows.push(row(`ownwc_def_${r}`, sum(term(`ownwc_${r}`, 1), term(`odw_${r}`, 1), term(`eq_${r}`, -1)), '=', 0));
      rows.push(row(`own2_le_${r}`, sum(term(`own2_${r}`, 1), term(`ownwc_${r}`, -1)), '<=', 0));
      rows.push(row(`own2_ng_${r}`, sum(term(`own2_${r}`, 1), term('hgt_own', 1)), '<=', 1));
    }
    const sumOwn2 = sum(...ownLevel.map((r) => term(`own2_${r}`, 1)));
    rows.push(row('own2_sum', sumOwn2, '<=', 1));
    if (ownLevel.length >= 2) {
      divisionOrder(`do2`, [team, ...ownLevel], ownLevel, (w) => `own2_${w}`, (x) => (x === team ? null : `ownwc_${x}`), {
        lin: term('hgt_own', -1),
        count: 0,
      });
    }
    rows.push(row('shld_1a', sum(term('shld', 1), term('ob', -1), term('hgt_own', -1)), '>=', -1));
    rows.push(row('shld_1b', sum(term('shld', 1), term('ob', -1), term('hgt_own', 1)), '<=', 1));
    rows.push(row('shld_0a', sum(term('shld', 1), add(new Map(), sumOwn2, -1), term('hgt_own', 1)), '>=', 0));
    rows.push(row('shld_0b', sum(term('shld', 1), add(new Map(), sumOwn2, -1), term('hgt_own', -1)), '<=', 0));

    // cnt_i: i ranked ahead of the team: always when above, never when below; a level rival of its own division only
    // when first in the division order or shielding it.
    for (const i of canCount) {
      binary(`cnt_${i}`);
      rows.push(row(`cgt_${i}`, sum(term(`cnt_${i}`, 1), term(`gt_${i}`, -1)), '>=', 0));
      if (!levelCapable.includes(i)) {
        rows.push(row(`cle_${i}`, sum(term(`cnt_${i}`, 1), term(`gt_${i}`, -1)), '<=', 0));
      } else if (idx.divOf[i] === ownDiv) {
        rows.push(row(`cown_eq_${i}`, sum(term(`cnt_${i}`, 1), term(`gt_${i}`, -1), term(`eq_${i}`, -1)), '<=', 0));
        rows.push(row(`cown_sh_${i}`, sum(term(`cnt_${i}`, 1), term(`gt_${i}`, -1), term(`odw_${i}`, -1), term('shld', -1)), '<=', 0));
      }
    }

    // Every wild card goes to a club ahead: those counted, less one division winner per division with one counted
    // (w_d, at least each club counted, so a smaller w_d never relaxes it).
    const wVars: Linear = new Map();
    for (const d of divisions) {
      const inD = canCount.filter((i) => idx.divOf[i] === d);
      if (inD.length === 0) continue;
      binary(`w_${d}`);
      add(wVars, term(`w_${d}`, 1));
      for (const i of inD) rows.push(row(`wd_${d}_${i}`, sum(term(`w_${d}`, 1), term(`cnt_${i}`, -1)), '>=', 0));
    }
    rows.push(row('miss_wc', sum(...canCount.map((i) => term(`cnt_${i}`, 1)), add(new Map(), wVars, -1)), '>=', rules.format.wildCards));

    const withConf = wcConfAfterH2h && tConfDen > 0 && levelCapable.every((i) => confAll(i) > 0);
    const pooled: number[] = [];
    for (const d of divisions) {
      if (d === ownDiv) continue;
      const level = levelCapable.filter((i) => idx.divOf[i] === d);
      if (level.length === 0) continue;
      const inD = canCount.filter((i) => idx.divOf[i] === d);
      binary(`hgt_${d}`);
      rows.push(row(`hgtlo_${d}`, sum(term(`hgt_${d}`, 1), ...inD.map((i) => term(`gt_${i}`, -1))), '<=', 0));
      for (const j of inD) rows.push(row(`hgthi_${d}_${j}`, sum(term(`hgt_${d}`, 1), term(`gt_${j}`, -1)), '>=', 0));
      // dw_i: d's level division winner, when none of d is above; pool_i: a level club of d left for the wild cards;
      // wc_i: one of them counted ahead of the team (a level club counts only as a winner or as a wild card).
      for (const i of level) {
        binary(`dw_${i}`, `pool_${i}`, `wc_${i}`);
        rows.push(row(`dwle_${i}`, sum(term(`dw_${i}`, 1), term(`eq_${i}`, -1)), '<=', 0));
        rows.push(row(`dwnogt_${i}`, sum(term(`dw_${i}`, 1), term(`hgt_${d}`, 1)), '<=', 1));
        rows.push(row(`pool_def_${i}`, sum(term(`pool_${i}`, 1), term(`dw_${i}`, 1), term(`eq_${i}`, -1)), '=', 0));
        rows.push(row(`wcle_${i}`, sum(term(`wc_${i}`, 1), term(`pool_${i}`, -1)), '<=', 0));
        rows.push(row(`cntcap_${i}`, sum(term(`cnt_${i}`, 1), term(`gt_${i}`, -1), term(`dw_${i}`, -1), term(`wc_${i}`, -1)), '<=', 0));
        rows.push(row(`cntdw_${i}`, sum(term(`cnt_${i}`, 1), term(`dw_${i}`, -1)), '>=', 0));
        if (!withConf) continue;
        binary(`cexeq_${i}`);
        rows.push(row(`cexeqpl_${i}`, sum(term(`cexeq_${i}`, 1), term(`pool_${i}`, -1)), '<=', 0));
        confEquals(`cexeq_${i}`, i, `cexeq_${i}`);
        pooled.push(i);
        // As for the top seed: a club that never beat the team and takes a wild card ahead of it in a tie with it has
        // at least its conference record, unless the team is shielded.
        if (s.h2hW[i * n + team] === 0) confAtLeastCond(`wcconf_${i}`, i, term(`wc_${i}`, 1), 1, term('shld', 1), false);
      }
      const dws = sum(...level.map((i) => term(`dw_${i}`, 1)));
      rows.push(row(`dwsum_${d}`, dws, '<=', 1));
      for (const j of level) rows.push(row(`dwcov_${d}_${j}`, sum(dws, term(`hgt_${d}`, 1), term(`eq_${j}`, -1)), '>=', 0));
      divisionOrder(`d${d}`, level, level, (w) => `dw_${w}`);
    }

    // Wild cards are named one round at a time. last_i: the last club counted ahead to be named; when it's named, the
    // others counted are gone, so only clubs left unnamed (unp_z, and ucexeq_z at exactly the team's conference
    // record) can keep its tie with the team from coming down to the two. The rows that follow hold for every club
    // counted (with any third club of the pool) and for the last one (with an unnamed third club).
    if (withConf) {
      for (const i of pooled) {
        binary(`last_${i}`, `unp_${i}`, `ucexeq_${i}`);
        rows.push(row(`lastle_${i}`, sum(term(`last_${i}`, 1), term(`wc_${i}`, -1)), '<=', 0));
        rows.push(row(`unpdef_${i}`, sum(term(`unp_${i}`, 1), term(`wc_${i}`, 1), term(`pool_${i}`, -1)), '=', 0));
        rows.push(row(`ucexeq1_${i}`, sum(term(`ucexeq_${i}`, 1), term(`unp_${i}`, -1)), '<=', 0));
        rows.push(row(`ucexeq2_${i}`, sum(term(`ucexeq_${i}`, 1), term(`cexeq_${i}`, -1)), '<=', 0));
      }
      if (pooled.length > 0) {
        const lasts = sum(...pooled.map((i) => term(`last_${i}`, 1)));
        rows.push(row('last_sum', lasts, '<=', 1));
        for (const i of pooled) rows.push(row(`last_cov_${i}`, sum(lasts, term(`wc_${i}`, -1)), '>=', 0));
      }
      for (const i of pooled) {
        const d = idx.divOf[i]!;
        if (beatOnly(team, i)) {
          const notBeating = pooled.filter((z) => idx.divOf[z] !== d && !beatOnly(team, z));
          const notSweeping = pooled.filter((z) => idx.divOf[z] !== d && !(beatOnly(z, i) && !openBetween(z, i)));
          rows.push(row(`swp1p_${i}`, sum(term(`wc_${i}`, 1), term('shld', -1), ...notBeating.map((z) => term(`pool_${z}`, -1))), '<=', 0));
          rows.push(row(`swp2p_${i}`, sum(term(`wc_${i}`, 1), term('shld', -1), ...notSweeping.map((z) => term(`pool_${z}`, -1))), '<=', 0));
          confAtLeastCond(`swp1c_${i}`, i, term(`wc_${i}`, 1), 1, sum(term('shld', 1), ...notBeating.map((z) => term(`cexeq_${z}`, 1))), true);
          confAtLeastCond(`swp2c_${i}`, i, term(`wc_${i}`, 1), 1, sum(term('shld', 1), ...notSweeping.map((z) => term(`cexeq_${z}`, 1))), true);
          rows.push(row(`lswp1p_${i}`, sum(term(`last_${i}`, 1), term('shld', -1), ...notBeating.map((z) => term(`unp_${z}`, -1))), '<=', 0));
          rows.push(row(`lswp2p_${i}`, sum(term(`last_${i}`, 1), term('shld', -1), ...notSweeping.map((z) => term(`unp_${z}`, -1))), '<=', 0));
          confAtLeastCond(`lswp1c_${i}`, i, term(`last_${i}`, 1), 1, sum(term('shld', 1), ...notBeating.map((z) => term(`ucexeq_${z}`, 1))), true);
          confAtLeastCond(`lswp2c_${i}`, i, term(`last_${i}`, 1), 1, sum(term('shld', 1), ...notSweeping.map((z) => term(`ucexeq_${z}`, 1))), true);
        } else if (wcCommonMin4Third && s.h2hW[i * n + team] === 0) {
          const opsT = oppSet(team);
          const opsI = oppSet(i);
          const commonOps = new Set([...opsT].filter((o) => opsI.has(o)));
          const ct = commonRec(team, commonOps);
          const ci = commonRec(i, commonOps);
          if (ct.den >= 8 && ci.den >= 8) {
            binary(`cgt_${i}`);
            confAtLeastCond(`cgtlo_${i}`, i, term(`cgt_${i}`, 1), 1, new Map(), true);
            const others = pooled.filter((z) => idx.divOf[z] !== d);
            const bigCom = ci.den * ct.den + 10;
            rows.push(
              row(
                `wccom2_${i}`,
                sum(
                  add(new Map(), ci.open, ct.den),
                  add(new Map(), ct.open, -ci.den),
                  term(`wc_${i}`, -bigCom),
                  term('shld', bigCom),
                  term(`cgt_${i}`, bigCom),
                  ...others.map((z) => term(`cexeq_${z}`, bigCom)),
                ),
                '>=',
                ct.base * ci.den - ci.base * ct.den - bigCom,
              ),
            );
            rows.push(
              row(
                `lwccom2_${i}`,
                sum(
                  add(new Map(), ci.open, ct.den),
                  add(new Map(), ct.open, -ci.den),
                  term(`last_${i}`, -bigCom),
                  term('shld', bigCom),
                  term(`cgt_${i}`, bigCom),
                  ...others.map((z) => term(`ucexeq_${z}`, bigCom)),
                ),
                '>=',
                ct.base * ci.den - ci.base * ct.den - bigCom,
              ),
            );
          }
          addSovRow('wc', i, `wc_${i}`, term('shld', 1), pooled, d);
        }
      }
    }
  }

  const lp = ['Minimize', ' obj: 0 z0', 'Subject To', ...rows.map((r) => ` ${r}`), 'Bounds', ' z0 = 0', 'Binary', ` ${[...binaries].join(' ')}`, 'End', ''].join('\n');
  return { kind: 'model', lp, games };
}

/**
 * Solves the model: `infeasible` only when HiGHS says so with presolve on and with it off; the open games' results of a
 * solution; or null (time ran out, an error, or the two disagree). The two solves share `seconds`; with `verify`, once
 * presolve on has said infeasible, the solve with it off may run on to `verify.seconds` from then, but never past
 * `verify.until` (an absolute `performance.now()` time) unless its share of `seconds` already does (D83: it can take as
 * long as the first, and the share left it too little).
 */
export function solveModel(
  solver: IntegerSolver,
  model: { lp: string; games: number[] },
  seconds: number,
  verify?: { seconds: number; until: number },
): 'infeasible' | Outcome[] | null {
  const end = performance.now() + seconds * 1000;
  const run = (presolve: 'on' | 'off', until: number) => {
    const left = (until - performance.now()) / 1000;
    if (left < 0.01) return null;
    try {
      return solver.solve(model.lp, { time_limit: left, output_flag: false, presolve });
    } catch {
      return null;
    }
  };
  const first = run('on', end);
  if (!first) return null;
  if (first.Status === 'Optimal' && first.Columns) {
    return model.games.map((_, k) => ((first.Columns![`h${k}`]?.Primal ?? 0) > 0.5 ? HOME_WIN : (first.Columns![`a${k}`]?.Primal ?? 0) > 0.5 ? AWAY_WIN : TIE));
  }
  if (first.Status !== 'Infeasible') return null;
  const until = verify ? Math.max(end, Math.min(verify.until, performance.now() + verify.seconds * 1000)) : end;
  return run('off', until)?.Status === 'Infeasible' ? 'infeasible' : null;
}
