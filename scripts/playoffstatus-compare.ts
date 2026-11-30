// Compares playoffstatus's clinch and elimination cases with our scenario lists for the same week, list by list:
// whether each of their cases is one of our ways (or inside them), and whether each of our ways is in theirs.
//   npx tsx scripts/playoffstatus-compare.ts --snapshot=<id> [--ours=<scenarios output>] [--as-of="Sun Nov 29 11:30 pm"]
//     [--dir=storage/app/private/playoffstatus] [--details]
// --snapshot reads storage/app/private/snapshots/nfl/<year>/<id>.json.gz and our lists beside it (<id>.scenarios.json.gz);
// --ours reads another output, e.g. the week's long run. --as-of picks their capture (default: each page's latest).
// Their spots are cumulative: a case clinches that spot or better, or eliminates the team from that spot or better.
// So our top seed is their spot 1, our division their spot 4 (seeds 1 to 4 are the division winners), our playoffs
// their spot 7. A range of cases ("Case 15 - 17") gives the conditions they share and not which tiebreak results
// tell them apart, so only its conditions are compared.
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { gunzipSync } from 'node:zlib';
import type { ScenariosOutput, StandingsInput } from '@playoffodds/standings';
import { anyCube, AWAY, countCovered, HOME, TIE, uncovered, type Cube } from './lib/cubes';
import type { Case, Condition, ScenarioPage } from './lib/playoffstatus';

const arg = (name: string): string | undefined => process.argv.find((a) => a.startsWith(`--${name}=`))?.slice(name.length + 3);
const readJson = <T>(path: string): T => JSON.parse((path.endsWith('.gz') ? gunzipSync(readFileSync(path)) : readFileSync(path)).toString('utf8')) as T;

const dir = arg('dir') ?? 'storage/app/private/playoffstatus';
const snapshot = arg('snapshot');
const inputPath = arg('input') ?? (snapshot ? findSnapshot(snapshot) : undefined);
if (!inputPath) throw new Error('Give --snapshot=<id> or --input=<file>');
const input = readJson<StandingsInput>(inputPath);
const ours = readJson<ScenariosOutput>(arg('ours') ?? inputPath.replace(/\.json\.gz$/, '.scenarios.json.gz'));
const details = process.argv.includes('--details');

function findSnapshot(id: string): string {
  const root = 'storage/app/private/snapshots/nfl';
  for (const year of readdirSync(root)) if (existsSync(`${root}/${year}/${id}.json.gz`)) return `${root}/${year}/${id}.json.gz`;
  throw new Error(`No snapshot ${id} under ${root}`);
}

// Teams by their nickname, as playoffstatus writes it ("Forty-Niners", and "Pats" in tiebreak lines).
const key = (name: string): string => name.toLowerCase().replace(/[^a-z0-9]/g, '');
const ALIASES: Record<string, string> = { fortyniners: '49ers', niners: '49ers', pats: 'patriots' };
const nickname = new Map(input.teams.map((t) => [t.id, (t.name ?? t.id).split(' ').at(-1)!]));
const byNickname = new Map([...nickname].map(([id, name]) => [key(name), id]));
const teamId = (name: string): string | undefined => byNickname.get(ALIASES[key(name)] ?? key(name));

const gamesById = new Map(input.games.map((g) => [g.id, g]));
const window = ours.games.map((id) => gamesById.get(id)!);
const pair = (a: string, b: string): string => [a, b].sort().join('|');
const gameIndex = new Map(window.map((g, i) => [pair(g.home, g.away), i]));

const warnings = new Set<string>();

function conditionMask(c: Condition): { game: number; mask: number } | null {
  const a = c.team ? teamId(c.team) : undefined;
  const b = c.opponent ? teamId(c.opponent) : undefined;
  const game = a && b ? gameIndex.get(pair(a, b)) : undefined;
  if (game === undefined) {
    warnings.add(`not a game of our week: "${c.raw}"`);
    return null;
  }
  const win = window[game].home === a ? HOME : AWAY;
  const loss = win === HOME ? AWAY : HOME;
  const masks: Record<string, number> = {
    beat: win, 'lose to': loss, tie: TIE, 'beat or tie': win | TIE, 'tie or beat': win | TIE, 'lose to or tie': loss | TIE, 'tie or lose to': loss | TIE,
  };
  const mask = c.verb ? masks[c.verb] : undefined;
  if (mask === undefined) {
    warnings.add(`unrecognized condition: "${c.raw}"`);
    return null;
  }
  return { game, mask };
}

function caseCube(c: Case): Cube | null {
  const cube = anyCube(window.length);
  for (const condition of c.conditions) {
    const m = conditionMask(condition);
    if (!m) return null;
    cube[m.game] &= m.mask;
  }
  return cube;
}

const RESULT = { home: HOME, away: AWAY, tie: TIE } as const;
const wayCube = (way: ScenariosOutput['scenarios'][number]['alternatives'][number]): Cube => {
  const cube = anyCube(window.length);
  for (const c of way) cube[ours.games.indexOf(c.game)] &= c.results.reduce((m, r) => m | RESULT[r], 0);
  return cube;
};

/** A cube in their wording, e.g. "Buccaneers beat Panthers, Lions beat or tie Falcons". */
const words = (cube: Cube): string =>
  [...cube]
    .map((m, i) => {
      const h = nickname.get(window[i].home)!;
      const a = nickname.get(window[i].away)!;
      if (m === HOME) return `${h} beat ${a}`;
      if (m === AWAY) return `${a} beat ${h}`;
      if (m === TIE) return `${h} tie ${a}`;
      if (m === (HOME | TIE)) return `${h} beat or tie ${a}`;
      if (m === (AWAY | TIE)) return `${a} beat or tie ${h}`;
      if (m === (HOME | AWAY)) return `${h}/${a} not a tie`;
      return null;
    })
    .filter((w) => w !== null)
    .join(', ');

// Their pages: each one's capture at --as-of, else its latest.
const asOf = arg('as-of');
const pages: ScenarioPage[] = [];
for (const slug of readdirSync(`${dir}/pages`)) {
  const files = readdirSync(`${dir}/pages/${slug}`).filter((f) => f.endsWith('.json')).sort();
  const page = files.map((f) => readJson<ScenarioPage>(`${dir}/pages/${slug}/${f}`)).filter((p) => !asOf || p.asOf === asOf).at(-1);
  if (page) pages.push(page);
}
const theirAsOf = [...new Set(pages.map((p) => p.asOf))];
const theirGames = [...new Set(pages.map((p) => p.gamesConsidered))];

type Target = 'top_seed' | 'division' | 'playoffs';
type Outcome = 'clinch' | 'eliminate';
const SPOTS: Record<`${Outcome}:${Target}`, number[]> = {
  'clinch:top_seed': [1], 'clinch:division': [1, 2, 3, 4], 'clinch:playoffs': [1, 2, 3, 4, 5, 6, 7],
  'eliminate:top_seed': [1, 2, 3, 4, 5, 6, 7], 'eliminate:division': [4, 5, 6, 7], 'eliminate:playoffs': [7],
};
/** The spot whose state says whether the target is already settled on their page. */
const DEFINING: Record<Target, number> = { top_seed: 1, division: 4, playoffs: 7 };
const SETTLED = ['cannot_win', 'clinched', 'eliminated'];

const page = (team: string, outcome: Outcome): ScenarioPage | undefined =>
  pages.find((p) => p.team && teamId(p.team) === team && p.kind === (outcome === 'clinch' ? 'clinch' : 'eliminate'));

interface ListResult {
  team: string; target: Target; outcome: Outcome; complete: boolean;
  ours: number; theirs: number; theirCases: number; ranges: number;
  verdict: 'same' | 'same_apart_from_ranges' | 'they_miss_some' | 'we_miss_some' | 'both_miss_some' | 'none' | 'not_open_for_them';
  theirState: string | null;
  share: { ours: number; theirs: number };
  oursNotTheirs: string[];
  theirsNotOurs: { theirs: string; part: string }[];
}

const all = 3 ** window.length;
const results: ListResult[] = [];
for (const sc of ours.scenarios) {
  const target = sc.target as Target;
  const outcome = sc.outcome as Outcome;
  const p = page(sc.team, outcome);
  const spots = (p?.withTies ?? []).filter((s) => SPOTS[`${outcome}:${target}`].includes(s.number));
  const cases = spots.flatMap((s) => s.cases);
  const mine = sc.alternatives.map(wayCube);
  const explicit: { c: Case; cube: Cube }[] = [];
  const ranged: { c: Case; cube: Cube }[] = [];
  for (const c of cases) {
    const cube = caseCube(c);
    if (cube) (c.last ? ranged : explicit).push({ c, cube });
  }
  const upper = [...explicit, ...ranged].map((x) => x.cube);
  const theirsNotOurs = explicit
    .map(({ c, cube }) => ({ c, part: uncovered(cube, mine) }))
    .filter((x) => x.part !== null)
    .map(({ c, part }) => ({ theirs: c.conditions.map((x) => x.raw).join(', '), part: words(part!) }));
  // A range none of whose results are among our ways claims something we say doesn't happen this week.
  for (const { c, cube } of ranged) {
    if (countCovered(cube, mine) === 0) theirsNotOurs.push({ theirs: `Cases ${c.number}-${c.last}: ${c.conditions.map((x) => x.raw).join(', ')} (+ tiebreak games)`, part: words(cube) });
  }
  const oursNotTheirs = mine.filter((w) => uncovered(w, upper) !== null).map(words);
  const theirState = p?.withTies.find((s) => s.number === DEFINING[target])?.state ?? null;
  const settled = SETTLED.includes(theirState ?? '');
  const verdict: ListResult['verdict'] =
    settled ? 'not_open_for_them'
    : mine.length === 0 && cases.length === 0 ? 'none'
    : theirsNotOurs.length > 0 && oursNotTheirs.length > 0 ? 'both_miss_some'
    : theirsNotOurs.length > 0 ? 'we_miss_some'
    : oursNotTheirs.length > 0 ? 'they_miss_some'
    : ranged.length > 0 ? 'same_apart_from_ranges'
    : 'same';
  results.push({
    team: sc.team, target, outcome, complete: sc.complete,
    ours: mine.length, theirs: cases.length, theirCases: cases.reduce((n, c) => n + (c.last ? c.last - c.number! + 1 : 1), 0), ranges: ranged.length,
    verdict, theirState,
    share: { ours: countCovered(anyCube(window.length), mine) / all, theirs: countCovered(anyCube(window.length), explicit.map((x) => x.cube)) / all },
    oursNotTheirs, theirsNotOurs,
  });
}

// Their lists with cases for a target we have no list for (settled for us), unless it's settled for them too: a case
// under spot 7 also "eliminates" a team from a division it can't win anyway.
const extra: string[] = [];
for (const p of pages) {
  const team = p.team ? teamId(p.team) : undefined;
  if (!team || !p.kind) continue;
  const outcome: Outcome = p.kind === 'clinch' ? 'clinch' : 'eliminate';
  for (const target of ['top_seed', 'division', 'playoffs'] as const) {
    if (SETTLED.includes(p.withTies.find((s) => s.number === DEFINING[target])?.state ?? '')) continue;
    const n =p.withTies.filter((s) => SPOTS[`${outcome}:${target}`].includes(s.number)).flatMap((s) => s.cases).length;
    if (n > 0 && !ours.scenarios.some((sc) => sc.team === team && sc.target === target && sc.outcome === outcome)) extra.push(`${team} ${outcome} ${target}: ${n} of their entries, no list of ours`);
  }
}

const pct = (x: number): string => `${(100 * x).toFixed(x > 0 && x < 0.001 ? 3 : 1)}%`;
console.log(`Ours:   as of ${ours.as_of}, week ${ours.week}, ${ours.games.length} games, ${ours.scenarios.length} lists (${ours.scenarios.filter((s) => !s.complete).length} incomplete), ${(ours.runtime_ms / 1000).toFixed(0)} s`);
console.log(`Theirs: as of ${theirAsOf.join(' / ')}, ${theirGames.join('/')} games, ${pages.length} pages`);
const tally = new Map<string, number>();
for (const r of results) tally.set(r.verdict, (tally.get(r.verdict) ?? 0) + 1);
console.log(`\n${[...tally].map(([v, n]) => `${v} ${n}`).join(', ')}\n`);
const order = ['both_miss_some', 'we_miss_some', 'not_open_for_them', 'they_miss_some', 'same_apart_from_ranges', 'same', 'none'];
results.sort((a, b) => order.indexOf(a.verdict) - order.indexOf(b.verdict) || a.team.localeCompare(b.team));
console.table(results.filter((r) => r.verdict !== 'none').map((r) => ({
  list: `${r.team} ${r.outcome} ${r.target}`, ours: `${r.ours}${r.complete ? '' : '+'}`, theirs: r.ranges ? `${r.theirs} (${r.theirCases} cases, ${r.ranges} ranges)` : `${r.theirs}`,
  verdict: r.verdict, 'share ours': pct(r.share.ours), 'share theirs': pct(r.share.theirs),
})));
if (extra.length) console.log(`\nTheir lists for targets settled for us:\n  ${extra.join('\n  ')}`);
if (warnings.size) console.log(`\nWarnings:\n  ${[...warnings].join('\n  ')}`);
if (details) {
  for (const r of results.filter((x) => x.theirsNotOurs.length || x.oursNotTheirs.length)) {
    console.log(`\n${r.team} ${r.outcome} ${r.target} (${r.verdict}${r.complete ? '' : ', ours incomplete'})`);
    for (const x of r.theirsNotOurs) console.log(`  theirs, not ours: ${x.theirs}\n    e.g. ${x.part}`);
    for (const x of r.oursNotTheirs) console.log(`  ours, not theirs: ${x}`);
  }
}

mkdirSync(`${dir}/compare`, { recursive: true });
const out = `${dir}/compare/${(snapshot ?? 'input')}--${(theirAsOf[0] ?? 'latest').replace(/[^A-Za-z0-9]+/g, '-')}.json`;
writeFileSync(out, JSON.stringify({ ours: { as_of: ours.as_of, week: ours.week, games: ours.games.length, runtime_ms: ours.runtime_ms }, theirs: { as_of: theirAsOf, games: theirGames }, results, extra, warnings: [...warnings] }, null, 1));
console.log(`\nWritten to ${out}`);
