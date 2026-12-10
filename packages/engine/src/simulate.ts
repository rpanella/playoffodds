import {
  AWAY_WIN,
  createSimEvaluator,
  HOME_WIN,
  InputError,
  newTiebreakStats,
  STANDINGS_VERSION,
  TIE,
  type DrawInt,
  type Outcome,
  type SimEvaluator,
  type TiebreakStats,
} from '@playoffodds/standings';
import { DRIFT_MODELS, drawWalks, stepScales, type DriftParams } from './drift';
import { BRACKETS, regularSeasonWeeks, type BracketFormat } from './leagues';
import { KeyedRng, Purpose, RNG_ID } from './rng';
import type { ByResult, GameConditionals, Paired, PairedCounts, PairedGame, PairedOutput, SimInput, SimOutput, TargetCounts, TeamOdds } from './types';
import { validateAgainstSeason, validateSimInput } from './validate';
import { ENGINE_VERSION } from './version';

const logit = (p: number) => Math.log(p / (1 - p));

/** FNV-1a, 32 bits: a key's entity number for the keyed randomness. */
function fnv1a(text: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 0x01000193);
  return h >>> 0;
}

/**
 * A sim's tiebreak draws, each keyed by the tie it settles: its kind, the clubs in it, and how many times that tie came
 * up before in the same resolve. A tie that comes out the same in two worlds of a sim is drawn the same way however the
 * ties before it differ, so paired runs differ only where the forced game makes them (D88). The pick is among the clubs
 * in index order, whatever order they come in.
 */
export function tiebreakDraws(rng: KeyedRng, sim: number): DrawInt {
  const seen = new Map<string, number>();
  return (n, clubs, kind) => {
    const sorted = [...clubs].sort((a, b) => a - b);
    const tie = `${kind}|${sorted.join(',')}`;
    const nth = seen.get(tie) ?? 0;
    seen.set(tie, nth + 1);
    const pick = sorted[rng.stream(sim, Purpose.tiebreak, fnv1a(`${tie}#${nth}`)).int(n)]!;
    return clubs.indexOf(pick);
  };
}
const sigmoid = (x: number) => 1 / (1 + Math.exp(-x));

/**
 * NFL outcome from home win credit `m` and uniform `u` (01 §5): a tie takes probability
 * tau = min(tieRate, 2·min(m, 1−m)) split evenly from both sides, so expected credit stays m.
 */
export function outcomeFor(m: number, tieRate: number, u: number): Outcome {
  const tau = Math.min(tieRate, 2 * Math.min(m, 1 - m));
  return u < m - tau / 2 ? HOME_WIN : u < m + tau / 2 ? TIE : AWAY_WIN;
}

/** Additive counts from a range of sims. Ranges merge exactly, so any split gives the same output. */
export interface Tallies {
  sims: number;
  playoffs: Int32Array;
  divisions: Int32Array;
  seedCount: Int32Array;
  /** Per team, index r: reached round r (0 = made the playoffs); the last index is champion. */
  reached: Int32Array;
  winsHist: Int32Array;
  /** Per remaining game k and result r (RESULTS order): sims with that result, at k * 3 + r. */
  condSims: Int32Array;
  /**
   * Per remaining game k, result r, team t and target x (TARGETS order): sims with that result in which t reached x,
   * at ((k * 3 + r) * n + t) * 3 + x.
   */
  cond: Int32Array;
  clipped: number;
  stats: TiebreakStats;
}

/** A game's results in the order of `ByResult`. */
const RESULT_INDEX: Record<number, number> = { [HOME_WIN]: 0, [AWAY_WIN]: 1, [TIE]: 2 };
/** The targets counted per game result, in the order of a team's slot in `Tallies.cond`. */
const TARGETS = ['playoffs', 'division', 'top_seed'] as const;
const PLAYOFFS = 0;
const DIVISION = 1;
const TOP_SEED = 2;

/** Everything derived once from the input; each sim range only reads it. */
export interface PreparedRun {
  input: SimInput;
  evaluator: SimEvaluator;
  drift: DriftParams;
  bracket: BracketFormat;
  n: number;
  gameLogit: Float64Array;
  gameH: Int32Array;
  homeLogit: Float64Array;
  neutralLogit: Float64Array;
  roundH: number[];
  maxH: number;
  maxGames: number;
  warnings: string[];
}

export function prepareRun(input: SimInput): PreparedRun {
  validateSimInput(input);
  const evaluator = createSimEvaluator({ league: input.league, season: input.season, teams: input.teams, games: input.games });
  const idx = evaluator.index;
  const remaining = evaluator.remaining;
  validateAgainstSeason(input, idx, remaining, evaluator.rules);

  const drift = DRIFT_MODELS[input.params.drift]!;
  const bracket = BRACKETS[input.league]!;
  const n = idx.teamIds.length;

  // Remaining games: anchor logit and drift horizon.
  const byId = new Map(input.games.map((g) => [g.id, g]));
  const gameLogit = new Float64Array(remaining.length);
  const gameH = new Int32Array(remaining.length);
  remaining.forEach((gi, k) => {
    const g = byId.get(idx.gameIds[gi]!)!;
    gameLogit[k] = logit(g.p_home!);
    gameH[k] = Math.max(0, g.week! - input.current_week);
  });

  // Matchup matrices, re-indexed to the season's team order.
  const homeLogit = new Float64Array(n * n);
  const neutralLogit = new Float64Array(n * n);
  const mi = input.matchups.teams.map((id) => idx.teamIndex.get(id)!);
  for (let i = 0; i < n; i++) {
    for (let j = 0; j < n; j++) {
      if (i === j) continue;
      homeLogit[mi[i]! * n + mi[j]!] = logit(input.matchups.home[i]![j]!);
      neutralLogit[mi[i]! * n + mi[j]!] = logit(input.matchups.neutral[i]![j]!);
    }
  }

  const lastWeek = regularSeasonWeeks(bracket, input.season)!;
  const roundH = bracket.rounds.map((r) => Math.max(0, lastWeek + r.weeksAfter - input.current_week));
  const maxH = Math.max(0, ...roundH, ...gameH);
  const warnings: string[] = [];
  if (maxH > drift.max_horizon) warnings.push(`drift extrapolated beyond ${drift.max_horizon} weeks (max horizon ${maxH})`);

  return {
    input, evaluator, drift, bracket, n, gameLogit, gameH, homeLogit, neutralLogit, roundH, maxH,
    maxGames: Math.max(...idx.teamGames.map((g) => g.length)),
    warnings,
  };
}

export function emptyTallies(run: PreparedRun): Tallies {
  const { n, bracket, maxGames } = run;
  const games = run.gameLogit.length;
  return {
    sims: 0,
    playoffs: new Int32Array(n),
    divisions: new Int32Array(n),
    seedCount: new Int32Array(n * bracket.seedsPerConference),
    reached: new Int32Array(n * (bracket.rounds.length + 1)),
    winsHist: new Int32Array(n * (maxGames + 1)),
    condSims: new Int32Array(games * 3),
    cond: new Int32Array(games * 3 * n * TARGETS.length),
    clipped: 0,
    stats: newTiebreakStats(),
  };
}

export function mergeTallies(into: Tallies, from: Tallies): Tallies {
  into.sims += from.sims;
  for (const key of ['playoffs', 'divisions', 'seedCount', 'reached', 'winsHist', 'condSims', 'cond'] as const) {
    const a = into[key];
    const b = from[key];
    for (let i = 0; i < a.length; i++) a[i]! += b[i]!;
  }
  into.clipped += from.clipped;
  into.stats.draws += from.stats.draws;
  for (const k of Object.keys(into.stats.byReason) as (keyof TiebreakStats['byReason'])[]) into.stats.byReason[k] += from.stats.byReason[k];
  for (const k of Object.keys(into.stats.byKind) as (keyof TiebreakStats['byKind'])[]) into.stats.byKind[k] += from.stats.byKind[k];
  return into;
}

/** Simulate sims [from, to) (01 §3). Sim i draws the same numbers whatever range it runs in. */
export function simulateRange(run: PreparedRun, from: number, to: number): Tallies {
  const { input, evaluator, drift, bracket, n, gameLogit, gameH, homeLogit, neutralLogit, roundH, maxH, maxGames } = run;
  const idx = evaluator.index;
  const remaining = evaluator.remaining;
  const tieRate = input.params.tie_rate;
  const conferences = idx.conferenceNames.length;
  const S = bracket.seedsPerConference;
  const R = bracket.rounds.length;
  const tallies = emptyTallies(run);

  const width = maxH + 1;
  const scales = stepScales(drift, maxH);
  const walks = new Float64Array(n * width);
  const clip = drift.clip_logits;
  const driftBetween = (a: number, b: number, h: number): number => {
    const d = walks[a * width + h]! - walks[b * width + h]!;
    if (d > clip) { tallies.clipped++; return clip; }
    if (d < -clip) { tallies.clipped++; return -clip; }
    return d;
  };

  const rng = new KeyedRng(input.params.seed);
  const world = evaluator.newWorld();
  /** This sim's result of each remaining game, as a RESULT_INDEX. */
  const results = new Int8Array(remaining.length);
  /** This sim's team-and-target slots (t * 3 + x) reached, the first `reachedCount` of them. */
  const reachedSlots = new Int32Array(n * TARGETS.length);

  for (let sim = from; sim < to; sim++) {
    world.reset();
    drawWalks(rng, sim, n, maxH, drift, scales, walks);

    for (let k = 0; k < remaining.length; k++) {
      const g = remaining[k]!;
      const m = sigmoid(gameLogit[k]! + driftBetween(idx.home[g]!, idx.away[g]!, gameH[k]!));
      const outcome = outcomeFor(m, tieRate, rng.uniform(sim, Purpose.outcome, g));
      world.apply(g, outcome);
      results[k] = RESULT_INDEX[outcome]!;
    }

    const result = world.resolve(tiebreakDraws(rng, sim), tallies.stats);

    let reachedCount = 0;
    const champions: number[] = [];
    for (let c = 0; c < conferences; c++) {
      const seeds = result.seeds[c]!;
      seeds.forEach((team, i) => {
        tallies.playoffs[team]!++;
        tallies.seedCount[team * S + i]!++;
        tallies.reached[team * (R + 1)]!++;
        reachedSlots[reachedCount++] = team * TARGETS.length + PLAYOFFS;
        if (i === 0) reachedSlots[reachedCount++] = team * TARGETS.length + TOP_SEED;
      });
      // Alive teams as 0-based seed numbers, kept in seed order; the bracket reseeds every round.
      let alive = seeds.map((_, i) => i);
      for (let r = 0; r < R - 1; r++) {
        const playing = r === 0 ? alive.slice(bracket.byes) : alive;
        const next = r === 0 ? alive.slice(0, bracket.byes) : [];
        for (let i = 0; i < playing.length / 2; i++) {
          const hi = seeds[playing[i]!]!;
          const lo = seeds[playing[playing.length - 1 - i]!]!;
          const p = sigmoid(homeLogit[hi * n + lo]! + driftBetween(hi, lo, roundH[r]!));
          const won = rng.uniform(sim, Purpose.playoff, c * 16 + r * 4 + i) < p;
          next.push(won ? playing[i]! : playing[playing.length - 1 - i]!);
        }
        alive = next.sort((a, b) => a - b);
        for (const s of alive) tallies.reached[seeds[s]! * (R + 1) + r + 1]!++;
      }
      champions.push(seeds[alive[0]!]!);
    }

    // Final between the two conference champions.
    const [a, b] = champions as [number, number];
    const final = R - 1;
    const base = bracket.rounds[final]!.neutral ? neutralLogit[a * n + b]! : homeLogit[a * n + b]!;
    const pa = sigmoid(base + driftBetween(a, b, roundH[final]!));
    const champion = rng.uniform(sim, Purpose.playoff, conferences * 16) < pa ? a : b;
    tallies.reached[champion * (R + 1) + R]!++;

    const w = world.state.w;
    for (let t = 0; t < n; t++) {
      tallies.winsHist[t * (maxGames + 1) + w[t]!]!++;
      tallies.divisions[t]! += result.divisionWinner[t]!;
      if (result.divisionWinner[t]) reachedSlots[reachedCount++] = t * TARGETS.length + DIVISION;
    }

    // Odds by each remaining game's result: this sim counts under the result each game had in it.
    const perResult = n * TARGETS.length;
    for (let k = 0; k < remaining.length; k++) {
      const kr = k * 3 + results[k]!;
      tallies.condSims[kr]!++;
      const base = kr * perResult;
      for (let j = 0; j < reachedCount; j++) tallies.cond[base + reachedSlots[j]!]!++;
    }
  }
  tallies.sims = to - from;
  return tallies;
}

export function summarize(run: PreparedRun, tallies: Tallies): Omit<SimOutput, 'runtime_ms'> {
  const { evaluator, bracket, drift, maxGames, input } = run;
  const sims = tallies.sims;
  const S = bracket.seedsPerConference;
  const R = bracket.rounds.length;
  const roundNames = [...bracket.rounds.slice(1).map((r) => r.name), 'champion'];

  const teams: Record<string, TeamOdds> = {};
  evaluator.index.teamIds.forEach((id, t) => {
    const hist: Record<string, number> = {};
    let mean = 0;
    const cut = { p10: -1, p50: -1, p90: -1 };
    let cumulative = 0;
    for (let w = 0; w <= maxGames; w++) {
      const count = tallies.winsHist[t * (maxGames + 1) + w]!;
      if (count === 0) continue;
      hist[String(w)] = count / sims;
      mean += (w * count) / sims;
      cumulative += count;
      if (cut.p10 < 0 && cumulative >= 0.1 * sims) cut.p10 = w;
      if (cut.p50 < 0 && cumulative >= 0.5 * sims) cut.p50 = w;
      if (cut.p90 < 0 && cumulative >= 0.9 * sims) cut.p90 = w;
    }
    const p_round: Record<string, number> = {};
    roundNames.forEach((name, i) => {
      p_round[name] = tallies.reached[t * (R + 1) + i + 1]! / sims;
    });
    teams[id] = {
      p_playoffs: tallies.playoffs[t]! / sims,
      p_division: tallies.divisions[t]! / sims,
      p_seed: Array.from({ length: S }, (_, i) => tallies.seedCount[t * S + i]! / sims),
      p_round,
      wins: { mean, ...cut, hist },
    };
  });

  const { n } = run;
  const conditionals: Record<string, GameConditionals> = {};
  evaluator.remaining.forEach((g, k) => {
    const byResult = (at: (r: number) => number): ByResult => [at(0), at(1), at(2)];
    const gameTeams: Record<string, TargetCounts> = {};
    evaluator.index.teamIds.forEach((id, t) => {
      const count = (x: number) => byResult((r) => tallies.cond[((k * 3 + r) * n + t) * TARGETS.length + x]!);
      const counts = { playoffs: count(PLAYOFFS), division: count(DIVISION), top_seed: count(TOP_SEED) };
      if (TARGETS.some((x) => counts[x].some((c) => c > 0))) gameTeams[id] = counts;
    });
    conditionals[evaluator.index.gameIds[g]!] = { sims: byResult((r) => tallies.condSims[k * 3 + r]!), teams: gameTeams };
  });

  return {
    schema: 'sim-output/1',
    engine_version: ENGINE_VERSION,
    standings_version: STANDINGS_VERSION,
    rules_id: evaluator.rules.id,
    drift_id: drift.id,
    rng_id: RNG_ID,
    sims,
    seed: input.params.seed,
    teams,
    conditionals,
    diagnostics: {
      tiebreak_draws: { count: tallies.stats.draws, by_reason: { ...tallies.stats.byReason }, by_kind: { ...tallies.stats.byKind } },
      drift_clipped: tallies.clipped,
      warnings: [...run.warnings],
    },
  };
}

/** Simulate the rest of the season and the playoffs `params.sims` times. Pure: the caller does I/O and timing. */
export function simulate(input: SimInput): Omit<SimOutput, 'runtime_ms'> {
  const run = prepareRun(input);
  return summarize(run, simulateRange(run, 0, input.params.sims));
}

/**
 * Paired runs (features/13 §2): every sim of a range played twice for each paired game, with the same drift and every
 * other game's result as the sim had, once with the home team winning it and once with the away team winning it. Per
 * game j, team t and target x (TARGETS order), at ((j * n + t) * 3 + x) * 3: sims it reached x in with the home win
 * forced, with the away win forced, and in exactly one of the two (the paired difference's spread). Additive.
 */
export interface PairedTallies {
  sims: number;
  counts: Int32Array;
  stats: TiebreakStats;
}

/** A paired run's sim count, held to the same range as `params.sims`. */
export function validatePairedSims(sims: number): void {
  if (!Number.isInteger(sims) || sims < 1 || sims > 10_000_000) throw new InputError('paired sims must be an integer in 1..10,000,000');
}

/** The remaining-game indices of `ids`, which must all be games still to play. */
export function pairedGames(run: PreparedRun, ids: string[]): number[] {
  const { evaluator } = run;
  const byId = new Map(evaluator.remaining.map((g, k) => [evaluator.index.gameIds[g]!, k]));
  return ids.map((id) => byId.get(id) ?? (() => { throw new InputError(`paired game ${id} is not a game still to play`); })());
}

export function emptyPairedTallies(run: PreparedRun, games: number[]): PairedTallies {
  return { sims: 0, counts: new Int32Array(games.length * run.n * TARGETS.length * 3), stats: newTiebreakStats() };
}

export function mergePairedTallies(into: PairedTallies, from: PairedTallies): PairedTallies {
  into.sims += from.sims;
  for (let i = 0; i < into.counts.length; i++) into.counts[i]! += from.counts[i]!;
  into.stats.draws += from.stats.draws;
  for (const k of Object.keys(into.stats.byReason) as (keyof TiebreakStats['byReason'])[]) into.stats.byReason[k] += from.stats.byReason[k];
  for (const k of Object.keys(into.stats.byKind) as (keyof TiebreakStats['byKind'])[]) into.stats.byKind[k] += from.stats.byKind[k];
  return into;
}

/**
 * For runs that replay the main run's sims (paired runs, clinch weeks): a function that puts sim `sim`'s result of each
 * remaining game into `outcomes`, exactly as the main run draws it (the same drift walks and numbers).
 */
export function replayDrawer(run: PreparedRun): (rng: KeyedRng, sim: number, outcomes: Outcome[]) => void {
  const { input, evaluator, drift, n, gameLogit, gameH, maxH } = run;
  const idx = evaluator.index;
  const remaining = evaluator.remaining;
  const tieRate = input.params.tie_rate;
  const width = maxH + 1;
  const scales = stepScales(drift, maxH);
  const walks = new Float64Array(n * width);
  const clip = drift.clip_logits;
  const driftBetween = (a: number, b: number, h: number): number =>
    Math.max(-clip, Math.min(clip, walks[a * width + h]! - walks[b * width + h]!));

  return (rng, sim, outcomes) => {
    drawWalks(rng, sim, n, maxH, drift, scales, walks);
    for (let k = 0; k < remaining.length; k++) {
      const g = remaining[k]!;
      const m = sigmoid(gameLogit[k]! + driftBetween(idx.home[g]!, idx.away[g]!, gameH[k]!));
      outcomes[k] = outcomeFor(m, tieRate, rng.uniform(sim, Purpose.outcome, g));
    }
  };
}

/** Paired runs of sims [from, to) for `games` (remaining-game indices, from `pairedGames`). */
export function simulatePairedRange(run: PreparedRun, games: number[], from: number, to: number): PairedTallies {
  const { input, evaluator, n } = run;
  const idx = evaluator.index;
  const remaining = evaluator.remaining;
  const conferences = idx.conferenceNames.length;
  const X = TARGETS.length;
  const tallies = emptyPairedTallies(run, games);

  const rng = new KeyedRng(input.params.seed);
  const draw = replayDrawer(run);
  const world = evaluator.newWorld();
  /** This sim's result of each remaining game, as the main run draws it. */
  const outcomes: Outcome[] = new Array(remaining.length);
  /** Per team and target, whether it was reached with the home win forced (index 0) and the away win (index 1). */
  const reached = [new Uint8Array(n * X), new Uint8Array(n * X)];

  for (let sim = from; sim < to; sim++) {
    draw(rng, sim, outcomes);

    games.forEach((forced, j) => {
      for (const side of [0, 1]) {
        world.reset();
        for (let k = 0; k < remaining.length; k++) {
          world.apply(remaining[k]!, k === forced ? (side === 0 ? HOME_WIN : AWAY_WIN) : outcomes[k]!);
        }
        // Draws keyed by the tie, so both sides draw an unchanged tie alike.
        const result = world.resolve(tiebreakDraws(rng, sim), tallies.stats);
        const hit = reached[side]!;
        hit.fill(0);
        for (let c = 0; c < conferences; c++) {
          result.seeds[c]!.forEach((team, i) => {
            hit[team * X + PLAYOFFS] = 1;
            if (i === 0) hit[team * X + TOP_SEED] = 1;
          });
        }
        for (let t = 0; t < n; t++) if (result.divisionWinner[t]) hit[t * X + DIVISION] = 1;
      }
      const [home, away] = reached as [Uint8Array, Uint8Array];
      const base = j * n * X * 3;
      for (let s = 0; s < n * X; s++) {
        const at = base + s * 3;
        tallies.counts[at]! += home[s]!;
        tallies.counts[at + 1]! += away[s]!;
        if (home[s] !== away[s]) tallies.counts[at + 2]!++;
      }
    });
  }
  tallies.sims = to - from;
  return tallies;
}

export function summarizePaired(run: PreparedRun, games: number[], tallies: PairedTallies): Omit<PairedOutput, 'runtime_ms'> {
  const { evaluator, n, input } = run;
  const X = TARGETS.length;
  const out: Record<string, PairedGame> = {};
  games.forEach((k, j) => {
    const teams: Record<string, PairedCounts> = {};
    evaluator.index.teamIds.forEach((id, t) => {
      const at = (x: number): Paired => {
        const i = ((j * n + t) * X + x) * 3;
        return [tallies.counts[i]!, tallies.counts[i + 1]!, tallies.counts[i + 2]!];
      };
      const counts = { playoffs: at(PLAYOFFS), division: at(DIVISION), top_seed: at(TOP_SEED) };
      if (TARGETS.some((x) => counts[x][0] > 0 || counts[x][1] > 0)) teams[id] = counts;
    });
    out[evaluator.index.gameIds[evaluator.remaining[k]!]!] = { teams };
  });
  return {
    schema: 'paired-output/1',
    engine_version: ENGINE_VERSION,
    standings_version: STANDINGS_VERSION,
    rules_id: evaluator.rules.id,
    sims: tallies.sims,
    seed: input.params.seed,
    games: out,
    diagnostics: { tiebreak_draws: { count: tallies.stats.draws, by_reason: { ...tallies.stats.byReason }, by_kind: { ...tallies.stats.byKind } } },
  };
}

/** Paired runs of `sims` sims (the input's own count by default) for the games `ids`. Pure: the caller does I/O and timing. */
export function simulatePaired(input: SimInput, ids: string[], sims = input.params.sims): Omit<PairedOutput, 'runtime_ms'> {
  validatePairedSims(sims);
  const run = prepareRun(input);
  const games = pairedGames(run, ids);
  return summarizePaired(run, games, simulatePairedRange(run, games, 0, sims));
}
