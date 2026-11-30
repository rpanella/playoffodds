// Sets of a week's results as cubes: per game, a mask of the results allowed (home win, away win, tie). A list of
// ways (ours or playoffstatus's cases) is a union of cubes, compared here without listing every result.

export const HOME = 1;
export const AWAY = 2;
export const TIE = 4;
export const ANY = HOME | AWAY | TIE;

export type Cube = Uint8Array;

export const intersects = (a: Cube, b: Cube): boolean => a.every((m, i) => (m & b[i]) !== 0);

/** Whether every result in `a` is in `b`. */
export const within = (a: Cube, b: Cube): boolean => a.every((m, i) => (m & ~b[i]) === 0);

const bits = (m: number): number[] => [HOME, AWAY, TIE].filter((b) => (m & b) !== 0);

/**
 * A part of `cube` that no cube of `list` covers, or null when the list covers all of it. Splits on a game where the
 * cube allows more than one result and some cube it meets doesn't.
 */
export function uncovered(cube: Cube, list: readonly Cube[]): Cube | null {
  const meets = list.filter((c) => intersects(cube, c));
  if (meets.length === 0) return cube;
  if (meets.some((c) => within(cube, c))) return null;
  const game = cube.findIndex((m, i) => bits(m).length > 1 && meets.some((c) => (m & c[i]) !== m));
  for (const b of bits(cube[game])) {
    const part = Uint8Array.from(cube);
    part[game] = b;
    const left = uncovered(part, meets);
    if (left) return left;
  }
  return null;
}

/** How many of the cube's full sets of results (one per game) the list covers. */
export function countCovered(cube: Cube, list: readonly Cube[]): number {
  const meets = list.filter((c) => intersects(cube, c));
  if (meets.length === 0) return 0;
  if (meets.some((c) => within(cube, c))) return cube.reduce((n, m) => n * bits(m).length, 1);
  const game = cube.findIndex((m, i) => bits(m).length > 1 && meets.some((c) => (m & c[i]) !== m));
  let n = 0;
  for (const b of bits(cube[game])) {
    const part = Uint8Array.from(cube);
    part[game] = b;
    n += countCovered(part, meets);
  }
  return n;
}

export const anyCube = (games: number): Cube => new Uint8Array(games).fill(ANY);
