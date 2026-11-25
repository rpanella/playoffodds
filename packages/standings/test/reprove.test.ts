// Eliminations and clinches the integer program proved, searched again by the exact search alone (D73, D78): a claim
// is contradicted only by a real completion that breaks it.
import { describe, expect, it } from 'vitest';
import { prepareSeason, reproveClaims } from '../src';
import { randomSeason } from './helpers';

describe('searching solver eliminations again', () => {
  // A short random season in which n1 is out of the playoffs and e1 isn't.
  const input = randomSeason(3274, 4, 5, 8, 0.15);

  it('confirms an elimination whose only witnesses rest on unrefined strength of victory', () => {
    // Found in the D73 review: at the default refinement the search reports a witness here that isn't real, and an
    // earlier version called the claim contradicted.
    expect(reproveClaims(input, [{ team: 'n1', target: 'playoffs' }]).results[0]!.answer).toBe('confirmed');
  });

  it('contradicts a claim a completion breaks, and names the results it was found under', () => {
    const { idx, baseline } = prepareSeason(input);
    const game = idx.gameIds.find((_, g) => baseline.result[g] === 0)!;
    const [result] = reproveClaims(input, [{ team: 'e1', target: 'playoffs', conditions: [{ game, results: ['home', 'away', 'tie'] }] }]).results;
    expect(result!.answer).toBe('contradicted');
    expect(result!.results).toHaveLength(1);
    expect(result!.results![0]!.game).toBe(game);
  });

  it('searches a clinch claim for a completion in which the team misses (D78)', () => {
    const results = reproveClaims(input, [
      { team: 'w3', target: 'top_seed', question: 'clinched' },
      { team: 'e1', target: 'playoffs', question: 'clinched' },
    ]).results;
    expect(results.map((r) => r.answer)).toEqual(['confirmed', 'contradicted']);
  });

  it('leaves a claim undecided when time runs out', () => {
    expect(reproveClaims(input, [{ team: 'n1', target: 'playoffs' }], { totalTimeLimitMs: 0 }).results[0]!.answer).toBe('undecided');
  });
});
