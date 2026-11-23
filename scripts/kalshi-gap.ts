// How far our playoff odds are from Kalshi's, and how much of that gap comes from our win totals
// differing from Kalshi's. Runs a snapshot input as-is, then again with per-team strength offsets on the
// projected games that make our mean wins match Kalshi's win ladders, and compares both runs with
// Kalshi's de-vigged playoff and division prices. Whatever gap survives the second run is not about win
// totals: the shape of the win distribution, schedule and tiebreak structure, or Kalshi's playoff and
// win-total markets disagreeing with each other.
//
//   npx tsx scripts/kalshi-gap.ts --input=storage/app/private/snapshots/nfl/2026/<id>.json.gz [--sims=100000]
// Writes .spike/kalshi-gap.json.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { gunzipSync } from 'node:zlib';
import { DRIFT_MODELS, prepareRun, simulateRange, summarize, type SimInput, type SimOutput } from '../packages/engine/src';
import { nflFutures, nflSeasonWins, winMoments } from './lib/kalshi';

const arg = (name: string, fallback: string) => process.argv.find((a) => a.startsWith(`--${name}=`))?.slice(name.length + 3) ?? fallback;
const path = arg('input', '');
if (!path) throw new Error('--input=<snapshot input .json or .json.gz> is required');
const bytes = readFileSync(path);
const base: SimInput = JSON.parse((path.endsWith('.gz') ? gunzipSync(bytes) : bytes).toString('utf8'));
const sims = Number(arg('sims', '100000'));

const L = (p: number) => Math.log(p / (1 - p));
const S = (x: number) => 1 / (1 + Math.exp(-x));
const clampP = (p: number) => Math.min(0.995, Math.max(0.005, p));
const teams = base.teams;
const ids = teams.map((t) => t.id);
const short = (id: string) => id.slice(4).toUpperCase();

const banked = new Map(ids.map((id) => [id, 0]));
const record = new Map(ids.map((id) => [id, [0, 0, 0]]));
for (const g of base.games) {
  if (g.status !== 'final' || g.season_type !== 'regular') continue;
  const hs = g.home_score!, as = g.away_score!;
  const [h, a] = [record.get(g.home)!, record.get(g.away)!];
  if (hs > as) { h[0]!++; a[1]!++; banked.set(g.home, banked.get(g.home)! + 1); }
  else if (hs < as) { a[0]!++; h[1]!++; banked.set(g.away, banked.get(g.away)! + 1); }
  else { h[2]!++; a[2]!++; }
}

const market = await nflFutures(teams);
const kLadders = await nflSeasonWins(banked);
const kWins = new Map([...kLadders].map(([t, atLeast]) => [t, winMoments(atLeast)]));
for (const id of ids) if (!kWins.has(id)) throw new Error(`no Kalshi win ladder for ${id}`);

/**
 * One run with per-team logit offsets on projected games and the postseason matchups (market lines
 * untouched), with the drift model's variance scaled by `driftScale`.
 */
function run(delta: Map<string, number>, driftScale = 1): SimOutput['teams'] {
  const drift = DRIFT_MODELS[base.params.drift]!;
  const driftId = `${drift.id}-x${driftScale}`;
  DRIFT_MODELS[driftId] = { ...drift, id: driftId, team_increment_var: drift.team_increment_var.map((v) => v * driftScale), team_walk_var: drift.team_walk_var * driftScale };
  const d = (t: string) => delta.get(t) ?? 0;
  const shift = (p: number, home: string, away: string) => S(L(p) + d(home) - d(away));
  const mt = base.matchups.teams;
  const input: SimInput = {
    ...base,
    games: base.games.map((g) => (g.status === 'scheduled' && g.p_source === 'projected' ? { ...g, p_home: shift(g.p_home!, g.home, g.away) } : g)),
    matchups: {
      ...base.matchups,
      home: base.matchups.home.map((row, i) => row.map((p, j) => (p === null ? null : shift(p, mt[i]!, mt[j]!)))),
      neutral: base.matchups.neutral.map((row, i) => row.map((p, j) => (p === null ? null : shift(p, mt[i]!, mt[j]!)))),
    },
    // One seed for every run: common random numbers, so differences between runs are the offsets, not noise.
    params: { ...base.params, sims, seed: 'kalshi-gap', drift: driftId },
  };
  const prepared = prepareRun(input);
  return summarize(prepared, simulateRange(prepared, 0, sims)).teams;
}

const sdOf = (hist: Record<string, number>) => {
  let m = 0, m2 = 0;
  for (const [w, p] of Object.entries(hist)) { m += Number(w) * p; m2 += Number(w) ** 2 * p; }
  return Math.sqrt(Math.max(0, m2 - m * m));
};

const zero = new Map(ids.map((id) => [id, 0]));
const asIs = run(zero);

// Kalshi's ladders needn't sum to the wins actually left in the season; spread any difference evenly so
// every target is reachable (offsets only act through differences between teams).
const kalshiTotal = ids.reduce((s, id) => s + kWins.get(id)!.mean, 0);
const oursTotal = ids.reduce((s, id) => s + asIs[id]!.wins.mean, 0);
const target = new Map(ids.map((id) => [id, kWins.get(id)!.mean - (kalshiTotal - oursTotal) / ids.length]));

/** Offsets that make our mean wins match Kalshi's: Newton steps with d E[W] / d offset ≈ Σ p(1 − p) over the team's projected games. */
function matchWins(driftScale: number) {
  const delta = new Map(zero);
  let out = driftScale === 1 ? asIs : run(delta, driftScale);
  const history: number[] = [];
  for (let iter = 0; iter < 10; iter++) {
    const slope = new Map(ids.map((id) => [id, 0]));
    for (const g of base.games) {
      if (g.status !== 'scheduled' || g.p_source !== 'projected') continue;
      const p = S(L(g.p_home!) + delta.get(g.home)! - delta.get(g.away)!);
      slope.set(g.home, slope.get(g.home)! + p * (1 - p));
      slope.set(g.away, slope.get(g.away)! + p * (1 - p));
    }
    const err = ids.map((id) => target.get(id)! - out[id]!.wins.mean);
    history.push(Math.max(...err.map(Math.abs)));
    if (history.at(-1)! < 0.005) break;
    ids.forEach((id, i) => delta.set(id, delta.get(id)! + err[i]! / Math.max(slope.get(id)!, 0.25)));
    out = run(delta, driftScale);
  }
  return { delta, out, history };
}
const fit1 = matchWins(1);
const { delta, out: matched, history: fitHistory } = fit1;

const rows = teams.map((t) => {
  const [w, l, tie] = record.get(t.id)!;
  const k = kWins.get(t.id)!;
  const kp = market.playoffs.fair.get(t.id)!, kd = market.division.fair.get(t.id)!;
  const a = asIs[t.id]!, m = matched[t.id]!;
  return {
    team: t.id, conference: t.conference, division_name: t.division,
    record: `${w}-${l}${tie ? `-${tie}` : ''}`,
    wins: { ours: a.wins.mean, kalshi: k.mean, gap: a.wins.mean - k.mean },
    winsSd: { ours: sdOf(a.wins.hist), kalshi: k.sd, matched: sdOf(m.wins.hist) },
    offset: delta.get(t.id)!,
    playoffs: { ours: a.p_playoffs, kalshi: kp, gap: a.p_playoffs - kp, matched: m.p_playoffs, residual: m.p_playoffs - kp },
    division: { ours: a.p_division, kalshi: kd, gap: a.p_division - kd, matched: m.p_division, residual: m.p_division - kd },
  };
});

const mean = (xs: number[]) => xs.reduce((a, b) => a + b, 0) / xs.length;
const corr = (xs: number[], ys: number[]) => {
  const mx = mean(xs), my = mean(ys);
  const sxy = xs.reduce((s, x, i) => s + (x - mx) * (ys[i]! - my), 0);
  return sxy / Math.sqrt(xs.reduce((s, x) => s + (x - mx) ** 2, 0) * ys.reduce((s, y) => s + (y - my) ** 2, 0));
};
/** Gap statistics in probability points and in logits (logits weigh 95% → 90% like 50% → 34%). */
const stats = (key: 'playoffs' | 'division') => {
  const g = rows.map((r) => r[key].gap), res = rows.map((r) => r[key].residual);
  const lg = rows.map((r) => L(clampP(r[key].ours)) - L(clampP(r[key].kalshi)));
  const lres = rows.map((r) => L(clampP(r[key].matched)) - L(clampP(r[key].kalshi)));
  const ss = (xs: number[]) => xs.reduce((s, x) => s + x * x, 0);
  return {
    mae: { asIs: mean(g.map(Math.abs)), matched: mean(res.map(Math.abs)) },
    explained: { prob: 1 - ss(res) / ss(g), logit: 1 - ss(lres) / ss(lg) },
    corrWithWinGap: corr(rows.map((r) => r.wins.gap), g),
  };
};
/** P(W ≥ k) for k = 0..17 from a sim histogram. */
const atLeastOf = (hist: Record<string, number>) => {
  const out = new Array<number>(18).fill(0);
  for (const [w, p] of Object.entries(hist)) for (let k = 0; k <= Math.min(17, Number(w)); k++) out[k]! += p;
  return out;
};
/** Slope of logit(ours) on logit(Kalshi): above 1 means ours is more extreme (more confident) than Kalshi's. */
const logitSlope = (pairs: [number, number][]) => {
  const pts = pairs.map(([o, k]) => [L(k), L(clampP(o))] as const);
  const mx = mean(pts.map((p) => p[0])), my = mean(pts.map((p) => p[1]));
  return pts.reduce((s, p) => s + (p[0] - mx) * (p[1] - my), 0) / pts.reduce((s, p) => s + (p[0] - mx) ** 2, 0);
};
// Teams Kalshi prices between 5% and 95%: outside that, its 1¢ tick and longshot pricing dominate.
const inMid = (p: number) => p >= 0.05 && p <= 0.95;
const midPlayoffs = new Set(rows.filter((r) => inMid(r.playoffs.kalshi)).map((r) => r.team));
const midDivision = new Set(rows.filter((r) => inMid(r.division.kalshi)).map((r) => r.team));
const midRows = rows.filter((r) => midPlayoffs.has(r.team));

// Win ladders rung by rung, ours (win totals matched) against Kalshi's: the heavily traded middle rungs,
// and the thin tails.
const rungs = { center: [] as [number, number][], tail: [] as number[] };
for (const id of ids) {
  const ours = atLeastOf(matched[id]!.wins.hist), kal = kLadders.get(id)!;
  for (let k = banked.get(id)! + 1; k <= 17; k++) {
    const kp = kal[k]!;
    if (kp >= 0.15 && kp <= 0.85) rungs.center.push([ours[k]!, kp]);
    // Folded so that positive always means Kalshi puts more probability in the tail than we do.
    else if (kp > 0.01 && kp < 0.15) rungs.tail.push(kp - ours[k]!);
    else if (kp > 0.85 && kp < 0.99) rungs.tail.push(ours[k]! - kp);
  }
}

// How much more strength uncertainty (drift variance) would close the rest of the gap?
const driftScan = [1, 1.5, 2, 3].map((scale) => {
  const { out } = scale === 1 ? fit1 : matchWins(scale);
  const pairs = (key: 'p_playoffs' | 'p_division', kal: Map<string, number>, only: Set<string>) =>
    ids.filter((id) => only.has(id)).map((id) => [out[id]![key], kal.get(id)!] as [number, number]);
  const po = pairs('p_playoffs', market.playoffs.fair, midPlayoffs), dv = pairs('p_division', market.division.fair, midDivision);
  return {
    scale,
    winSd: mean(ids.map((id) => sdOf(out[id]!.wins.hist))),
    playoffs: { mae: mean(po.map(([o, k]) => Math.abs(o - k))), slope: logitSlope(po) },
    division: { mae: mean(dv.map(([o, k]) => Math.abs(o - k))), slope: logitSlope(dv) },
  };
});

const report = {
  as_of: base.as_of, kalshi_fetched_at: new Date().toISOString(), sims,
  kalshi: { playoffsOverround: market.playoffs.overround, winTotalSum: kalshiTotal, oursWinTotalSum: oursTotal },
  fitHistory,
  winGapMae: mean(rows.map((r) => Math.abs(r.wins.gap))),
  winSd: { ours: mean(rows.map((r) => r.winsSd.ours)), kalshi: mean(rows.map((r) => r.winsSd.kalshi)) },
  playoffs: stats('playoffs'),
  division: stats('division'),
  residualCorrWithSdGap: corr(rows.map((r) => r.winsSd.matched - r.winsSd.kalshi), rows.map((r) => r.playoffs.residual)),
  midRange: {
    teams: [...midPlayoffs],
    mae: { asIs: mean(midRows.map((r) => Math.abs(r.playoffs.gap))), matched: mean(midRows.map((r) => Math.abs(r.playoffs.residual))) },
    slope: { asIs: logitSlope(midRows.map((r) => [r.playoffs.ours, r.playoffs.kalshi])), matched: logitSlope(midRows.map((r) => [r.playoffs.matched, r.playoffs.kalshi])) },
  },
  ladder: { centerRungs: rungs.center.length, centerSlope: logitSlope(rungs.center), centerMae: mean(rungs.center.map(([o, k]) => Math.abs(o - k))), tailRungs: rungs.tail.length, tailExtra: mean(rungs.tail) },
  driftScan,
  rows,
};
mkdirSync('.spike', { recursive: true });
writeFileSync('.spike/kalshi-gap.json', JSON.stringify(report, null, 2));

const pct = (p: number) => (100 * p).toFixed(1).padStart(5);
const sgn = (x: number, d = 1) => `${x >= 0 ? '+' : ''}${x.toFixed(d)}`.padStart(d + 4);
console.log(`input as of ${base.as_of}, Kalshi fetched ${report.kalshi_fetched_at}, ${sims} sims`);
console.log(`Kalshi playoff prices sum to ${Object.entries(market.playoffs.overround).map(([c, s]) => `${c} ${s.toFixed(2)}`).join(', ')} (7 each after de-vig)`);
console.log(`Kalshi win totals sum to ${kalshiTotal.toFixed(1)}, ours ${oursTotal.toFixed(1)}; win-match fit max error by step: ${fitHistory.map((x) => x.toFixed(3)).join(' → ')}`);
console.log(`mean |win gap| ${report.winGapMae.toFixed(2)} · mean win SD ours ${report.winSd.ours.toFixed(2)} Kalshi ${report.winSd.kalshi.toFixed(2)}`);
for (const k of ['playoffs', 'division'] as const) {
  const s = report[k];
  console.log(`${k}: MAE ${pct(s.mae.asIs)} pp as-is → ${pct(s.mae.matched)} pp with win totals matched · gap explained ${(100 * s.explained.prob).toFixed(0)}% (prob²), ${(100 * s.explained.logit).toFixed(0)}% (logit²) · corr(gap, win gap) ${s.corrWithWinGap.toFixed(2)}`);
}
console.log(`corr(playoff residual, win SD ours − Kalshi) ${report.residualCorrWithSdGap.toFixed(2)}`);
const mr = report.midRange, ld = report.ladder;
console.log(`mid-range teams (Kalshi playoffs 5–95%, ${mr.teams.length}): MAE ${pct(mr.mae.asIs)} → ${pct(mr.mae.matched)} pp · logit slope ours on Kalshi ${mr.slope.asIs.toFixed(2)} → ${mr.slope.matched.toFixed(2)}`);
console.log(`win ladders with win totals matched: ${ld.centerRungs} middle rungs (Kalshi 15–85%) slope ${ld.centerSlope.toFixed(2)}, MAE ${pct(ld.centerMae)} pp · ${ld.tailRungs} tail rungs: Kalshi heavier by ${pct(ld.tailExtra)} pp on average`);
console.log('drift variance scale, win totals re-matched each time (mid-range teams):');
for (const d of driftScan) console.log(`  x${d.scale}: mean win SD ${d.winSd.toFixed(2)} · playoffs MAE ${pct(d.playoffs.mae)} slope ${d.playoffs.slope.toFixed(2)} · division MAE ${pct(d.division.mae)} slope ${d.division.slope.toFixed(2)}`);
console.log('\nteam  record |  wins ours  Kal   gap | SD ours Kal | playoffs ours   Kal    gap | matched  resid | division ours   Kal    gap  resid');
for (const r of [...rows].sort((a, b) => Math.abs(b.playoffs.gap) - Math.abs(a.playoffs.gap))) {
  console.log(
    `${short(r.team).padEnd(4)} ${r.record.padStart(7)} | ${r.wins.ours.toFixed(2).padStart(9)} ${r.wins.kalshi.toFixed(2).padStart(5)} ${sgn(r.wins.gap, 2)} | ${r.winsSd.ours.toFixed(2).padStart(7)} ${r.winsSd.kalshi.toFixed(2)} |`
    + ` ${pct(r.playoffs.ours).padStart(13)} ${pct(r.playoffs.kalshi)} ${sgn(100 * r.playoffs.gap)} | ${pct(r.playoffs.matched).padStart(7)} ${sgn(100 * r.playoffs.residual)} |`
    + ` ${pct(r.division.ours).padStart(13)} ${pct(r.division.kalshi)} ${sgn(100 * r.division.gap)} ${sgn(100 * r.division.residual)}`,
  );
}
