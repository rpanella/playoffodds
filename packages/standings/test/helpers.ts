import type { GameInput, StandingsInput, TeamInput } from '../src';

/**
 * A 16-team test league that the `nfl@2020` rules accept: AFC and NFC, four two-team divisions
 * each. AFC ids: e1 e2 (East), n1 n2 (North), s1 s2 (South), w1 w2 (West); NFC ids get an `x`
 * prefix (xe1 … xw2) and mostly serve as non-conference opponents.
 */
const DIVISIONS = ['East', 'North', 'South', 'West'];

export function testTeams(): TeamInput[] {
  const teams: TeamInput[] = [];
  for (const [conf, prefix] of [['AFC', ''], ['NFC', 'x']] as const) {
    for (const div of DIVISIONS) {
      for (const k of [1, 2]) {
        teams.push({ id: `${prefix}${div[0]!.toLowerCase()}${k}`, conference: conf, division: `${conf} ${div}` });
      }
    }
  }
  return teams;
}

/**
 * A full 32-team league: AFC and NFC, four four-team divisions each. AFC ids: e1–e4 (East),
 * n1–n4 (North), s1–s4 (South), w1–w4 (West); NFC ids get an `x` prefix (xe1 … xw4).
 */
export function fullTeams(): TeamInput[] {
  const teams: TeamInput[] = [];
  for (const [conf, prefix] of [['AFC', ''], ['NFC', 'x']] as const) {
    for (const div of DIVISIONS) {
      for (const k of [1, 2, 3, 4]) {
        teams.push({ id: `${prefix}${div[0]!.toLowerCase()}${k}`, conference: conf, division: `${conf} ${div}` });
      }
    }
  }
  return teams;
}

/**
 * Games as strings: `a>b` (home a beats b, 20-10), `a<b` (b wins at a, 10-20), `a=b` (17-17),
 * or explicit scores `a 24-17 b`. Prefix `?` for a scheduled (unplayed) game.
 */
export function scenario(games: string[], extra: Partial<StandingsInput> = {}): StandingsInput {
  return { league: 'nfl', season: 2026, teams: testTeams(), games: parseGames(games), ...extra };
}

/** `scenario` in the full 32-team league (`fullTeams`). */
export function fullScenario(games: string[], extra: Partial<StandingsInput> = {}): StandingsInput {
  return { league: 'nfl', season: 2026, teams: fullTeams(), games: parseGames(games), ...extra };
}

function parseGames(games: string[]): GameInput[] {
  return games.map((spec, i) => {
    const scheduled = spec.startsWith('?');
    const body = scheduled ? spec.slice(1) : spec;
    const explicit = body.match(/^(\w+) (\d+)-(\d+) (\w+)$/);
    let home: string, away: string, hs: number, as: number;
    if (explicit) {
      [home, hs, as, away] = [explicit[1]!, Number(explicit[2]), Number(explicit[3]), explicit[4]!];
    } else {
      const m = body.match(/^(\w+)([<>=])(\w+)$/);
      if (!m) throw new Error(`bad game spec: ${spec}`);
      home = m[1]!;
      away = m[3]!;
      [hs, as] = m[2] === '>' ? [20, 10] : m[2] === '<' ? [10, 20] : [17, 17];
    }
    const game: GameInput = {
      id: `g${i + 1}`,
      start: new Date(Date.UTC(2026, 8, 1 + i)).toISOString(),
      season_type: 'regular',
      home,
      away,
      status: scheduled ? 'scheduled' : 'final',
    };
    if (!scheduled) {
      game.home_score = hs;
      game.away_score = as;
    }
    return game;
  });
}

/** `n` wins for `team` over distinct-enough NFC opponents, so they only move its overall record. */
export function nfcWins(team: string, n: number): string[] {
  const opponents = ['xe1', 'xe2', 'xn1', 'xn2', 'xs1', 'xs2', 'xw1', 'xw2'];
  return Array.from({ length: n }, (_, i) => `${team}>${opponents[i % opponents.length]}`);
}

export function nfcLosses(team: string, n: number): string[] {
  const opponents = ['xw2', 'xw1', 'xs2', 'xs1', 'xn2', 'xn1', 'xe2', 'xe1'];
  return Array.from({ length: n }, (_, i) => `${team}<${opponents[i % opponents.length]}`);
}

/** Deterministic pseudo-random numbers (mulberry32). */
export function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/**
 * A random season: every team plays `perTeam` games against random opponents (its own conference with
 * probability `sameConference`), all final except `unplayed` games chosen among AFC teams and `nfcUnplayed`
 * among NFC teams. Ties are rare but present. Few conference games make ties reach strength of victory.
 */
export function randomSeason(seed: number, perTeam: number, unplayed: number, nfcUnplayed = 0, sameConference = 0.75): StandingsInput {
  const r = rng(seed);
  const teams = fullTeams();
  const ids = teams.map((t) => t.id);
  const afc = ids.filter((id) => !id.startsWith('x'));
  const games: GameInput[] = [];
  const count = new Map(ids.map((id) => [id, 0]));
  let guard = 0;
  while ([...count.values()].some((c) => c < perTeam) && guard++ < 10_000) {
    const h = ids[Math.floor(r() * ids.length)]!;
    if (count.get(h)! >= perTeam) continue;
    const pool = r() < sameConference ? ids.filter((id) => id.startsWith('x') === h.startsWith('x')) : ids;
    const a = pool[Math.floor(r() * pool.length)]!;
    if (a === h || count.get(a)! >= perTeam + 1) continue;
    count.set(h, count.get(h)! + 1);
    count.set(a, count.get(a)! + 1);
    games.push({ id: `g${games.length}`, season_type: 'regular', home: h, away: a, status: 'final', home_score: 0, away_score: 0 });
  }
  for (const g of games) {
    const u = r();
    [g.home_score, g.away_score] = u < 0.02 ? [17, 17] : u < 0.52 ? [24, 17] : [17, 24];
  }
  // Leave `unplayed` AFC games open, and `nfcUnplayed` games between NFC teams (they move AFC strength of victory).
  const leaveOpen = (pool: GameInput[], n: number) => {
    for (let k = 0; k < n && pool.length; k++) {
      const g = pool.splice(Math.floor(r() * pool.length), 1)[0]!;
      g.status = 'scheduled';
      delete g.home_score;
      delete g.away_score;
    }
  };
  leaveOpen(games.filter((g) => afc.includes(g.home) || afc.includes(g.away)), unplayed);
  if (nfcUnplayed > 0) leaveOpen(games.filter((g) => !afc.includes(g.home) && !afc.includes(g.away)), nfcUnplayed);
  return { league: 'nfl', season: 2026, teams, games };
}

/**
 * A random season scheduled like the NFL's: every team plays each division rival twice, then about `extra` more
 * games, mostly against its conference's other divisions. Stronger teams win more often, `tieRate` of games are
 * tied, and `unplayed` AFC games stay open, nearly all of them division games, as late in a real season. Ties with
 * a division rival then reach head-to-head and division record, and ties across divisions conference record. With
 * `dropped`, that share of division games is taken out, so some rivals meet once or never.
 */
export function divisionalSeason(seed: number, extra: number, unplayed: number, tieRate: number, dropped = 0): StandingsInput {
  const r = rng(seed);
  const teams = fullTeams();
  const ids = teams.map((t) => t.id);
  const divisionOf = new Map(teams.map((t) => [t.id, t.division]));
  const conferenceOf = new Map(teams.map((t) => [t.id, t.conference]));
  const games: GameInput[] = [];
  const add = (home: string, away: string) => games.push({ id: `g${games.length}`, season_type: 'regular', home, away, status: 'final', home_score: 0, away_score: 0 });
  for (const a of ids) for (const b of ids) if (a < b && divisionOf.get(a) === divisionOf.get(b)) {
    add(a, b);
    add(b, a);
  }
  const divisionGames = games.length;
  const count = new Map(ids.map((id) => [id, 0]));
  let guard = 0;
  while ([...count.values()].some((c) => c < extra) && guard++ < 20_000) {
    const h = ids[Math.floor(r() * ids.length)]!;
    if (count.get(h)! >= extra) continue;
    const pool = r() < 0.8
      ? ids.filter((id) => conferenceOf.get(id) === conferenceOf.get(h) && divisionOf.get(id) !== divisionOf.get(h))
      : ids.filter((id) => conferenceOf.get(id) !== conferenceOf.get(h));
    const a = pool[Math.floor(r() * pool.length)]!;
    if (count.get(a)! >= extra + 1) continue;
    count.set(h, count.get(h)! + 1);
    count.set(a, count.get(a)! + 1);
    add(h, a);
  }
  const strength = new Map(ids.map((id) => [id, r()]));
  for (const g of games) {
    const tie = r() < tieRate;
    [g.home_score, g.away_score] = tie ? [17, 17] : r() < 0.5 + 0.4 * (strength.get(g.home)! - strength.get(g.away)!) ? [24, 17] : [17, 24];
  }
  // Dropped games come from their own random stream, so without `dropped` a seed gives the same season as before.
  const drop = rng(seed + 1);
  const kept = games.filter((_, i) => i >= divisionGames || drop() >= dropped);
  const afc = (id: string) => !id.startsWith('x');
  const division = (g: GameInput) => divisionOf.get(g.home) === divisionOf.get(g.away);
  const pool = kept.filter((g) => (afc(g.home) || afc(g.away)) && r() < (division(g) ? 0.9 : 0.3));
  for (let k = 0; k < unplayed && pool.length; k++) {
    const g = pool.splice(Math.floor(r() * pool.length), 1)[0]!;
    g.status = 'scheduled';
    delete g.home_score;
    delete g.away_score;
  }
  return { league: 'nfl', season: 2026, teams, games: kept };
}

/**
 * A random season built so ties reach strength of victory and schedule with games open (D82): AFC clubs play 3 to 5
 * games each, nearly all against NFC clubs (a narrow pool of them on some seeds, so AFC clubs share the opponents they
 * beat), and `open` games stay open, mostly among NFC clubs. Records come out level in bunches, with little
 * head-to-head, conference record or common games to separate them, so ties go to the steps the open games still move.
 */
export function levelSeason(seed: number, open = 7 + (seed % 2)): StandingsInput {
  const r = rng(424242 + seed * 7919);
  const teams = fullTeams();
  const ids = teams.map((t) => t.id);
  const afc = ids.filter((id) => !id.startsWith('x'));
  const nfc = ids.filter((id) => id.startsWith('x'));
  const pickOf = (pool: string[]) => pool[Math.floor(r() * pool.length)]!;
  const games: GameInput[] = [];
  const add = (a: string, b: string) => {
    const [home, away] = r() < 0.5 ? [a, b] : [b, a];
    games.push({ id: `g${games.length}`, season_type: 'regular', home, away, status: 'final', home_score: 0, away_score: 0 });
  };
  const pool = seed % 3 === 0 ? nfc.slice(0, 6) : seed % 3 === 1 ? nfc.slice(0, 10) : nfc;
  const perClub = 3 + (seed % 3);
  for (const club of afc) for (let k = 0; k < perClub; k++) add(club, pickOf(pool));
  for (let k = 0; k < seed % 4; k++) {
    const a = pickOf(afc);
    const b = pickOf(afc);
    if (a !== b) add(a, b);
  }
  for (let k = 0; k < 14; k++) {
    const a = pickOf(pool);
    const b = pickOf(nfc);
    if (a !== b) add(a, b);
  }
  const tieRate = seed % 5 === 0 ? 0.12 : 0.03;
  for (const g of games) {
    const u = r();
    [g.home_score, g.away_score] = u < tieRate ? [17, 17] : u < tieRate + (1 - tieRate) / 2 ? [24, 17] : [17, 24];
  }
  const isAfc = (g: GameInput) => afc.includes(g.home) || afc.includes(g.away);
  const among = games.filter((g) => !isAfc(g));
  const withAfc = games.filter(isAfc);
  for (let k = 0; k < open; k++) {
    const from = r() < 0.7 && among.length > 0 ? among : withAfc;
    const g = from.splice(Math.floor(r() * from.length), 1)[0]!;
    g.status = 'scheduled';
    delete g.home_score;
    delete g.away_score;
  }
  return { league: 'nfl', season: 2026, teams, games };
}
