import { NeedGames, type LinearCondition, type OpenStep, type TieContext } from './context';
import type { SeasonState } from './season';

/**
 * One tiebreak step. `apply` returns the clubs that survive it (all of them when the step
 * doesn't separate anyone or doesn't apply). Steps with `needs` are handled by the procedure:
 * `scores` runs only when every applied game has a score, `touchdowns` is never available
 * (SportsCrunch doesn't record touchdowns), and `coin` is the final toss.
 */
export interface Step {
  id: string;
  needs?: 'scores' | 'touchdowns' | 'coin';
  apply?(clubs: number[], ctx: TieContext): number[];
}

/** Survivors with the best num/den. Not applicable (everyone survives) if any den is zero. */
function bestRatio(clubs: number[], num: number[], den: number[]): number[] {
  for (const d of den) if (d === 0) return clubs;
  let best = 0;
  for (let i = 1; i < clubs.length; i++) {
    if (num[i]! * den[best]! > num[best]! * den[i]!) best = i;
  }
  return clubs.filter((_, i) => num[i]! * den[best]! === num[best]! * den[i]!);
}

function bestValue(clubs: number[], values: number[], higherIsBetter: boolean): number[] {
  const target = higherIsBetter ? Math.max(...values) : Math.min(...values);
  return clubs.filter((_, i) => values[i] === target);
}

/** Opponents every club in `clubs` has played (played games only). */
function commonOpponents(clubs: number[], ctx: TieContext): Uint8Array {
  const { idx, s } = ctx;
  const n = s.n;
  const count = new Int32Array(n);
  const seen = new Int32Array(n).fill(-1);
  for (let k = 0; k < clubs.length; k++) {
    const c = clubs[k]!;
    for (const g of idx.teamGames[c]!) {
      if (s.result[g] === 0) continue;
      const o = idx.home[g] === c ? idx.away[g]! : idx.home[g]!;
      if (seen[o] !== k) {
        seen[o] = k;
        count[o]!++;
      }
    }
  }
  const common = new Uint8Array(n);
  for (let o = 0; o < n; o++) if (count[o] === clubs.length) common[o] = 1;
  return common;
}

/**
 * Under a lazy projection (the status-first search, D80), throws `NeedGames` with the open games of `clubs` that pass
 * `relevant`, games between two of the clubs first.
 */
function requireDecided(clubs: number[], ctx: TieContext, relevant: (g: number, club: number) => boolean): void {
  if (!ctx.projection?.lazy) return;
  const { idx, s } = ctx;
  const between: number[] = [];
  const others: number[] = [];
  for (const c of clubs) {
    for (const g of idx.teamGames[c]!) {
      if (s.result[g] !== 0 || !relevant(g, c)) continue;
      const o = idx.home[g] === c ? idx.away[g]! : idx.home[g]!;
      const list = clubs.includes(o) ? between : others;
      if (!list.includes(g)) list.push(g);
    }
  }
  if (between.length + others.length > 0) throw new NeedGames([...between, ...others]);
}

/** Opponents every club in `clubs` meets over its full schedule, played or not: its common opponents at season's end. */
function scheduledCommonOpponents(clubs: number[], ctx: TieContext): Uint8Array {
  const { idx, s } = ctx;
  const n = s.n;
  const count = new Int32Array(n);
  const seen = new Int32Array(n).fill(-1);
  for (let k = 0; k < clubs.length; k++) {
    const c = clubs[k]!;
    for (const g of idx.teamGames[c]!) {
      const o = idx.home[g] === c ? idx.away[g]! : idx.home[g]!;
      if (seen[o] !== k) {
        seen[o] = k;
        count[o]!++;
      }
    }
  }
  const common = new Uint8Array(n);
  for (let o = 0; o < n; o++) if (count[o] === clubs.length) common[o] = 1;
  return common;
}

function opponent(ctx: TieContext, g: number, team: number): number {
  return ctx.idx.home[g] === team ? ctx.idx.away[g]! : ctx.idx.home[g]!;
}

/** Best percentage in games among the tied clubs (two-club "games between", multi-club "games among"). */
export const headToHead: Step = {
  id: 'head_to_head',
  apply(clubs, ctx) {
    const { s } = ctx;
    requireDecided(clubs, ctx, (g, c) => clubs.includes(opponent(ctx, g, c)));
    const n = s.n;
    const num: number[] = [];
    const den: number[] = [];
    for (const c of clubs) {
      let w = 0, l = 0, t = 0;
      for (const o of clubs) {
        if (o === c) continue;
        w += s.h2hW[c * n + o]!;
        l += s.h2hW[o * n + c]!;
        t += s.h2hT[c * n + o]!;
      }
      num.push(2 * w + t);
      den.push(2 * (w + l + t));
    }
    return bestRatio(clubs, num, den);
  },
};

/** Wild card, three or more clubs: a club that beat each of the others advances; one that lost to each is eliminated. */
export const headToHeadSweep: Step = {
  id: 'head_to_head_sweep',
  apply(clubs, ctx) {
    const { s } = ctx;
    requireDecided(clubs, ctx, (g, c) => clubs.includes(opponent(ctx, g, c)));
    const n = s.n;
    const sweptBy = (c: number, o: number) => s.h2hW[c * n + o]! > 0 && s.h2hW[o * n + c]! === 0 && s.h2hT[c * n + o]! === 0;
    const sweepers = clubs.filter((c) => clubs.every((o) => o === c || sweptBy(c, o)));
    if (sweepers.length === 1) return sweepers;
    const swept = new Set(clubs.filter((c) => clubs.every((o) => o === c || sweptBy(o, c))));
    if (swept.size === 0 || swept.size === clubs.length) return clubs;
    return clubs.filter((c) => !swept.has(c));
  },
};

export const divisionPct: Step = {
  id: 'division_record',
  apply(clubs, ctx) {
    const { s } = ctx;
    requireDecided(clubs, ctx, (g) => ctx.idx.divisionGame[g] === 1);
    return bestRatio(clubs, clubs.map((c) => 2 * s.dw[c]! + s.dt[c]!), clubs.map((c) => 2 * (s.dw[c]! + s.dl[c]! + s.dt[c]!)));
  },
};

export const conferencePct: Step = {
  id: 'conference_record',
  apply(clubs, ctx) {
    const { s, projection } = ctx;
    if (projection?.confPoints) {
      const num: number[] = [];
      const den: number[] = [];
      for (const c of clubs) {
        let open = 0;
        for (const g of ctx.idx.teamGames[c]!) if (s.result[g] === 0 && ctx.idx.conferenceGame[g] === 1) open++;
        num.push(open === 0 ? 2 * s.cw[c]! + s.ct[c]! : projection.confPoints(c));
        den.push(2 * (s.cw[c]! + s.cl[c]! + s.ct[c]! + open));
      }
      return bestRatio(clubs, num, den);
    }
    requireDecided(clubs, ctx, (g) => ctx.idx.conferenceGame[g] === 1);
    return bestRatio(clubs, clubs.map((c) => 2 * s.cw[c]! + s.ct[c]!), clubs.map((c) => 2 * (s.cw[c]! + s.cl[c]! + s.ct[c]!)));
  },
};

/** Best percentage in common games; `minimum` games per club for the step to apply (wild card: 4). */
export function commonGamesPct(minimum = 0): Step {
  return {
    id: minimum > 0 ? `common_games_min_${minimum}` : 'common_games',
    apply(clubs, ctx) {
      const { idx, s } = ctx;
      if (ctx.projection?.lazy) {
        const scheduled = scheduledCommonOpponents(clubs, ctx);
        requireDecided(clubs, ctx, (g, c) => scheduled[opponent(ctx, g, c)] === 1);
      }
      const common = commonOpponents(clubs, ctx);
      const num: number[] = [];
      const den: number[] = [];
      for (const c of clubs) {
        let w = 0, l = 0, t = 0;
        for (const g of idx.teamGames[c]!) {
          if (s.result[g] === 0 || !common[opponent(ctx, g, c)]) continue;
          const r = s.gameResultFor(g, c);
          if (r > 0) w++;
          else if (r < 0) l++;
          else t++;
        }
        if (w + l + t < minimum) return clubs;
        num.push(2 * w + t);
        den.push(2 * (w + l + t));
      }
      return bestRatio(clubs, num, den);
    },
  };
}

/**
 * Combined percentage of the opponents in each club's `counted` games (wins for strength of victory, all games
 * for strength of schedule), one entry per game. `emptyIsZero`: a club with no counted games scores 0 instead
 * of making the step inapplicable.
 *
 * Under a projection (a clinch search) the percentages are the opponents' final ones, over full schedules, and
 * unplayed games among the opponents are still open. When the best clubs depend on them, the search either
 * branches on them or chooses which clubs come out best (`chooseSet`, D82: level with each other, strictly ahead of
 * the rest), or, without `chooseSet`, lets the resolver pick one among the clubs that could come out best.
 */
function opponentsPct(id: string, counted: (s: SeasonState, g: number, c: number) => boolean, emptyIsZero: boolean): Step {
  return {
    id,
    apply(clubs, ctx) {
      const { idx, s, projection } = ctx;
      if (!projection) {
        const num: number[] = [];
        const den: number[] = [];
        for (const c of clubs) {
          let a = 0, b = 0;
          for (const g of idx.teamGames[c]!) {
            if (!counted(s, g, c)) continue;
            const o = opponent(ctx, g, c);
            a += s.pctNum(o);
            b += s.pctDen(o);
          }
          num.push(a);
          den.push(b === 0 && emptyIsZero ? 1 : b);
        }
        return bestRatio(clubs, num, den);
      }

      const own = clubs.flatMap((c) => idx.teamGames[c]!.filter((g) => s.result[g] === 0));
      if (own.length > 0) throw new NeedGames([...new Set(own)]);
      // The step's analysis depends only on the state and the clubs, so a search keeps it for every way it runs at a leaf
      // (`projection.cache`). It takes its own copy of the clubs: the caller's array is a tie group that shrinks as
      // places are picked.
      const build = (clubs: number[]) => {
        // Each club's value is its opponents' points over a fixed total (2 per opponent game, full schedules).
        const coef = clubs.map(() => new Map<number, number>()); // opponent -> entries
        const base: number[] = [];
        const den: number[] = [];
        let anyEmpty = false;
        clubs.forEach((c, k) => {
          let a = 0, b = 0;
          for (const g of idx.teamGames[c]!) {
            if (!counted(s, g, c)) continue;
            const o = opponent(ctx, g, c);
            a += s.pctNum(o);
            b += 2 * idx.teamGames[o]!.length;
            coef[k]!.set(o, (coef[k]!.get(o) ?? 0) + 1);
          }
          if (b === 0) anyEmpty = true;
          base.push(a);
          den.push(b === 0 ? 1 : b);
        });
        if (anyEmpty && !emptyIsZero) return { early: 'all' as const };

        // den_j·value_i − den_i·value_j has the sign of value_i − value_j and is linear in each open game's result x, the
        // home club's points (0, 1 or 2): a constant plus weight·x per game that moves it.
        const linear0 = (i: number, j: number) => {
          const w = (o: number) => (coef[i]!.get(o) ?? 0) * den[j]! - (coef[j]!.get(o) ?? 0) * den[i]!;
          let constant = base[i]! * den[j]! - base[j]! * den[i]!;
          const games: number[] = [];
          const weights: number[] = [];
          const seen = new Set<number>();
          for (const m of [coef[i]!, coef[j]!]) {
            for (const o of m.keys()) {
              for (const g of idx.teamGames[o]!) {
                if (s.result[g] !== 0 || seen.has(g)) continue;
                seen.add(g);
                const hw = w(idx.home[g]!);
                const aw = w(idx.away[g]!);
                constant += 2 * aw;
                if (hw !== aw) {
                  games.push(g);
                  weights.push(hw - aw);
                }
              }
            }
          }
          return { constant, games, weights };
        };
        const forms = new Map<number, ReturnType<typeof linear0>>();
        const linear = (i: number, j: number) => {
          let form = forms.get(i * clubs.length + j);
          if (!form) forms.set(i * clubs.length + j, (form = linear0(i, j)));
          return form;
        };
        // Its exact range over every completion adds up game by game. `spread` collects how much each game moves it.
        const range = (i: number, j: number, spread?: Map<number, number>): [number, number] => {
          const { constant, games, weights } = linear(i, j);
          let lo = constant;
          let hi = constant;
          games.forEach((g, k) => {
            const swing = 2 * weights[k]!;
            lo += Math.min(0, swing);
            hi += Math.max(0, swing);
            if (spread) spread.set(g, (spread.get(g) ?? 0) + Math.abs(swing));
          });
          return [lo, hi];
        };
        const k = clubs.length;
        // The status-first search knows more about the completions (every club keeps its place): where a range straddles
        // 0, its exact bounds over them.
        const exact = (i: number, j: number): [number, number] => {
          const [lo, hi] = range(i, j);
          if (!projection.linearMax || !(lo < 0 && hi >= 0)) return [lo, hi];
          const start = BigInt(base[i]! * den[j]! - base[j]! * den[i]!);
          const arr = new BigInt64Array(s.n);
          for (const [o, m] of coef[i]!) arr[o]! += BigInt(m * den[j]!);
          for (const [o, m] of coef[j]!) arr[o]! -= BigInt(m * den[i]!);
          const top = start + projection.linearMax(arr);
          for (let o = 0; o < arr.length; o++) arr[o] = -arr[o]!;
          const bot = start - projection.linearMax(arr);
          return [Number(bot), Number(top)];
        };
        const ranges = clubs.map((_, i) => clubs.map((_, j) => (i === j ? ([0, 0] as [number, number]) : exact(i, j))));
        // Surely best: at least level with everyone in every completion. Surely not: someone is always better.
        const surelyBest = clubs.map((_, i) => ranges[i]!.every(([lo], j) => j === i || lo >= 0));
        const surelyNot = clubs.map((_, i) => ranges[i]!.some(([, hi], j) => j !== i && hi < 0));
        if (clubs.every((_, i) => surelyBest[i] || surelyNot[i])) return { early: clubs.filter((_, i) => surelyBest[i]) };
        const spread = new Map<number, number>();
        for (let i = 0; i < k; i++) {
          for (let j = 0; j < k; j++) {
            const [lo, hi] = ranges[i]![j]!;
            if (i !== j && lo < 0 && hi >= 0) range(i, j, spread);
          }
        }
        const games = [...spread.entries()].sort((x, y) => y[1] - x[1]).map(([g]) => g);
        // The resolver's pick, as conditions on the open games: at least level with each club it isn't surely level with.
        const step: OpenStep = {
          conditionsFor(winner) {
            const i = clubs.indexOf(winner);
            return clubs.flatMap((_, j) => {
              if (i < 0 || j === i || ranges[i]![j]![0] >= 0) return [];
              const form = linear(i, j);
              return [{ games: form.games, coef: form.weights, rhs: -form.constant }];
            });
          },
        };
        return { early: null, coef, base, den, linear, ranges, surelyNot, games, step, k };
      };
      type Built = Extract<ReturnType<typeof build>, { early: null }>;
      const cacheKey = projection.cache ? `${id}|${clubs.join(',')}` : '';
      let built = projection.cache?.get(cacheKey) as ReturnType<typeof build> | undefined;
      if (!built) {
        built = build([...clubs]);
        projection.cache?.set(cacheKey, built);
      }
      if (built.early) return built.early === 'all' ? clubs : built.early;
      const { coef, base, den, linear, surelyNot, games, k } = built as Built;
      const ranges = (built as Built).ranges.map((r) => r.slice());
      const step: OpenStep = { conditionsFor: (built as Built).step.conditionsFor };
      // What this run already chose about a pair at this step narrows its range: a club's value doesn't depend on the
      // tie it is in, so a restart or a later tie comparing the same two clubs here must agree.
      const relations = projection.chooseSet ? projection.relations : undefined;
      if (relations && relations.size > 0) {
        for (let i = 0; i < k; i++) {
          for (let j = 0; j < k; j++) {
            if (i === j) continue;
            const known = relations.get(`${id}|${clubs[i]}|${clubs[j]}`);
            if (known === undefined) continue;
            const r = ranges[i]![j]!;
            ranges[i]![j] = known === 0 ? [0, 0] : known > 0 ? [Math.max(r[0], 1), Math.max(r[1], 1)] : [Math.min(r[0], -1), Math.min(r[1], -1)];
          }
        }
        const best = clubs.map((_, i) => ranges[i]!.every(([lo], j) => j === i || lo >= 0));
        const not = clubs.map((_, i) => ranges[i]!.some(([, hi], j) => j !== i && hi < 0));
        if (clubs.every((_, i) => best[i] || not[i])) return clubs.filter((_, i) => best[i]);
      }
      // Exact outcomes (D82): the clubs that come out best together. A set is possible only if every pair allows it by
      // its range: two clubs in it can be level, and a club in it can be strictly ahead of one outside (the differences
      // are whole numbers, so by at least 1). Every completion's outcome is one of these sets.
      const sets: number[][] = [];
      if (projection.chooseSet) {
        for (let mask = 1; mask < 1 << k; mask++) {
          let possible = true;
          for (let i = 0; i < k && possible; i++) {
            if ((mask & (1 << i)) === 0) continue;
            for (let j = 0; j < k && possible; j++) {
              if (j === i) continue;
              const [lo, hi] = ranges[i]![j]!;
              possible = (mask & (1 << j)) !== 0 ? lo <= 0 && hi >= 0 : hi >= 1;
            }
          }
          if (possible) sets.push(clubs.filter((_, i) => (mask & (1 << i)) !== 0));
        }
      }
      if (sets.length === 1) return sets[0]!;
      if (sets.length > 1) {
        const inSet = (index: number, i: number) => sets[index]!.includes(clubs[i]!);
        step.conditionsForSet = (index) => {
          const out: LinearCondition[] = [];
          for (let i = 0; i < k; i++) {
            if (!inSet(index, i)) continue;
            for (let j = 0; j < k; j++) {
              if (j === i) continue;
              // Level is asked as at least 0 both ways (i against j here, j against i in its turn); a side already
              // sure by its range needs no condition.
              const lo = ranges[i]![j]![0];
              const inside = inSet(index, j);
              if (inside ? lo >= 0 : lo >= 1) continue;
              const form = linear(i, j);
              out.push({ games: form.games, coef: form.weights, rhs: (inside ? 0 : 1) - form.constant });
            }
          }
          return out;
        };
        if (projection.refine(games, step)) throw new NeedGames(games);
        const index = projection.chooseSet!(sets, clubs);
        if (relations) {
          for (let i = 0; i < k; i++) {
            if (!inSet(index, i)) continue;
            for (let j = 0; j < k; j++) {
              if (j === i) continue;
              const rel = inSet(index, j) ? 0 : 1;
              relations.set(`${id}|${clubs[i]}|${clubs[j]}`, rel);
              relations.set(`${id}|${clubs[j]}|${clubs[i]}`, -rel);
            }
          }
        }
        if (projection.chose) {
          const comparisons: { weight: Int32Array; start: number }[] = [];
          for (let i = 0; i < k; i++) {
            if (!inSet(index, i)) continue;
            for (let j = 0; j < k; j++) {
              if (j === i) continue;
              const inside = inSet(index, j);
              if (inside ? ranges[i]![j]![0] >= 0 : ranges[i]![j]![0] >= 1) continue;
              const arr = new Int32Array(s.n);
              for (const [o, m] of coef[i]!) arr[o]! += m * den[j]!;
              for (const [o, m] of coef[j]!) arr[o]! -= m * den[i]!;
              comparisons.push({ weight: arr, start: base[i]! * den[j]! - base[j]! * den[i]! - (inside ? 0 : 1) });
            }
          }
          projection.chose(comparisons);
        }
        return sets[index]!;
      }
      if (projection.refine(games, step)) throw new NeedGames(games);
      const winner = ctx.resolver.decide(clubs.filter((_, i) => !surelyNot[i]), 'open_games', ctx);
      if (projection.chose) {
        const i = clubs.indexOf(winner);
        const comparisons: { weight: Int32Array; start: number }[] = [];
        for (let j = 0; j < k; j++) {
          if (j === i || surelyNot[j] || ranges[i]![j]![0] >= 0) continue;
          const arr = new Int32Array(s.n);
          for (const [o, m] of coef[i]!) arr[o]! += m * den[j]!;
          for (const [o, m] of coef[j]!) arr[o]! -= m * den[i]!;
          comparisons.push({ weight: arr, start: base[i]! * den[j]! - base[j]! * den[i]! });
        }
        projection.chose(comparisons);
      }
      return [winner];
    },
  };
}

/** Combined percentage of the opponents each club defeated, one entry per win. Tie games are not victories. */
export const strengthOfVictory: Step = opponentsPct('strength_of_victory', (s, g, c) => s.gameResultFor(g, c) === 1, true);

/** Combined percentage of every opponent played, one entry per game. */
export const strengthOfSchedule: Step = opponentsPct('strength_of_schedule', (s, g) => s.result[g] !== 0, false);

/** Rank in points scored plus rank in points allowed among `pool`; ties share the better rank. Lower wins. */
function combinedRanking(id: string, poolOf: (club: number, ctx: TieContext) => readonly number[]): Step {
  return {
    id,
    needs: 'scores',
    apply(clubs, ctx) {
      const { s } = ctx;
      const values = clubs.map((c) => {
        const pool = poolOf(c, ctx);
        let scored = 1, allowed = 1;
        for (const o of pool) {
          if (s.pf[o]! > s.pf[c]!) scored++;
          if (s.pa[o]! < s.pa[c]!) allowed++;
        }
        return scored + allowed;
      });
      return bestValue(clubs, values, false);
    },
  };
}

export const combinedRankingConference = combinedRanking('combined_ranking_conference', (c, ctx) => ctx.idx.confTeams[ctx.idx.confOf[c]!]!);
export const combinedRankingAll = combinedRanking('combined_ranking_all', (_c, ctx) => ctx.idx.teamIds.map((_, i) => i));

export const netPointsCommon: Step = {
  id: 'net_points_common',
  needs: 'scores',
  apply(clubs, ctx) {
    const { idx, s } = ctx;
    const common = commonOpponents(clubs, ctx);
    const values = clubs.map((c) => {
      let net = 0;
      for (const g of idx.teamGames[c]!) {
        if (s.result[g] === 0 || !common[opponent(ctx, g, c)]) continue;
        net += s.gameNet(g, c) ?? 0;
      }
      return net;
    });
    return bestValue(clubs, values, true);
  },
};

export const netPointsConference: Step = {
  id: 'net_points_conference',
  needs: 'scores',
  apply(clubs, ctx) {
    const { idx, s } = ctx;
    const values = clubs.map((c) => {
      let net = 0;
      for (const g of idx.teamGames[c]!) {
        if (s.result[g] === 0 || !idx.conferenceGame[g]) continue;
        net += s.gameNet(g, c) ?? 0;
      }
      return net;
    });
    return bestValue(clubs, values, true);
  },
};

export const netPointsAll: Step = {
  id: 'net_points_all',
  needs: 'scores',
  apply(clubs, { s }) {
    return bestValue(clubs, clubs.map((c) => s.pf[c]! - s.pa[c]!), true);
  },
};

export const netTouchdowns: Step = { id: 'net_touchdowns', needs: 'touchdowns' };

export const coinToss: Step = { id: 'coin_toss', needs: 'coin' };
