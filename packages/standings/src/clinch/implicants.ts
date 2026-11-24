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

/**
 * Every prime implicant of the function that is true exactly on the union of `cubes`: each cube inside the union
 * that no wider one inside it contains. Iterated consensus (generalized to games with three results): keep
 * adding the consensus of two cubes on one game, which is inside the union whenever both are, and drop cubes
 * another contains. Returns null past `limit` cubes, when the list would be too long to be of use, or past
 * `deadline` (a `performance.now()` time).
 */
export function primeImplicants(cubes: readonly Cube[], limit = 2000, deadline = Infinity): Cube[] | null {
  const queue = [...cubes];
  let list: Cube[] = [];
  let steps = 0;
  while (queue.length > 0) {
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
    if (list.length > limit || ++steps > 50 * limit || performance.now() > deadline) return null;
  }
  return list;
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
 * (D70). Cubes with more games set go first, then those holding fewer combinations, so the list keeps the shorter
 * ways. That is a minimal list, though not always the smallest: a different choice could occasionally drop one
 * more. Returns the cubes kept in their original order.
 */
export function irredundant(cubes: readonly Cube[], steps = 100_000): Cube[] {
  const set = (c: Cube) => c.reduce((n, m) => n + (m === ANY ? 0 : 1), 0);
  const combos = (c: Cube) => c.reduce((n, m) => n * ((m & 1) + ((m >> 1) & 1) + ((m >> 2) & 1)), 1);
  const kept = new Set(cubes);
  const budget = { steps };
  for (const c of [...cubes].sort((a, b) => set(b) - set(a) || combos(a) - combos(b))) {
    const rest = [...kept].filter((x) => x !== c);
    if (coveredBy(c, rest, budget)) kept.delete(c);
  }
  return cubes.filter((c) => kept.has(c));
}
