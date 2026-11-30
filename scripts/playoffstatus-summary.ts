// Reads the playoffstatus capture log and prints when their pages changed: one line per poll that fetched a new
// page, with how many pages were saved and their as-of times, weeks and games considered.
//   npx tsx scripts/playoffstatus-summary.ts [--dir=storage/app/private/playoffstatus] [--all]
// --all also lists the polls where nothing changed. Times are shown in US Eastern, like their as-of times.
import { existsSync, readFileSync } from 'node:fs';
import type { FetchLogLine } from './playoffstatus-capture';

const arg = (name: string, fallback: string): string =>
  process.argv.find((a) => a.startsWith(`--${name}=`))?.slice(name.length + 3) ?? fallback;

const logPath = `${arg('dir', 'storage/app/private/playoffstatus')}/fetch-log.jsonl`;
if (!existsSync(logPath)) {
  console.log(`No log at ${logPath}`);
  process.exit(0);
}

const eastern = new Intl.DateTimeFormat('en-US', {
  timeZone: 'America/New_York', weekday: 'short', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit', hour12: true,
});
const et = (iso: string): string => eastern.format(new Date(iso)).replace(/,/g, '');

const polls = new Map<string, FetchLogLine[]>();
for (const raw of readFileSync(logPath, 'utf8').split('\n')) {
  if (raw.trim() === '') continue;
  const line = JSON.parse(raw) as FetchLogLine;
  if (!polls.has(line.poll)) polls.set(line.poll, []);
  polls.get(line.poll)!.push(line);
}

const tally = (values: (string | number | null | undefined)[]): string => {
  const counts = new Map<string, number>();
  for (const v of values) counts.set(String(v), (counts.get(String(v)) ?? 0) + 1);
  return [...counts].sort((a, b) => b[1] - a[1]).map(([v, n]) => `${v} (${n})`).join(', ');
};

const showAll = process.argv.includes('--all');
let quiet = 0;
let failures = 0;
console.log(`${polls.size} polls from ${et([...polls.keys()][0])} ET to ${et([...polls.keys()].at(-1)!)} ET\n`);
for (const [poll, lines] of polls) {
  const fetched = lines.filter((l) => l.status === 200);
  const saved = fetched.filter((l) => l.changed);
  const failed = lines.filter((l) => l.status !== 200 && l.status !== 304);
  failures += failed.length;
  if (fetched.length === 0 && failed.length === 0) {
    quiet++;
    if (showAll) console.log(`${et(poll)} ET  no change (${lines.length} pages)`);
    continue;
  }
  const parts = [`${et(poll)} ET  ${saved.length} changed`];
  if (fetched.length > saved.length) parts.push(`${fetched.length - saved.length} re-sent with the same content`);
  if (fetched.length > 0) {
    parts.push(`as of ${tally(fetched.map((l) => l.asOf))}`);
    parts.push(`week ${tally(fetched.map((l) => l.week))}`);
    parts.push(`games considered ${tally(fetched.map((l) => l.gamesConsidered))}`);
    const modified = fetched.map((l) => l.lastModified).filter((m): m is string => !!m).map((m) => new Date(m).toISOString()).sort();
    if (modified.length > 0) {
      const from = et(modified[0]);
      const to = et(modified.at(-1)!);
      parts.push(`files written ${from === to ? from : `${from} to ${to}`} ET`);
    }
    const warned = fetched.filter((l) => (l.warnings ?? 0) > 0).length;
    if (warned > 0) parts.push(`${warned} with parser warnings`);
  }
  if (failed.length > 0) parts.push(`${failed.length} failed (${tally(failed.map((l) => l.status))})`);
  console.log(parts.join('; '));
}
console.log(`\n${quiet} polls with no change; ${failures} failed requests`);
