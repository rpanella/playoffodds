// Prime implicants of a function over games with three results, for clinching scenarios (scenarios.ts).

/**
 * A set of results for each game: per game, a bit mask of the results allowed (1 home win, 2 away win, 4 tie;
 * 7, any result, leaves the game out).
 */
export type Cube = Uint8Array;

export const ANY = 7;

/** Whether every result combination in `b` is also in `a`. */
export function covers(a: Cube, b: Cube): boolean {
  for (let v = 0; v < a.length; v++) if ((b[v]! & ~a[v]!) !== 0) return false;
  return true;
}

/** The consensus of `a` and `b` on game `v`: the results either allows there, both allow elsewhere. */
function consensus(a: Cube, b: Cube, v: number): Cube | null {
  const r = new Uint8Array(a.length);
  for (let u = 0; u < a.length; u++) {
    r[u] = u === v ? a[u]! | b[u]! : a[u]! & b[u]!;
    if (r[u] === 0) return null;
  }
  return r;
}

/** How many results a mask allows. */
const allowed = (m: number) => (m & 1) + ((m >> 1) & 1) + ((m >> 2) & 1);

/** How many games `c` sets. */
const gamesSet = (c: Cube) => c.reduce((n, m) => n + (m === ANY ? 0 : 1), 0);

/** A cube's masks as a string, to look it up. */
const keyOf = (c: Cube) => String.fromCharCode(...c);

/**
 * The cubes no other one contains, each once. A cube can contain a different one only by setting fewer games, or the
 * same games with more results allowed, so with the cubes in that order each is checked only against those kept before
 * it, and a cube kept stays. Null past `deadline`, or once more than `limit` are kept.
 */
function absorb(cubes: readonly Cube[], deadline: number, limit = Infinity): Cube[] | null {
  const ranked = cubes.map((c) => ({ c, set: gamesSet(c), results: c.reduce((n, m) => n + (m === ANY ? 0 : allowed(m)), 0) }));
  ranked.sort((x, y) => x.set - y.set || y.results - x.results);
  const kept: Cube[] = [];
  for (let i = 0; i < ranked.length; i++) {
    if ((i & 63) === 63 && performance.now() > deadline) return null;
    const c = ranked[i]!.c;
    if (!kept.some((x) => covers(x, c)) && kept.push(c) > limit) return null;
  }
  return kept;
}

/**
 * Every prime implicant of the union of `cubes` by iterated consensus (generalized to games with three results): keep
 * adding the consensus of two cubes on one game, which is inside the union whenever both are, and drop cubes another
 * contains. Quick on a few cubes; on hundreds the pairs it compares grow too fast. Null past `limit` cubes, or past
 * `deadline`.
 */
function byConsensus(cubes: readonly Cube[], limit: number, deadline: number): Cube[] | null {
  const queue = [...cubes];
  let list: Cube[] = [];
  let steps = 0;
  let taken = 0;
  while (queue.length > 0) {
    if ((++taken & 63) === 0 && performance.now() > deadline) return null;
    const c = queue.pop()!;
    if (list.some((x) => covers(x, c))) continue;
    list = list.filter((x) => !covers(c, x));
    for (const x of list) {
      for (let v = 0; v < c.length; v++) {
        const either = c[v]! | x[v]!;
        if (either === c[v] || either === x[v]) continue; // the consensus is inside c or x
        const r = consensus(c, x, v);
        if (r && !covers(c, r) && !list.some((y) => covers(y, r))) queue.push(r);
      }
    }
    list.push(c);
    if (list.length > limit || ++steps > 50 * limit) return null;
  }
  return list;
}

/**
 * The prime implicants of the intersection of two functions, from theirs. Every implicant of both lies in a prime
 * implicant of each, so in their intersection, which is an implicant of both; the primes are those intersections no
 * other one contains. A prime of one inside a prime of the other is its own only such intersection that can be prime,
 * which saves most of the pairs when the two functions share most of their primes. Null past `deadline`, past `limit`
 * primes, or past 50 times `limit` different intersections to compare (as iterated consensus stops), which can only
 * leave a list unmerged.
 */
function intersect(a: readonly Cube[], b: readonly Cube[], limit: number, deadline: number): Cube[] | null {
  if (a === b) return [...a];
  const seen = new Set<string>();
  const parts: Cube[] = [];
  const add = (c: Cube) => {
    const key = keyOf(c);
    if (seen.has(key)) return;
    seen.add(key);
    parts.push(c);
  };
  for (const x of a) {
    if (performance.now() > deadline || parts.length > 50 * limit) return null;
    if (b.some((y) => covers(y, x))) {
      add(x);
      continue;
    }
    for (const y of b) {
      if (covers(x, y)) {
        add(y);
        continue;
      }
      const r = new Uint8Array(x.length);
      let empty = false;
      for (let v = 0; v < x.length && !empty; v++) empty = (r[v] = x[v]! & y[v]!) === 0;
      if (!empty) add(r);
    }
  }
  return parts.length > 50 * limit ? null : absorb(parts, deadline, limit);
}

/** At most this many cubes, iterated consensus is quicker than splitting further. */
const CONSENSUS_CUBES = 20;

/**
 * Every prime implicant of the union of `cubes`, by splitting on one game (D81): Shannon's expansion over a game's
 * three results. On each result b, the cubes allowing it, with the game left open, give a function f_b of the other
 * games. A cube over the other games joined with a set S of results is inside the union exactly when it's inside every
 * f_b for b in S. It's prime when it's a prime implicant of the intersection of those f_b and no result could join S:
 * not a prime implicant of the intersection with one more f_b (inside it, it would be one, being prime in the wider
 * function). So the primes come from the primes of each f_b, found the same way, and of their intersections.
 * Null past `limit` cubes or past `deadline`. No part or intersection of parts has more primes than the whole: each of
 * its primes, joined with its results, lies in a prime of the whole that keeps it on the other games.
 */
function byCofactors(cubes: readonly Cube[], limit: number, deadline: number): Cube[] | null {
  if (performance.now() > deadline) return null;
  const clean = absorb(cubes, deadline);
  if (clean === null) return null;
  if (clean.length <= 1) return clean.length <= limit ? clean : null;
  if (clean.length <= CONSENSUS_CUBES) return byConsensus(clean, limit, deadline);

  // Split on the game the most cubes set, then the one leaving the smallest part.
  let game = -1;
  let best = -Infinity;
  for (let v = 0; v < clean[0]!.length; v++) {
    let set = 0;
    const holding = [0, 0, 0];
    for (const c of clean) {
      if (c[v] !== ANY) set++;
      for (let k = 0; k < 3; k++) if (c[v]! & (1 << k)) holding[k]!++;
    }
    const score = set * clean.length - Math.max(...holding);
    if (set > 0 && score > best) [game, best] = [v, score];
  }
  // Every cube left sets some game: only a cube allowing everything sets none, and it would hold all the others.

  const part = (bit: number) =>
    clean.filter((c) => c[game]! & bit).map((c) => {
      const open = Uint8Array.from(c);
      open[game] = ANY;
      return open;
    });
  const parts = [part(1), part(2), part(4)];
  const same = (x: readonly Cube[], y: readonly Cube[]) => x.length === y.length && x.every((c, i) => covers(c, y[i]!) && covers(y[i]!, c));
  // The primes of each intersection of the parts, by the set of results it takes (a bit mask, as in a cube).
  const primes = new Map<number, Cube[]>();
  for (const [k, bit] of [1, 2, 4].entries()) {
    const earlier = [0, 1].find((j) => j < k && same(parts[j]!, parts[k]!));
    const found = earlier === undefined ? byCofactors(parts[k]!, limit, deadline) : primes.get(1 << earlier)!;
    if (found === null) return null;
    primes.set(bit, found);
  }
  for (const [mask, x, y] of [[3, 1, 2], [5, 1, 4], [6, 2, 4], [7, 3, 4]] as const) {
    const found = intersect(primes.get(x)!, primes.get(y)!, limit, deadline);
    if (found === null) return null;
    primes.set(mask, found);
  }
  // A prime of a wider intersection holding a prime of this one is that prime (it's prime here too), so a lookup finds
  // the ones that could take another result.
  const keys = new Map<number, Set<string>>();
  const keysOf = (mask: number) => {
    if (!keys.has(mask)) keys.set(mask, new Set(primes.get(mask)!.map(keyOf)));
    return keys.get(mask)!;
  };
  const out: Cube[] = [];
  for (const mask of [7, 3, 5, 6, 1, 2, 4]) {
    if (performance.now() > deadline) return null;
    const wider = [1, 2, 4].filter((bit) => (mask & bit) === 0).map((bit) => keysOf(mask | bit));
    for (const c of primes.get(mask)!) {
      const key = keyOf(c);
      if (wider.some((set) => set.has(key))) continue;
      const joined = Uint8Array.from(c);
      joined[game] = mask;
      if (out.push(joined) > limit) return null;
    }
  }
  return out;
}

/**
 * Every prime implicant of the function that is true exactly on the union of `cubes`: each cube inside the union
 * that no wider one inside it contains. Returns null past `limit` cubes, when the list would be too long to be of use,
 * or past `deadline` (a `performance.now()` time).
 */
export function primeImplicants(cubes: readonly Cube[], limit = 2000, deadline = Infinity): Cube[] | null {
  return byCofactors(cubes, limit, deadline);
}

/** Whether some result combination is in both `a` and `b`. */
export function meets(a: Cube, b: Cube): boolean {
  for (let v = 0; v < a.length; v++) if ((a[v]! & b[v]!) === 0) return false;
  return true;
}

/**
 * Whether every combination in `c` is in some cube of `cubes`, splitting `c` game by game where no single cube holds
 * it. Past `budget.steps` splits it answers false, which only ever keeps a cube that could have gone.
 */
function coveredBy(c: Cube, cubes: readonly Cube[], budget: { steps: number }): boolean {
  const meeting = cubes.filter((x) => meets(x, c));
  if (meeting.length === 0) return false;
  if (meeting.some((x) => covers(x, c))) return true;
  if (--budget.steps < 0) return false;
  // Split on a game where the first cube meeting `c` allows fewer results than `c` does.
  const x = meeting[0]!;
  let v = 0;
  while ((c[v]! & ~x[v]!) === 0) v++;
  for (const bit of [1, 2, 4]) {
    if ((c[v]! & bit) === 0) continue;
    const part = Uint8Array.from(c);
    part[v] = bit;
    if (!coveredBy(part, meeting, budget)) return false;
  }
  return true;
}

/**
 * The cubes less those the others cover between them, so every combination stays covered and no cube left can go
 * (D70). Cubes with more games set go first, then those holding fewer combinations, then by their masks game by game,
 * and each is checked against the others in that order (D81), so the list keeps the shorter ways and doesn't depend on
 * the order the cubes came in. That is a minimal list, though not always the smallest: a different choice could
 * occasionally drop one more. Past `steps` splits a check keeps its cube, so a list cut short may hold one that could
 * have gone. Returns the cubes kept in their original order.
 */
export function irredundant(cubes: readonly Cube[], steps = 100_000): Cube[] {
  const combos = (c: Cube) => c.reduce((n, m) => n * allowed(m), 1);
  const byMasks = (a: Cube, b: Cube) => {
    for (let v = 0; v < a.length; v++) if (a[v] !== b[v]) return a[v]! - b[v]!;
    return 0;
  };
  const order = [...cubes].sort((a, b) => gamesSet(b) - gamesSet(a) || combos(a) - combos(b) || byMasks(a, b));
  const kept = new Set(cubes);
  const budget = { steps };
  for (const c of order) {
    const rest = order.filter((x) => x !== c && kept.has(x));
    if (coveredBy(c, rest, budget)) kept.delete(c);
  }
  return cubes.filter((c) => kept.has(c));
}
