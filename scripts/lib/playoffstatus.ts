// playoffstatus.com NFL scenario pages: the page list and the parser from a page's HTML to JSON.
// Each team has a clinch page and an elimination page, each with two copies of the lists: one with tie outcomes
// ("hasties", shown by default) and one without ("noties", behind the "Hide Tie Games" toggle). Both are parsed.

export const BASE_URL = 'https://www.playoffstatus.com/nfl/';

/** Team slugs as playoffstatus spells them, taken from its NFC and AFC playoff picture pages (Nov 2026). */
export const TEAM_SLUGS = [
  'bears', 'buccaneers', 'cardinals', 'commanders', 'cowboys', 'eagles', 'falcons', 'forty-niners', 'giants', 'lions',
  'packers', 'panthers', 'rams', 'saints', 'seahawks', 'vikings',
  'bengals', 'bills', 'broncos', 'browns', 'chargers', 'chiefs', 'colts', 'dolphins', 'jaguars', 'jets', 'patriots',
  'raiders', 'ravens', 'steelers', 'texans', 'titans',
] as const;

export type PageKind = 'clinch' | 'eliminate';

export interface Page { slug: string; team: string; kind: PageKind; url: string }

/** The 64 scenario pages: every team's clinch and elimination page. */
export const PAGES: Page[] = TEAM_SLUGS.flatMap((team) =>
  (['clinch', 'eliminate'] as const).map((kind) => ({ slug: `${team}${kind}`, team, kind, url: `${BASE_URL}${team}${kind}.html` })),
);

export interface Condition {
  /** The line as shown, without the joining ", and". */
  raw: string;
  /** The team named first, e.g. "Cardinals"; null when the wording was not recognized. */
  team: string | null;
  /** Their wording, e.g. "beat", "lose to", "tie", "beat or tie"; null when not recognized. */
  verb: string | null;
  /** The other team, e.g. "Commanders"; null when not recognized. */
  opponent: string | null;
}

/** The line closing a range of cases: how many outcomes of which games the strength tiebreakers need, not which. */
export interface Tiebreak {
  /** As shown, e.g. "SOV/SOS TB(s) requiring 2 - 3 game outcomes using the following 3 games - Broncos/Dolphins, ...". */
  raw: string;
  outcomes: { min: number; max: number };
  /** The games as shown, e.g. "Broncos/Dolphins", "Pats/Bills". */
  games: string[];
}

export interface Case {
  number: number | null;
  /** The last number of a range ("Case 15 - 17"): cases listed once, told apart by the tiebreak games' outcomes. */
  last?: number;
  conditions: Condition[];
  tiebreak?: Tiebreak;
}

export type SpotState = 'cannot_win' | 'clinched' | 'eliminated' | 'no_cases' | 'cases' | 'unknown';

export interface Spot {
  number: number;
  /** e.g. "First Round Bye"; null for spots without one. */
  label: string | null;
  state: SpotState;
  /** The statement shown instead of cases ("The Cardinals cannot win this spot"); null when cases are listed. */
  text: string | null;
  cases: Case[];
}

export interface ScenarioPage {
  /** Nickname as shown in the page's heading, e.g. "Cardinals". */
  team: string | null;
  kind: PageKind | null;
  /** Their as-of time as shown, US Eastern, e.g. "Sun Nov 29 4:30 pm". */
  asOf: string | null;
  week: number | null;
  weeks: number | null;
  gamesConsidered: number | null;
  /** The weeks the considered games are from: the page's week, and once its Sunday games are played the next too. */
  gamesWeeks: number[];
  /** The intro paragraph, which states what the list does and does not contain. */
  description: string | null;
  /** The lists with tie outcomes included (the page's default view). */
  withTies: Spot[];
  /** The lists behind "Hide Tie Games". */
  withoutTies: Spot[];
  /** Anything not recognized; the raw text is kept in the fields above. */
  warnings: string[];
}

const ENTITIES: Record<string, string> = { nbsp: ' ', amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };

/** Tags removed, entities decoded, whitespace collapsed. */
export function text(html: string): string {
  return html
    .replace(/<[^>]*>/g, ' ')
    .replace(/&#(\d+);/g, (_, n: string) => (n === '160' ? ' ' : String.fromCodePoint(Number(n))))
    .replace(/&#x([0-9a-f]+);/gi, (_, n: string) => String.fromCodePoint(parseInt(n, 16)))
    .replace(/&([a-z]+);/gi, (m, name: string) => ENTITIES[name.toLowerCase()] ?? m)
    .replace(/\s+/g, ' ')
    .trim();
}

const VERBS = ['beat or tie', 'lose to or tie', 'tie or beat', 'tie or lose to', 'beat', 'lose to', 'tie'];
const CONDITION = new RegExp(`^(.+?) (${VERBS.join('|')}) (?:the )?(.+)$`);

export function parseCondition(line: string): Condition {
  const raw = line.replace(/,?\s*and$/i, '').trim();
  const m = CONDITION.exec(raw);
  return m ? { raw, team: m[1], verb: m[2], opponent: m[3] } : { raw, team: null, verb: null, opponent: null };
}

const TIEBREAK = /^SOV\/SOS TB\(s\) requiring (\d+)(?:\s*-\s*(\d+))? game outcomes? using the following (?:(\d+) )?games? - (.+)$/i;

function parseTiebreak(line: string, where: string, warnings: string[]): Tiebreak | null {
  const m = TIEBREAK.exec(line);
  if (!m) return null;
  const games = m[4].split(/\s*,\s*and\s+|\s*,\s*|\s+and\s+/).filter((g) => g !== '');
  if (m[3] !== undefined && Number(m[3]) !== games.length) warnings.push(`${where}: ${m[3]} tiebreak games stated, ${games.length} listed`);
  return { raw: line, outcomes: { min: Number(m[1]), max: Number(m[2] ?? m[1]) }, games };
}

function statementState(statement: string): SpotState {
  if (/cannot win/i.test(statement)) return 'cannot_win';
  if (/\bno\b.*\bcases\b.*\bfound\b/i.test(statement)) return 'no_cases';
  if (/eliminated/i.test(statement)) return 'eliminated';
  if (/clinched|\bhas won\b|\bhave won\b/i.test(statement)) return 'clinched';
  return 'unknown';
}

function parseSpots(html: string, where: string, warnings: string[]): Spot[] {
  const spots: Spot[] = [];
  const parts = html.split(/<h3[^>]*>/i).slice(1);
  for (const part of parts) {
    const end = part.search(/<\/h3>/i);
    const heading = text(end < 0 ? part : part.slice(0, end));
    const body = end < 0 ? '' : part.slice(end + 5);
    const h = /^Spot #(\d+)(?:\s*-\s*(.+))?$/.exec(heading);
    if (!h) {
      warnings.push(`${where}: unrecognized heading "${heading}"`);
      continue;
    }
    const spot: Spot = { number: Number(h[1]), label: h[2] ?? null, state: 'unknown', text: null, cases: [] };
    const statements: string[] = [];
    const paragraphs = [...body.matchAll(/<p[^>]*>([\s\S]*?)<\/p>/gi)].map((m) => m[1]);
    for (const p of paragraphs) {
      const lines = p.split(/<br\s*\/?>/i).map(text).filter((l) => l !== '');
      if (lines.length === 0) continue;
      const c = /^Case (\d+)(?:\s*-\s*(\d+))?$/i.exec(lines[0]);
      if (c) {
        const name = `${where} spot ${spot.number} case ${c[2] === undefined ? c[1] : `${c[1]}-${c[2]}`}`;
        const last = lines.length > 1 ? parseTiebreak(lines[lines.length - 1], name, warnings) : null;
        const conditions = lines.slice(1, last ? -1 : undefined).map(parseCondition);
        for (const condition of conditions) {
          if (condition.verb === null) warnings.push(`${name}: unrecognized condition "${condition.raw}"`);
        }
        if (conditions.length === 0) warnings.push(`${name}: no conditions`);
        if ((c[2] === undefined) !== (last === null)) warnings.push(`${name}: ${last ? 'a tiebreak line on a single case' : 'a range without a tiebreak line'}`);
        spot.cases.push({ number: Number(c[1]), ...(c[2] === undefined ? {} : { last: Number(c[2]) }), conditions, ...(last ? { tiebreak: last } : {}) });
      } else {
        statements.push(lines.join(' '));
      }
    }
    const leftover = text(body.replace(/<p[^>]*>[\s\S]*?<\/p>/gi, ' '));
    if (leftover !== '') statements.push(leftover);
    if (statements.length > 0) spot.text = statements.join(' | ');
    if (spot.cases.length > 0) {
      spot.state = 'cases';
      if (spot.text !== null) warnings.push(`${where} spot ${spot.number}: text beside the cases: "${spot.text}"`);
    } else if (spot.text !== null) {
      spot.state = statementState(spot.text);
      if (spot.state === 'unknown') warnings.push(`${where} spot ${spot.number}: unrecognized statement "${spot.text}"`);
    } else {
      warnings.push(`${where} spot ${spot.number}: empty`);
    }
    spots.push(spot);
  }
  return spots;
}

/** The inner HTML of the div with this id, up to the next of the given end markers. */
function section(html: string, id: string, ends: RegExp): string | null {
  const start = new RegExp(`<div[^>]*\\bid="${id}"[^>]*>`, 'i').exec(html);
  if (!start) return null;
  const rest = html.slice(start.index + start[0].length);
  const end = rest.search(ends);
  return end < 0 ? rest : rest.slice(0, end);
}

export function parseScenarioPage(html: string): ScenarioPage {
  const warnings: string[] = [];
  const first = (re: RegExp): string | null => {
    const m = re.exec(html);
    return m ? text(m[1]) : null;
  };

  const asOf = first(/<div class="datetime">([\s\S]*?)<\/div>/i);
  const weekInfo = first(/<h2 class="wkinfo">([\s\S]*?)<\/h2>/i);
  const week = weekInfo ? /Week (\d+) of (\d+)/i.exec(weekInfo) : null;
  const title = first(/<h1[^>]*>([\s\S]*?)<\/h1>/i);
  const description = first(/<div class="description">[\s\S]*?<p[^>]*>([\s\S]*?)<\/p>/i);
  const games = description ? /A total of (\d+) games? from weeks? (\d+(?:(?:\s*,\s*and\s+|\s*,\s*|\s+and\s+)\d+)*) (?:was|were) considered/i.exec(description) : null;

  const heading = title ? /^(.+?) (?:Playoff Spot )?(Clinch|Eliminat)\w* Options$/i.exec(title) : null;
  const kind: PageKind | null = heading ? (heading[2].toLowerCase() === 'clinch' ? 'clinch' : 'eliminate') : null;

  if (asOf === null) warnings.push('no as-of time found');
  if (!week) warnings.push(`no week found${weekInfo ? ` in "${weekInfo}"` : ''}`);
  if (!heading) warnings.push(`unrecognized title${title ? ` "${title}"` : ''}`);
  if (!games) warnings.push('no games-considered sentence found');

  const withTiesHtml = section(html, 'hasties', /<div[^>]*\bid="noties"/i);
  const withoutTiesHtml = section(html, 'noties', /<footer\b/i);
  if (withTiesHtml === null) warnings.push('no "hasties" section found');
  if (withoutTiesHtml === null) warnings.push('no "noties" section found');
  const withTies = withTiesHtml === null ? [] : parseSpots(withTiesHtml, 'with ties', warnings);
  const withoutTies = withoutTiesHtml === null ? [] : parseSpots(withoutTiesHtml, 'without ties', warnings);
  for (const [name, spots] of [['with ties', withTies], ['without ties', withoutTies]] as const) {
    const numbers = spots.map((s) => s.number).join(',');
    if (spots.length > 0 && numbers !== '1,2,3,4,5,6,7') warnings.push(`${name}: spots are ${numbers}, expected 1 to 7`);
  }

  return {
    team: heading ? heading[1] : null,
    kind,
    asOf,
    week: week ? Number(week[1]) : null,
    weeks: week ? Number(week[2]) : null,
    gamesConsidered: games ? Number(games[1]) : null,
    gamesWeeks: games ? (games[2].match(/\d+/g) ?? []).map(Number) : [],
    description,
    withTies,
    withoutTies,
    warnings,
  };
}
