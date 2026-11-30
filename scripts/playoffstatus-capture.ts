// Captures playoffstatus.com's 64 NFL clinch and elimination pages over time, to learn when they update and to
// compare their cases with ours later. Runs until stopped.
//   npx tsx scripts/playoffstatus-capture.ts [--interval=600] [--pause=750] [--once] [--dir=storage/app/private/playoffstatus]
// --interval is seconds between poll starts, --pause is ms between requests. Each poll asks for every page with a
// conditional GET (an unchanged page costs a 304). A page whose body differs from the last one saved is written to
// pages/<slug>/<fetch time>.html.gz and .json (parsed). Every fetch appends a line to fetch-log.jsonl.
// Read the log with scripts/playoffstatus-summary.ts.
import { createHash } from 'node:crypto';
import { appendFileSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { gzipSync } from 'node:zlib';
import { PAGES, parseScenarioPage, type Page } from './lib/playoffstatus';

const arg = (name: string, fallback: string): string =>
  process.argv.find((a) => a.startsWith(`--${name}=`))?.slice(name.length + 3) ?? fallback;

const dir = arg('dir', 'storage/app/private/playoffstatus');
const intervalMs = Number(arg('interval', '600')) * 1000;
const pauseMs = Number(arg('pause', '750'));
const once = process.argv.includes('--once');
const USER_AGENT = 'Mozilla/5.0 (compatible; scenario-archiver; polls every 10 minutes with conditional requests)';

interface PageState { etag: string | null; lastModified: string | null; hash: string | null }

export interface FetchLogLine {
  /** Start of the poll this fetch belongs to (ISO, UTC). */
  poll: string;
  /** When this page was fetched (ISO, UTC). */
  at: string;
  page: string;
  /** HTTP status; 0 when the request failed. */
  status: number;
  lastModified?: string | null;
  etag?: string | null;
  /** sha256 of the body (200 only). */
  hash?: string;
  bytes?: number;
  /** The body differs from the last one saved, and was saved. */
  changed?: boolean;
  /** Saved file name without extension, under pages/<page>/. */
  saved?: string;
  asOf?: string | null;
  week?: number | null;
  gamesConsidered?: number | null;
  warnings?: number;
  error?: string;
}

const statePath = `${dir}/state.json`;
const logPath = `${dir}/fetch-log.jsonl`;
const outPath = `${dir}/capture.log`;
mkdirSync(`${dir}/pages`, { recursive: true });
const state: Record<string, PageState> = existsSync(statePath) ? JSON.parse(readFileSync(statePath, 'utf8')) : {};

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

function say(message: string): void {
  const line = `${new Date().toISOString()} ${message}`;
  console.log(line);
  appendFileSync(outPath, `${line}\n`);
}

function saveState(): void {
  writeFileSync(`${statePath}.tmp`, JSON.stringify(state, null, 1));
  renameSync(`${statePath}.tmp`, statePath);
}

async function fetchPage(page: Page, poll: string): Promise<FetchLogLine> {
  const known = state[page.slug] ?? { etag: null, lastModified: null, hash: null };
  const at = new Date().toISOString();
  const line: FetchLogLine = { poll, at, page: page.slug, status: 0 };
  try {
    const headers: Record<string, string> = { 'User-Agent': USER_AGENT };
    if (known.etag) headers['If-None-Match'] = known.etag;
    if (known.lastModified) headers['If-Modified-Since'] = known.lastModified;
    const response = await fetch(page.url, { headers, redirect: 'manual', signal: AbortSignal.timeout(30_000) });
    line.status = response.status;
    line.lastModified = response.headers.get('last-modified');
    line.etag = response.headers.get('etag');
    if (response.status !== 200) {
      await response.arrayBuffer().catch(() => undefined);
      return line;
    }
    const body = Buffer.from(await response.arrayBuffer());
    line.hash = createHash('sha256').update(body).digest('hex');
    line.bytes = body.length;
    const parsed = parseScenarioPage(body.toString('utf8'));
    line.asOf = parsed.asOf;
    line.week = parsed.week;
    line.gamesConsidered = parsed.gamesConsidered;
    line.warnings = parsed.warnings.length;
    line.changed = line.hash !== known.hash;
    if (line.changed) {
      const name = at.replace(/[-:]/g, '').replace(/\.\d+Z$/, 'Z');
      mkdirSync(`${dir}/pages/${page.slug}`, { recursive: true });
      writeFileSync(`${dir}/pages/${page.slug}/${name}.html.gz`, gzipSync(body));
      writeFileSync(
        `${dir}/pages/${page.slug}/${name}.json`,
        JSON.stringify({ page: page.slug, url: page.url, fetchedAt: at, lastModified: line.lastModified, etag: line.etag, hash: line.hash, ...parsed }, null, 1),
      );
      line.saved = name;
    }
    state[page.slug] = { etag: line.etag ?? null, lastModified: line.lastModified ?? null, hash: line.hash };
  } catch (error) {
    line.error = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
  }
  return line;
}

async function poll(): Promise<void> {
  const started = new Date().toISOString();
  const lines: FetchLogLine[] = [];
  for (const page of PAGES) {
    const line = await fetchPage(page, started);
    appendFileSync(logPath, `${JSON.stringify(line)}\n`);
    lines.push(line);
    await sleep(pauseMs);
  }
  saveState();
  const count = (test: (l: FetchLogLine) => boolean) => lines.filter(test).length;
  const tally = (values: (string | number | null | undefined)[]) => {
    const counts = new Map<string, number>();
    for (const v of values) counts.set(String(v), (counts.get(String(v)) ?? 0) + 1);
    return [...counts].map(([v, n]) => `${v} (${n})`).join(', ');
  };
  const fresh = lines.filter((l) => l.status === 200);
  let message = `poll: ${count((l) => l.status === 200)} fetched, ${count((l) => l.status === 304)} unchanged (304), ${count((l) => l.status !== 200 && l.status !== 304)} failed, ${count((l) => l.changed === true)} saved`;
  if (fresh.length > 0) {
    message += `; as of ${tally(fresh.map((l) => l.asOf))}; week ${tally(fresh.map((l) => l.week))}; games considered ${tally(fresh.map((l) => l.gamesConsidered))}`;
    const warned = fresh.filter((l) => (l.warnings ?? 0) > 0).map((l) => l.page);
    if (warned.length > 0) message += `; parser warnings on ${warned.join(', ')}`;
  }
  const failed = lines.filter((l) => l.status !== 200 && l.status !== 304);
  if (failed.length > 0) message += `; failures: ${failed.slice(0, 5).map((l) => `${l.page} ${l.status} ${l.error ?? ''}`.trim()).join(', ')}`;
  say(message);
}

say(`capture started: ${PAGES.length} pages every ${intervalMs / 1000}s into ${dir}`);
for (;;) {
  const started = Date.now();
  await poll().catch((error) => say(`poll failed: ${error instanceof Error ? error.stack : String(error)}`));
  if (once) break;
  await sleep(Math.max(1000, intervalMs - (Date.now() - started)));
}
