// Results for open games that meet linear conditions, or an exact proof that none can (D71). The exact clinch search
// asks this of strength of victory and schedule, whose order depends on games among clubs it hasn't decided.
import type { LinearCondition } from '../core/context';
import { AWAY_WIN, HOME_WIN, TIE, type Outcome } from '../types';

export type ConditionsAnswer =
  | { feasible: true; results: Map<number, Outcome> }
  | { feasible: false }
  | { feasible: null; lean: Map<number, number> };

/**
 * Looks for results that meet every condition with a short primal-dual search: each condition carries a weight, every
 * game takes the result that serves the weighted sum best, and the weights of conditions left unmet grow.
 * - `feasible: true`: results that meet them all, checked exactly.
 * - `feasible: false`: only with an exact proof (Farkas). Whole nonnegative multipliers add the conditions into one
 *   that no home points between 0 and 2 can meet, so no results can meet them all.
 * - `feasible: null`: undecided. Each game's lean (its average home points in the search, minus 1; above 0 leans to
 *   the home club) orders a branch on it.
 * Coefficients and right sides are whole numbers. Both answers are checked from them in exact integers (BigInt), so
 * floating-point rounding in the search can only cost an answer, never make a wrong one.
 */
export function meetConditions(conditions: readonly LinearCondition[], rounds = 48): ConditionsAnswer {
  const m = conditions.length;
  if (m === 0) return { feasible: true, results: new Map() };
  if (!conditions.every((c) => Number.isSafeInteger(c.rhs) && c.coef.every(Number.isSafeInteger))) {
    throw new Error('conditions on open games need whole-number coefficients');
  }
  const column = new Map<number, number>();
  const games: number[] = [];
  for (const c of conditions) {
    for (const g of c.games) {
      if (column.has(g)) continue;
      column.set(g, games.length);
      games.push(g);
    }
  }
  const k = games.length;
  const a = conditions.map((c) => {
    const row = new Float64Array(k);
    c.games.forEach((g, t) => (row[column.get(g)!]! += c.coef[t]!));
    return row;
  });
  // A condition's weight counts relative to its size, so one with large numbers doesn't swamp the rest.
  const scale = conditions.map((c) => c.coef.reduce((sum, x) => sum + Math.abs(x), Math.abs(c.rhs)) || 1);
  const lhs = (r: number, x: ArrayLike<number>) => {
    let v = 0;
    for (let j = 0; j < k; j++) v += a[r]![j]! * x[j]!;
    return v;
  };
  // Each condition's coefficients per game, added up exactly, for the checks.
  const exact = conditions.map((c) => {
    const row = new Map<number, bigint>();
    c.games.forEach((g, t) => {
      const j = column.get(g)!;
      row.set(j, (row.get(j) ?? 0n) + BigInt(c.coef[t]!));
    });
    return row;
  });
  // Quickly in floating point, then exactly.
  const meetsAll = (x: ArrayLike<number>) =>
    conditions.every((c, r) => lhs(r, x) >= c.rhs) &&
    conditions.every((c, r) => {
      let v = 0n;
      for (const [j, coef] of exact[r]!) v += coef * BigInt(x[j]!);
      return v >= BigInt(c.rhs);
    });
  const resultsOf = (x: ArrayLike<number>) => new Map(games.map((g, j): [number, Outcome] => [g, x[j] === 2 ? HOME_WIN : x[j] === 0 ? AWAY_WIN : TIE]));
  // Multipliers proportional to the weights, rounded to whole numbers: the combined condition's left side is at most
  // the sum of its positive coefficients times 2, which must fall short of its right side.
  const proves = (weight: Float64Array) => {
    const per = conditions.map((_, r) => weight[r]! / scale[r]!);
    const most = Math.max(...per);
    if (!(most > 0)) return false;
    const mult = per.map((w) => BigInt(Math.round((w / most) * 1_000_000)));
    let right = 0n;
    conditions.forEach((c, r) => (right += mult[r]! * BigInt(c.rhs)));
    const combined = new Array<bigint>(k).fill(0n);
    exact.forEach((row, r) => {
      for (const [j, coef] of row) combined[j]! += mult[r]! * coef;
    });
    let left = 0n;
    for (const coef of combined) if (coef > 0n) left += 2n * coef;
    return left < right;
  };

  const weight = new Float64Array(m).fill(1 / m);
  const x = new Int8Array(k);
  const average = new Float64Array(k);
  const rounded = new Int8Array(k);
  const total = m === 1 ? 1 : rounds; // one condition: the best results for it decide at once
  for (let round = 1; round <= total; round++) {
    for (let j = 0; j < k; j++) {
      let slope = 0;
      for (let r = 0; r < m; r++) slope += (weight[r]! / scale[r]!) * a[r]![j]!;
      x[j] = slope > 0 ? 2 : slope < 0 ? 0 : 1;
    }
    if (meetsAll(x)) return { feasible: true, results: resultsOf(x) };
    // These results do best for the weighted sum: if it still falls short, no results meet every condition.
    let best = 0;
    for (let r = 0; r < m; r++) best += (weight[r]! / scale[r]!) * (lhs(r, x) - conditions[r]!.rhs);
    if (best < 0 && proves(weight)) return { feasible: false };
    for (let j = 0; j < k; j++) average[j]! += (x[j]! - average[j]!) / round;
    if (round % 4 === 0 || round === total) {
      for (let j = 0; j < k; j++) rounded[j] = Math.round(average[j]!);
      if (meetsAll(rounded)) return { feasible: true, results: resultsOf(rounded) };
    }
    let sum = 0;
    for (let r = 0; r < m; r++) {
      const short = (conditions[r]!.rhs - lhs(r, x)) / scale[r]!;
      if (short > 0) weight[r]! *= Math.exp(Math.min(4, 12 * short));
      sum += weight[r]!;
    }
    for (let r = 0; r < m; r++) weight[r]! /= sum;
  }
  return { feasible: null, lean: new Map(games.map((g, j) => [g, average[j]! - 1])) };
}
