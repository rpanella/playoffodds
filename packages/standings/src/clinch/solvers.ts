// Two candidate searches for the clinch spike (features/14 §3), plus brute force as the oracle.
import { counts, goal, type ClinchProblem, type SearchResult } from './problem';

/** Every combination of the branching games' results. For tests: 3^k grows fast. */
export function bruteForce(pr: ClinchProblem, maxGames = 14): SearchResult {
  if (pr.branch.length > maxGames) throw new Error(`brute force over ${pr.branch.length} games`);
  const p = [...pr.points];
  const y: boolean[] = new Array(p.length).fill(false);
  let nodes = 0;
  const rec = (g: number): boolean => {
    nodes++;
    if (g === pr.branch.length) {
      for (let k = 0; k < p.length; k++) y[k] = counts(pr, k, p[k]!);
      return goal(pr, y);
    }
    const [h, a] = pr.branch[g]!;
    for (const [dh, da] of OUTCOMES) {
      p[h]! += dh;
      p[a]! += da;
      const hit = rec(g + 1);
      p[h]! -= dh;
      p[a]! -= da;
      if (hit) return true;
    }
    return false;
  };
  return { found: rec(0), nodes };
}

/** Home win, away win, tie: points to [home, away]. */
const OUTCOMES: readonly (readonly [number, number])[] = [[2, 0], [0, 2], [1, 1]];

/**
 * Depth-first search over the branching games with per-team bounds. A team's final points lie between
 * its points so far and that plus 2 per undecided game. The goal is monotone, so if it fails with every
 * possible flag set as favorably as the bounds allow, the subtree is pruned; if it holds with every flag
 * as unfavorably as they allow, any completion of the subtree is a witness. Games of a club whose flag is
 * settled are set at once by dominance, so the search only branches on games between unsettled clubs.
 */
export function branchAndBound(pr: ClinchProblem, deadline = Infinity): SearchResult {
  // Making the division or the top seed needs every club that can matter to stay below the team: a flow problem.
  if (pr.mode === 'make' && pr.target !== 'playoffs') return { found: allStayBelow(pr), nodes: 1 };
  const n = pr.points.length;
  const p = [...pr.points];
  const left = new Int32Array(n);
  for (const [h, a] of pr.branch) {
    left[h]!++;
    left[a]!++;
  }
  const yLo: boolean[] = new Array(n);
  const yHi: boolean[] = new Array(n);
  const done = new Uint8Array(pr.branch.length);
  let nodes = 0;
  let gaveUp = false;
  // For a `miss` search, more flags help: optimistic = flags at max points, pessimistic = at min.
  // For a `make` search, fewer flags help: optimistic = at min, pessimistic = at max.
  const miss = pr.mode === 'miss';

  // Games set by dominance (below), with the points given to the home club, undone when the search leaves the node.
  const fixedGames: number[] = [];
  const fixedHome: number[] = [];
  const setGame = (g: number, dh: number) => {
    const [h, a] = pr.branch[g]!;
    done[g] = 1;
    left[h]!--;
    left[a]!--;
    p[h]! += dh;
    p[a]! += 2 - dh;
    fixedGames.push(g);
    fixedHome.push(dh);
  };
  const undoTo = (mark: number) => {
    while (fixedGames.length > mark) {
      const g = fixedGames.pop()!;
      const dh = fixedHome.pop()!;
      const [h, a] = pr.branch[g]!;
      done[g] = 0;
      left[h]!++;
      left[a]!++;
      p[h]! -= dh;
      p[a]! -= 2 - dh;
    }
  };

  const rec = (): boolean => {
    if (gaveUp) return false;
    if ((++nodes & 1023) === 0 && performance.now() > deadline) {
      gaveUp = true;
      return false;
    }
    const mark = fixedGames.length;
    try {
      // Dominance (D69). A club whose flag is settled (the same at its fewest and most points) keeps it whatever its
      // games give it, and a club's flag depends only on its own points. So a game between a settled club and one
      // that isn't gives the unsettled club the result that helps the search (all 2 points in a miss search, none in
      // a make search): any witness with another result is still one with this, since the goal is monotone. A game
      // between two settled clubs can't matter. Setting them can settle more clubs, so this repeats.
      for (let changed = true; changed; ) {
        for (let k = 0; k < n; k++) {
          yLo[k] = counts(pr, k, p[k]!);
          yHi[k] = counts(pr, k, p[k]! + 2 * left[k]!);
        }
        if (!goal(pr, miss ? yHi : yLo)) return false; // even the best case fails
        if (goal(pr, miss ? yLo : yHi)) return true; // even the worst case works: any completion is a witness
        changed = false;
        for (let g = 0; g < pr.branch.length; g++) {
          if (done[g]) continue;
          const [h, a] = pr.branch[g]!;
          const hOpen = yLo[h] !== yHi[h];
          const aOpen = yLo[a] !== yHi[a];
          if (hOpen && aOpen) continue;
          setGame(g, hOpen ? (miss ? 2 : 0) : aOpen ? (miss ? 0 : 2) : 2);
          changed = true;
        }
      }

      // Branch on a game between two unsettled clubs (every other game is set), preferring clubs with fewer games left
      // (tighter bounds). One always remains: an unsettled club has a game left, and it isn't set.
      let undecided = -1;
      let undecidedScore = -Infinity;
      for (let g = 0; g < pr.branch.length; g++) {
        if (done[g]) continue;
        const [h, a] = pr.branch[g]!;
        const score = -Math.min(left[h]!, left[a]!);
        if (score > undecidedScore) {
          undecidedScore = score;
          undecided = g;
        }
      }
      if (undecided < 0) return false;
      const [h, a] = pr.branch[undecided]!;
      done[undecided] = 1;
      left[h]!--;
      left[a]!--;
      try {
        for (const [dh, da] of OUTCOMES) {
          p[h]! += dh;
          p[a]! += da;
          const hit = rec();
          p[h]! -= dh;
          p[a]! -= da;
          if (hit) return true;
        }
        return false;
      } finally {
        done[undecided] = 0;
        left[h]!++;
        left[a]!++;
      }
    } finally {
      undoTo(mark);
    }
  };

  const found = rec();
  return { found: gaveUp ? null : found, nodes };
}

/**
 * Whether the branching games can end so that no club counts against the team: the baseball-elimination question
 * (Schwartz 1966), answered as a flow instead of a search. Each game hands out 2 points (2-0, 1-1 or 0-2, so ties
 * are covered), and each club can take points until it would count. Searching game by game can take minutes when
 * the answer is no (2024 NYG's top seed after week 10: 48 million nodes); the flow takes microseconds.
 */
export function allStayBelow(pr: ClinchProblem): boolean {
  return stayBelowTight(pr) !== null;
}

/**
 * `allStayBelow`, and when every club can stay below, the tight ones (D72): per contender, 1 if no point it takes can
 * move, along the flow's residual paths, to a club with room to spare. By max-flow min-cut, in every way the games can
 * end with no club counting, the tight clubs end at exactly their most points, all of them from games among
 * themselves. Null when some club must count.
 */
export function stayBelowTight(pr: ClinchProblem): Uint8Array | null {
  const n = pr.points.length;
  const room = new Int32Array(n);
  for (let k = 0; k < n; k++) {
    // The most final points that don't count: p * teamGames below (or, when level doesn't count, up to) the team's.
    const limit = pr.teamPoints * pr.games[k]!;
    const most = (pr.level?.[k] ?? pr.levelCounts) ? Math.ceil(limit / pr.teamGames) - 1 : Math.floor(limit / pr.teamGames);
    room[k] = most - pr.points[k]!;
    if (room[k]! < 0) return null;
  }
  const m = pr.branch.length;
  const placed = new Int8Array(m); // points of each game handed out so far
  const toHome = new Int8Array(m); // of those, the home club's; the away club has the rest
  const gamesOf: number[][] = Array.from({ length: n }, () => []);
  pr.branch.forEach(([h, a], g) => {
    gamesOf[h]!.push(g);
    gamesOf[a]!.push(g);
  });
  const from = new Int32Array(n); // breadth-first search: the game whose point moved to this club, or -1 for a start
  const prev = new Int32Array(n);
  const queue = new Int32Array(n);

  // Place one point of game g, moving points of other games along a path of clubs if both of its clubs are full.
  const place = (g: number): boolean => {
    const [h, a] = pr.branch[g]!;
    from.fill(-2);
    let head = 0, tail = 0;
    for (const c of [h, a]) {
      if (from[c] !== -2) continue;
      from[c] = -1;
      queue[tail++] = c;
    }
    while (head < tail) {
      const c = queue[head++]!;
      if (room[c]! > 0) {
        // Give the point to c, and walk back: each club on the path passes one point of its game on.
        room[c]!--;
        for (let d = c; ; ) {
          const via = from[d]!;
          if (via === -1) {
            placed[g]!++;
            if (d === h) toHome[g]!++;
            return true;
          }
          toHome[via]! += pr.branch[via]![0] === d ? 1 : -1;
          d = prev[d]!;
        }
      }
      // A point c holds from another game can move to that game's other club.
      for (const x of gamesOf[c]!) {
        const [xh, xa] = pr.branch[x]!;
        const held = xh === c ? toHome[x]! : placed[x]! - toHome[x]!;
        const other = xh === c ? xa : xh;
        if (held === 0 || from[other] !== -2) continue;
        from[other] = x;
        prev[other] = c;
        queue[tail++] = other;
      }
    }
    return false;
  };
  for (let g = 0; g < m; g++) if (!place(g) || !place(g)) return null;

  // Clubs that could shed a point: those with room to spare, and, backwards along the residual paths, any club holding
  // a point of a game against one that could. The rest are tight.
  const sheds = new Uint8Array(n);
  let head = 0, tail = 0;
  for (let k = 0; k < n; k++) {
    if (room[k]! > 0) {
      sheds[k] = 1;
      queue[tail++] = k;
    }
  }
  while (head < tail) {
    const c = queue[head++]!;
    for (const x of gamesOf[c]!) {
      const [xh, xa] = pr.branch[x]!;
      const other = xh === c ? xa : xh;
      const held = xh === other ? toHome[x]! : placed[x]! - toHome[x]!;
      if (sheds[other] || held === 0) continue;
      sheds[other] = 1;
      queue[tail++] = other;
    }
  }
  return sheds.map((x) => 1 - x);
}

/** The HiGHS loader's solver, for `integerProgram`. */
export interface LpSolver {
  solve(lp: string, options?: Record<string, unknown>): { Status: string };
}

/**
 * The same question as a feasibility integer program in CPLEX LP format: one binary per game outcome,
 * one per contender ("counts against the team"), one per division ("has a team that counts").
 */
export function integerProgram(pr: ClinchProblem, highs: LpSolver, timeLimitSeconds = 5): SearchResult {
  const lp = toLp(pr);
  const status = highs.solve(lp, { time_limit: timeLimitSeconds, output_flag: false }).Status;
  if (status === 'Optimal') return { found: true, nodes: 0 };
  if (status === 'Infeasible') return { found: false, nodes: 0 };
  return { found: null, nodes: 0 };
}

export function toLp(pr: ClinchProblem): string {
  const n = pr.points.length;
  const rows: string[] = [];
  const binaries: string[] = [];
  // Points each contender gains from branching games, as linear terms.
  const terms: string[][] = Array.from({ length: n }, () => []);
  pr.branch.forEach(([h, a], g) => {
    binaries.push(`h${g}`, `a${g}`, `t${g}`);
    rows.push(`g${g}: h${g} + a${g} + t${g} = 1`);
    terms[h]!.push(`2 h${g}`, `1 t${g}`);
    terms[a]!.push(`2 a${g}`, `1 t${g}`);
  });

  const sum = (vars: string[]) => (vars.length ? vars.join(' + ') : '0 h_none');
  for (let k = 0; k < n; k++) {
    binaries.push(`y${k}`);
    // Compare final percentages: points_k / games_k against the team's, cross-multiplied.
    const scaled = terms[k]!.map((t) => t.replace(/^(\d+) /, (_, c) => `${Number(c) * pr.teamGames} `));
    const base = pr.points[k]! * pr.teamGames - pr.teamPoints * pr.games[k]!; // value with no branching points
    const m = 2 * terms[k]!.length * pr.teamGames + Math.abs(base) + 1;
    // Counting needs a margin of at least 0 (level counts) or 1 (strictly better), in cross-multiplied units.
    const margin = (pr.level?.[k] ?? pr.levelCounts) ? 0 : 1;
    if (pr.mode === 'miss') {
      // y = 1 only if it counts: base + scaled - m(1 - y) >= margin.
      rows.push(`c${k}: ${[...scaled, `-${m} y${k}`].join(' + ').replace(/\+ -/g, '- ')} >= ${margin - base - m}`);
    } else {
      // y = 0 only if it doesn't count: base + scaled - m y <= margin - 1.
      rows.push(`c${k}: ${[...scaled, `-${m} y${k}`].join(' + ').replace(/\+ -/g, '- ')} <= ${margin - 1 - base}`);
    }
  }
  const all = Array.from({ length: n }, (_, k) => `y${k}`);
  const rivals = all.filter((_, k) => pr.rival[k]);
  for (let d = 0; d < pr.divisions; d++) binaries.push(`w${d}`);
  const inDivision = (d: number) => all.filter((_, k) => pr.division[k] === d);
  const wildCardTerms = [...all, ...Array.from({ length: pr.divisions }, (_, d) => `-1 w${d}`)].join(' + ').replace(/\+ -1 /g, '- ');

  if (pr.mode === 'miss') {
    if (pr.target === 'division') rows.push(`goal: ${sum(rivals)} >= 1`);
    else if (pr.target === 'top_seed') rows.push(`goal: ${sum(all)} >= 1`);
    else {
      rows.push(`rival: ${sum(rivals)} >= 1`);
      for (let d = 0; d < pr.divisions; d++) for (const y of inDivision(d)) rows.push(`wd${d}${y}: w${d} - ${y} >= 0`);
      rows.push(`goal: ${wildCardTerms} >= ${pr.wildCards}`);
    }
  } else if (pr.target === 'division') {
    rows.push(`goal: ${sum(rivals)} <= 0`);
  } else if (pr.target === 'top_seed') {
    rows.push(`goal: ${sum(all)} <= 0`);
  } else {
    // In unless a rival is above (then it isn't the division winner) and enough teams outrank it for a wild card.
    binaries.push('u');
    const big = n + 1;
    for (let d = 0; d < pr.divisions; d++) rows.push(`wd${d}: w${d} - ${sum(inDivision(d)).replace(/ \+ /g, ' - ')} <= 0`);
    rows.push(`rival: ${sum(rivals)} - ${big} u <= 0`);
    rows.push(`goal: ${wildCardTerms} + ${big} u <= ${pr.wildCards - 1 + big}`);
  }

  return ['Minimize', ' obj: 0 h_none', 'Subject To', ...rows.map((r) => ` ${r}`), 'Bounds', ' h_none = 0', 'Binary', ` ${binaries.join(' ')}`, 'End', ''].join('\n');
}
