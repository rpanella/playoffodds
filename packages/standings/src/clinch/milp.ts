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
// wild-card tie's conference record or common games where a third club or a two-club restart decides it.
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

/** The model for `team` reaching `target` from state `s`, or what can be said without one. */
export type EliminationModel = { kind: 'model'; lp: string; games: number[] } | { kind: 'impossible' } | null;

/**
 * Builds the model from `s`, the exact search's root: the team's own games already won. Null when it doesn't apply
 * (other targets, a club without games); `impossible` when a rival is already past the team (top seed).
 */
export function eliminationModel(idx: SeasonIndex, base: SeasonState, rules: RulesModule, team: number, target: ClinchTarget): EliminationModel {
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
  const confAll = (c: number) => idx.teamGames[c]!.filter((g) => idx.conferenceGame[g]).length;
  const divAll = (c: number) => idx.teamGames[c]!.filter((g) => idx.divisionGame[g]).length;
  const oppSet = (c: number) => new Set(idx.teamGames[c]!.map((g) => (idx.home[g] === c ? idx.away[g]! : idx.home[g]!)));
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

  // One variable per result of each open game touching the conference.
  const games: number[] = [];
  const column = new Map<number, number>();
  for (let g = 0; g < idx.gameIds.length; g++) {
    if (s.result[g] !== UNPLAYED) continue;
    if (idx.confOf[idx.home[g]!] !== conf && idx.confOf[idx.away[g]!] !== conf) continue;
    column.set(g, games.length);
    games.push(g);
  }
  if (games.length === 0) return null;
  const rows: string[] = [];
  const binaries = new Set<string>();
  const binary = (...names: string[]) => names.forEach((v) => binaries.add(v));
  // Points each conference club takes from open games: overall, in division games, in conference games.
  const points = new Map<number, Linear>(confTeams.map((i) => [i, new Map()]));
  const divPoints = new Map<number, Linear>(confTeams.map((i) => [i, new Map()]));
  const confPoints = new Map<number, Linear>(confTeams.map((i) => [i, new Map()]));
  games.forEach((g, k) => {
    binary(`h${k}`, `a${k}`, `t${k}`);
    rows.push(row(`g${k}`, sum(term(`h${k}`, 1), term(`a${k}`, 1), term(`t${k}`, 1)), '=', 1));
    for (const [c, win] of [
      [idx.home[g]!, `h${k}`],
      [idx.away[g]!, `a${k}`],
    ] as const) {
      if (!points.has(c)) continue;
      const got = sum(term(win, 2), term(`t${k}`, 1));
      add(points.get(c)!, got);
      if (idx.divisionGame[g]) add(divPoints.get(c)!, got);
      if (idx.conferenceGame[g]) add(confPoints.get(c)!, got);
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
  const left = (c: number) => idx.teamGames[c]!.filter((g) => s.result[g] === UNPLAYED).length;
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
          if (set.length === 3) {
            // Three clubs: when k drops out at head-to-head (strictly behind w) and w and j are level, the procedure
            // restarts with w and j, so w is at least level with j in their own games, and then at division record.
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
                // kStays is 0 only when k is strictly behind w at head-to-head, and in an active set 1 only when level.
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
              rows.push(
                row(
                  `${label}r2h_${mask}_${w}_${j}`,
                  sum(r2Diff, term(kStays, big2), term(wBeatsJ, big2), add(new Map(), active, -big2)),
                  '>=',
                  r2Rhs - big2 * count,
                ),
              );
              if (divRecordNext && divAll(w) > 0 && divAll(j) > 0) {
                const wBeatsJ2 = `${label}bj2_${mask}_${w}_${j}`;
                binary(wBeatsJ2);
                rows.push(row(`${wBeatsJ2}_hi`, sum(r2Diff, term(wBeatsJ2, -big2)), '<=', r2Rhs));
                rows.push(
                  row(
                    `${wBeatsJ2}_lo`,
                    sum(r2Diff, term(wBeatsJ2, -1), term(kStays, big2), term(wBeatsJ, big2), add(new Map(), active, -big2)),
                    '>=',
                    r2Rhs - big2 * count,
                  ),
                );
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
            // ceq_i is 1 whenever i is a level winner with at least the team's conference record (ceqlo and ceqdw have
            // it 0 otherwise).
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
          // The team beat i, z is another division's level winner the team didn't beat in every game, and z never
          // beat i and can't: no club of the three can sweep or be swept, so the tie reaches conference record and i
          // has at most the team's.
          for (const z of seeded) {
            if (idx.divOf[z] === d || beatOnly(team, z)) continue;
            if (s.h2hW[z * n + i]! > 0 || openBetween(z, i)) continue;
            confAtMost(`swp3c_${i}_${z}`, i, sum(term(`dw_${i}`, 1), term(`dw_${z}`, 1)), 2, new Map(), false);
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
        // later round's tie (the fix above), not only d's first representative.
        rows.push(row(`ceqlv_${i}`, sum(term(`ceq_${i}`, 1), term(`eq_${i}`, -1)), '<=', 0));
        rows.push(row(`ceqpool_${i}`, sum(term(`ceq_${i}`, 1), term(`rep_${i}`, 1), term(`hgt_${d}`, -1)), '<=', 1));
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
      for (const i of pooled) {
        const d = idx.divOf[i]!;
        if (beatOnly(i, team)) {
          const active = sum(term(`wcr_${i}`, 1), term(`cnt_${i}`, -1));
          const notBeating = sum(...pooled.filter((z) => idx.divOf[z] !== d && !beatOnly(z, team)).map((z) => term(`ceq_${z}`, 1)));
          confAtMost(`swp1_${i}`, i, active, 1, notBeating, true);
          const notSwept = sum(...pooled.filter((z) => idx.divOf[z] !== d && !(beatOnly(i, z) && !openBetween(i, z))).map((z) => term(`ceq_${z}`, 1)));
          confAtMost(`swp2_${i}`, i, active, 1, notSwept, true);
        }
        // The team beat i, and z, another division's club in the team's tie and not ahead of it, is one the team
        // didn't beat in every game and that never beat i and can't: no club of the three can sweep or be swept, so
        // the tie reaches conference record and i has at most the team's.
        if (s.h2hW[team * n + i]! > 0) {
          for (const z of pooled) {
            if (idx.divOf[z] === d || beatOnly(team, z)) continue;
            if (s.h2hW[z * n + i]! > 0 || openBetween(z, i)) continue;
            const active3 = sum(term(`wcr_${i}`, 1), term(`cnt_${i}`, -1), term(`wcr_${z}`, 1), term(`cnt_${z}`, -1));
            confAtMost(`swp3c_${i}_${z}`, i, active3, 2, new Map(), false);
          }
        }
      }
    }
  }

  const lp = ['Minimize', ' obj: 0 z0', 'Subject To', ...rows.map((r) => ` ${r}`), 'Bounds', ' z0 = 0', 'Binary', ` ${[...binaries].join(' ')}`, 'End', ''].join('\n');
  return { kind: 'model', lp, games };
}

/**
 * Solves the model within `seconds` in all: `infeasible` only when HiGHS says so with presolve on and with it off;
 * the open games' results of a solution; or null (time ran out, an error, or the two disagree).
 */
export function solveModel(solver: IntegerSolver, model: { lp: string; games: number[] }, seconds: number): 'infeasible' | Outcome[] | null {
  // The two solves share the time.
  const end = performance.now() + seconds * 1000;
  const run = (presolve: 'on' | 'off') => {
    const left = (end - performance.now()) / 1000;
    if (left < 0.01) return null;
    try {
      return solver.solve(model.lp, { time_limit: left, output_flag: false, presolve });
    } catch {
      return null;
    }
  };
  const first = run('on');
  if (!first) return null;
  if (first.Status === 'Optimal' && first.Columns) {
    return model.games.map((_, k) => ((first.Columns![`h${k}`]?.Primal ?? 0) > 0.5 ? HOME_WIN : (first.Columns![`a${k}`]?.Primal ?? 0) > 0.5 ? AWAY_WIN : TIE));
  }
  if (first.Status !== 'Infeasible') return null;
  return run('off')?.Status === 'Infeasible' ? 'infeasible' : null;
}
