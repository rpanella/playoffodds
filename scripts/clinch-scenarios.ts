// Clinching scenarios replayed on a past season (features/14 §5): for each week, the scenarios at its start
// (every game of the week still to play), with run times and how many lists came out complete.
//   npx tsx scripts/clinch-scenarios.ts [--season=2024] [--from=14] [--to=18] [--team=nfl-lar] [--show]
// --show prints each list; --team keeps one team's lists. Uses computeScenarios' default limits.
import { readFileSync } from 'node:fs';
import { computeClinch, computeScenarios, weekOf, type StandingsInput } from '../packages/standings/src';
import { arg } from './lib/sportscrunch';

const season = Number(arg('season', '2024'));
const full = JSON.parse(readFileSync(`packages/standings/fixtures/nfl/golden/${season}.input.json`, 'utf8')) as StandingsInput;
const kickoffs = full.games.map((g) => Date.parse(g.start!));
const opener = Math.min(...kickoffs);
const games = full.games.map((g) => ({ ...g, week: weekOf(opener, Date.parse(g.start!)) }));
const last = Math.max(...games.map((g) => g.week));
const team = arg('team', '');

for (let week = Number(arg('from', '14')); week <= Math.min(last, Number(arg('to', '18'))); week++) {
  const input: StandingsInput = {
    ...full,
    games: games.map((g) => (g.week < week || g.status === 'canceled' ? g : { ...g, status: 'scheduled' as const, home_score: null, away_score: null })),
  };
  const statuses = computeClinch(input, { destiny: false }).statuses;
  const out = computeScenarios(input, { statuses, diagnostics: true });
  const lists = out.scenarios.filter((s) => !team || s.team === team);
  const happen = lists.filter((s) => s.alternatives.length > 0);
  console.log(`${season} week ${week}: ${out.games.length} games, ${lists.length} lists (${happen.length} can happen), ${lists.filter((s) => !s.complete).length} incomplete, ${out.runtime_ms} ms`);
  for (const s of lists) {
    if (!s.complete || s.runtime_ms > 3000) {
      const d = Object.entries(s.searches ?? {}).map(([k, [n, ms]]) => `${k} ${n}/${ms}ms`).join(', ');
      console.log(`  ${s.complete ? 'slow' : 'incomplete'}: ${s.team} ${s.target} ${s.outcome} (${s.alternatives.length} found, ${s.cubes} cubes, ${s.runtime_ms} ms: ${d})`);
    }
    if (!process.argv.includes('--show') || s.alternatives.length === 0) continue;
    console.log(`  ${s.team} ${s.outcome === 'clinch' ? 'clinches' : 'is eliminated from'} ${s.target}${s.complete ? '' : ' (not complete)'} with:`);
    for (const alt of s.alternatives) {
      console.log(`    ${alt.length === 0 ? 'any results' : alt.map((c) => `${c.team.replace('nfl-', '').toUpperCase()} ${c.result.replace(/_/g, ' ')}`).join(' + ')}`);
    }
  }
}
