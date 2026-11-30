import { describe, expect, it } from 'vitest';
import { ANY, AWAY, countCovered, HOME, TIE, uncovered } from '../lib/cubes';

const cube = (...masks: number[]) => Uint8Array.from(masks);

describe('uncovered', () => {
  it('finds a cube covered only by several cubes together', () => {
    const list = [cube(HOME, ANY), cube(AWAY | TIE, HOME), cube(AWAY | TIE, AWAY | TIE)];
    expect(uncovered(cube(ANY, ANY), list)).toBeNull();
  });

  it('gives a part no cube of the list covers', () => {
    const list = [cube(HOME, ANY), cube(AWAY, HOME | TIE)];
    expect(uncovered(cube(ANY, ANY), list)).toEqual(cube(AWAY, AWAY));
    expect(uncovered(cube(TIE, HOME), list)).toEqual(cube(TIE, HOME));
  });
});

describe('countCovered', () => {
  it('counts the full sets of results a list covers, overlaps once', () => {
    expect(countCovered(cube(ANY, ANY), [cube(HOME, ANY), cube(ANY, HOME)])).toBe(5);
    expect(countCovered(cube(ANY, ANY, ANY), [])).toBe(0);
    expect(countCovered(cube(HOME | TIE, ANY), [cube(ANY, ANY)])).toBe(6);
  });
});
