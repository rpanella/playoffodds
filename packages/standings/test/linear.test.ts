// The conditions strength of victory and schedule put on open games (D71): results found meet them, and "none" is
// claimed only when no results do, against brute force over every result of every game.
import { describe, expect, it } from 'vitest';
import { meetConditions } from '../src/clinch/linear';
import type { LinearCondition } from '../src/core/context';
import { AWAY_WIN, HOME_WIN, type Outcome } from '../src/types';
import { rng } from './helpers';

/** Home points for a result: 2 for a home win, 0 for an away win, 1 for a tie. */
const homePoints = (outcome: Outcome) => (outcome === HOME_WIN ? 2 : outcome === AWAY_WIN ? 0 : 1);

const meets = (conditions: readonly LinearCondition[], points: (g: number) => number) =>
  conditions.every((c) => c.games.reduce((sum, g, k) => sum + c.coef[k]! * points(g), 0) >= c.rhs);

/** Whether any results of `games` meet every condition. */
function anyMeets(conditions: readonly LinearCondition[], games: number): boolean {
  for (let code = 0; code < 3 ** games; code++) {
    if (meets(conditions, (g) => Math.floor(code / 3 ** g) % 3)) return true;
  }
  return false;
}

describe('conditions on open games', () => {
  it('matches brute force on random conditions, and claims none only when none exist', () => {
    const random = rng(71);
    const answers = { met: 0, none: 0, undecided: 0, undecidedButMet: 0 };
    for (let trial = 0; trial < 3000; trial++) {
      const games = 1 + Math.floor(random() * 6);
      const conditions: LinearCondition[] = Array.from({ length: 1 + Math.floor(random() * 4) }, () => {
        const used = Array.from({ length: games }, (_, g) => g).filter(() => random() < 0.7);
        const coef = used.map(() => Math.floor(random() * 13) - 6);
        // Right sides around what the games can give, so both answers are common.
        const most = coef.reduce((sum, c) => sum + 2 * Math.max(0, c), 0);
        return { games: used, coef, rhs: Math.floor(random() * (most + 6)) - 3 };
      });
      const exists = anyMeets(conditions, games);
      const answer = meetConditions(conditions);
      if (answer.feasible === true) {
        answers.met++;
        expect(meets(conditions, (g) => homePoints(answer.results.get(g) ?? HOME_WIN)), `trial ${trial}`).toBe(true);
      } else if (answer.feasible === false) {
        answers.none++;
        expect(exists, `trial ${trial}: claimed none`).toBe(false);
      } else {
        answers.undecided++;
        if (exists) answers.undecidedButMet++;
      }
    }
    expect(answers.met).toBeGreaterThan(1000);
    expect(answers.none).toBeGreaterThan(1200);
    // Results that exist are almost always found.
    expect(answers.undecidedButMet).toBeLessThan(30);
  });

  it('leaves undecided conditions only whole results fail', () => {
    // 2x >= 1 and -2x >= -1 hold only at x = 0.5: no result meets both, but no proof over [0, 2] can show it.
    expect(meetConditions([{ games: [0], coef: [2], rhs: 1 }, { games: [0], coef: [-2], rhs: -1 }]).feasible).toBeNull();
  });

  it('proves none for conditions that pull a game both ways', () => {
    // A home win and an away win at once.
    expect(meetConditions([{ games: [5], coef: [1], rhs: 2 }, { games: [5], coef: [-1], rhs: 0 }]).feasible).toBe(false);
  });

  it('adds up a game named more than once exactly', () => {
    // Found in a review: the terms add up to 2x >= 3, met by a home win, but in floating point they made x >= 3, which
    // was then proved impossible. Rounding may now cost the answer, but never proves the wrong condition.
    const n = Number.MAX_SAFE_INTEGER;
    expect(meetConditions([{ games: [5, 5, 5], coef: [n, 2, -n], rhs: 3 }]).feasible).not.toBe(false);
    // Small repeats: 3x - x >= 4 needs a home win; with 5 on the right, nothing meets it.
    expect(meetConditions([{ games: [1, 1], coef: [3, -1], rhs: 4 }]).feasible).toBe(true);
    expect(meetConditions([{ games: [1, 1], coef: [3, -1], rhs: 5 }]).feasible).toBe(false);
  });

  it('handles no conditions and conditions on no games', () => {
    expect(meetConditions([]).feasible).toBe(true);
    expect(meetConditions([{ games: [], coef: [], rhs: 0 }]).feasible).toBe(true);
    expect(meetConditions([{ games: [], coef: [], rhs: 1 }]).feasible).toBe(false);
  });
});
