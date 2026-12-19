<?php

namespace App\Services\Snapshots;

use App\Jobs\ReproveSolverClaims;
use App\Jobs\ReproveSolverClaimsLong;
use App\Models\ClinchContradiction;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\Snapshot;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Arr;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * The claims that rest on the engine's solver rather than on a search (D73, D78), searched again by the search
 * alone. Such a claim is pending until then, and pages show nothing of it (`ClinchStatus::shownStatus`,
 * `ClinchScenario::shownAlternatives`): a clinch or an elimination, "controls its own destiny", and each way a list
 * holds that rests on the solver (its kept ways; the written ways follow from those). What the search finds is kept
 * on the row: confirmed, which is when the claim is shown; undecided, which leaves it pending; or contradicted, when
 * the search finds a completion that breaks the claim. That is a fault of the engine: the claim is never shown, the
 * completion is kept with the row and, with the claim, in a row of its own (`ClinchContradiction`: the claim's row
 * is replaced when the snapshot's lists are computed again), the error is logged, and no scenarios output kept for
 * the season so far is handed to a later run (`ScenarioOutputs::voidSeason`). A copied row keeps what it has, so
 * each claim is searched once.
 *
 * A run of the job has its time (`snapshots.reproof`). A claim it didn't get to stays unsearched, and the next run
 * takes it up. Queued after a snapshot's clinch statuses (so a failed scenarios job doesn't keep them from it) and
 * after its scenarios, and by `snapshot:clinch` for the current snapshots while a claim is unsearched.
 *
 * A claim that search leaves undecided gets one more, much longer (`runLong`, `snapshots.reproof.long`), on the long
 * scenarios run's worker. One it doesn't settle either is undecided for good.
 */
class SolverReproof
{
    public const CONFIRMED = 'confirmed';

    /** Not settled by the search; the long search takes it up. */
    public const UNDECIDED = 'undecided';

    /** Not settled by the long search either: the claim stays pending, and no search takes it up again. */
    public const UNDECIDED_LONG = 'undecided_long';

    public const CONTRADICTED = 'contradicted';

    /** How many contradicted claims a snapshot's diagnostics hold with their completions; each has its own row. */
    private const KEPT_CONTRADICTIONS = 20;

    /**
     * The worse an outcome, the higher: a list takes the worst of its kept ways'. Undecided with the long search
     * still to come is above undecided for good, so the long search finds a list while any of its ways waits for it.
     */
    private const RANK = [self::CONFIRMED => 0, self::UNDECIDED_LONG => 1, self::UNDECIDED => 2, self::CONTRADICTED => 3];

    public function __construct(private readonly EngineCli $engine) {}

    /** Queues the job if some claim of the snapshot rests on the solver and hasn't been searched again. */
    public static function queueIfNeeded(Snapshot $snapshot): void
    {
        if (self::statusesAt($snapshot, null)->doesntExist() && self::listsAt($snapshot, null)->isEmpty()) {
            return;
        }
        try {
            ReproveSolverClaims::dispatch($snapshot->id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /**
     * Queues the long search for the season of a current snapshot that has a claim for it, and may have it searched
     * now (`longWanted`). Asked after each run of the search, and by `snapshot:clinch`.
     */
    public static function queueLongIfWanted(Snapshot $snapshot): void
    {
        if (! CurrentSnapshot::where('snapshot_id', $snapshot->id)->exists() || ! self::longWanted($snapshot)) {
            return;
        }
        try {
            ReproveSolverClaimsLong::dispatch($snapshot->season_id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /** Searches the snapshot's solver claims not yet searched again, as far as one run's time goes. */
    public function run(Snapshot $snapshot): void
    {
        self::settleUnprovable($snapshot, null);
        [$claims, $owners] = $this->claims($snapshot, null);
        if ($claims === []) {
            return;
        }

        $input = InputBuilder::stored($snapshot)
            ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input for the solver reproof");
        $output = $this->engine->reprove($input + [
            'claims' => $claims,
            'search_time_limit_ms' => config()->integer('snapshots.reproof.search_ms'),
            'total_time_limit_ms' => config()->integer('snapshots.reproof.total_ms'),
        ]);
        $kept = $this->record($snapshot, $input, $claims, $owners, $output, long: false);
        // A copy that became current while the claims were searched has them unsearched: it gets what was found.
        $current = self::current($snapshot->season_id);
        foreach ($current !== null && $current->id !== $snapshot->id ? $kept : [] as $settled) {
            $this->carry($snapshot, $current, $settled, null);
        }
    }

    /**
     * The long search (`snapshots.reproof.long`): the claims of the season's current snapshot that the search left
     * undecided, each searched once more for much longer, at the lowest priority. One claim at a time, so each answer
     * is kept, and shown, as soon as it is found. A claim it doesn't settle either is undecided for good
     * (`UNDECIDED_LONG`): it stays pending and isn't searched again.
     *
     * Each search is of the snapshot that is current when it starts, and its answer is kept with that snapshot as the
     * search's are: a row replaced meanwhile gets none. When only the odds moved meanwhile, the snapshot that is
     * current by then is a copy with the same claim, and has the answer too (`carry`); the run goes on with it. When
     * results came in, the new snapshot has other claims, and the search has them first: the run ends.
     *
     * A run searches a claim once, whatever became of its answer, so it ends. It ends, too, when it may not go on
     * (`longWanted`), after `total_ms`, and once a deploy has told the queue workers to restart (`queue:restart`),
     * which a worker does only between jobs; `snapshot:clinch` queues it again while there is a claim for it.
     *
     * A search that fails has had its time (it counts as the others' does), and the run goes on with the other
     * claims; a second failure in a run ends it. Which claims failed is kept for the results they are on, and a run
     * takes those last, the one that failed longest ago first, so claims that always fail never keep another from
     * its search, whatever copies are made between the runs.
     */
    public function runLong(int $seasonId): void
    {
        $searchMs = config()->integer('snapshots.reproof.long.search_ms');
        $until = now()->addMilliseconds(config()->integer('snapshots.reproof.long.total_ms'));
        $restart = Cache::get('illuminate:queue:restart');
        $searched = []; // the claims searched in this run
        $failures = 0;
        while (now()->lessThan($until) && Cache::get('illuminate:queue:restart') === $restart) {
            $snapshot = self::current($seasonId);
            if ($snapshot === null || ! self::longWanted($snapshot)) {
                return;
            }
            self::settleUnprovable($snapshot, self::UNDECIDED);
            [$claims, $owners] = $this->claims($snapshot, self::UNDECIDED);
            $keys = array_map(fn (array $claim): string => sha1(json_encode($claim, JSON_THROW_ON_ERROR)), $claims);
            // The claims whose search has not failed first, then those whose has, the one that failed longest ago first.
            $failedAt = array_flip(Cache::get(self::failedKey($snapshot), []));
            $order = array_keys($claims);
            usort($order, fn (int $a, int $b): int => [$failedAt[$keys[$a]] ?? -1, $a] <=> [$failedAt[$keys[$b]] ?? -1, $b]);
            $next = null;
            foreach ($order as $k) {
                if (! isset($searched[$keys[$k]])) {
                    $next = $k;
                    break;
                }
            }
            if ($next === null) {
                return;
            }
            $searched[$keys[$next]] = true;

            $started = microtime(true);
            try {
                $input = InputBuilder::stored($snapshot)
                    ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input for the solver reproof");
                $output = $this->engine->reproveLong($input + ['claims' => [$claims[$next]]], $searchMs);
                $kept = $this->record($snapshot, $input, [$claims[$next]], [$owners[$next]], $output, long: true);
            } catch (Throwable $e) {
                $this->chargeFailure($snapshot, (int) round((microtime(true) - $started) * 1000), $keys[$next]);
                // One claim's trouble is reported and the run goes on; a second looks like more than a claim's.
                if (++$failures > 1) {
                    throw $e;
                }
                report($e);

                continue;
            }

            $current = self::current($seasonId);
            foreach ($current !== null && $current->id !== $snapshot->id ? $kept : [] as $settled) {
                $this->carry($snapshot, $current, $settled, self::UNDECIDED);
            }
        }
    }

    /**
     * The season's current snapshot, as it is now: a publish moves it at any time.
     *
     * @phpstan-impure
     */
    private static function current(int $seasonId): ?Snapshot
    {
        return CurrentSnapshot::where('season_id', $seasonId)->first()?->snapshot;
    }

    /**
     * The snapshot's claims that have `$at` on record (null: not searched yet; undecided: left to the long search),
     * in the engine's terms, and for each the row it is about and which of the row's claims it is.
     *
     * @return array{list<array{team: string, target: string, question: string, conditions?: list<array{game: string, results: list<string>}>}>, list<array{ClinchStatus|ClinchScenario, int|string}>}
     */
    private function claims(Snapshot $snapshot, ?string $at): array
    {
        $statuses = self::statusesAt($snapshot, $at)->orderBy('id')->get();
        $lists = self::listsAt($snapshot, $at);
        if ($statuses->isEmpty() && $lists->isEmpty()) {
            return [[], []];
        }
        $teamIds = InputBuilder::engineTeamIds($snapshot->season);
        $claims = [];
        $owners = [];
        foreach ($statuses as $status) {
            $claim = ['team' => $teamIds[$status->season_team_id], 'target' => $status->target];
            if ($status->by_solver && $status->reproof === $at && $status->status !== ClinchStatus::ALIVE) {
                $claims[] = $claim + ['question' => $status->status === 'clinched' ? 'clinched' : 'eliminated'];
                $owners[] = [$status, 'status'];
            }
            if ($status->destiny_by_solver && $status->destiny_reproof === $at) {
                $claims[] = $claim + ['question' => 'controls_destiny'];
                $owners[] = [$status, 'destiny'];
            }
        }
        foreach ($this->listClaims($lists, $teamIds, $at) as [$claim, $list, $way]) {
            $claims[] = $claim;
            $owners[] = [$list, $way];
        }

        return [$claims, $owners];
    }

    /**
     * Holds the engine's replies against the claims they answer (`replies`), and keeps what the search found: with
     * each claim's row (`keepStatus`, `keepWays`), in the snapshot's diagnostics, and for a contradiction as the
     * class says. With `$long` the replies are the long search's: a claim it left undecided is undecided for good,
     * and the counts are its own.
     *
     * @param  array<string, mixed>  $input
     * @param  list<array{team: string, target: string, question: string, conditions?: list<array{game: string, results: list<string>}>}>  $claims
     * @param  list<array{ClinchStatus|ClinchScenario, int|string}>  $owners
     * @param  array<string, mixed>  $output
     * @return list<array{row: ClinchStatus|ClinchScenario, which: int|string, outcome: string, completion: list<array{game: string, result: string}>|null, claim: array<string, mixed>}> Each claim that was searched, with its row as it was read when the claim was asked (`row`, `which`) and what the row has for it now, under its lock (`outcome`, and with a contradiction the completion): another run may have answered it meanwhile, and that is what stands. A row replaced since has nothing for the claim, and then only a completion against the claim is given.
     */
    private function record(Snapshot $snapshot, array $input, array $claims, array $owners, array $output, bool $long): array
    {
        // An answer holds for the input the search ran on, which the engine names, and for no other.
        if (($output['input_digest'] ?? null) !== $this->engine->inputDigest($input)) {
            throw new SnapshotException("The solver reproof of snapshot {$snapshot->id} answers another input than the snapshot's (the output names another input digest); nothing of it is used");
        }
        $results = self::replies($snapshot, $input, $claims, $output);
        // What a claim had on record when it was asked.
        $had = $long ? self::UNDECIDED : null;

        $counts = [self::CONFIRMED => 0, self::UNDECIDED => 0, self::CONTRADICTED => 0];
        /** @var array<string, array{row: ClinchStatus|ClinchScenario, claims: array<int|string, array{string, list<array{game: string, result: string}>|null, array<string, mixed>}>}> $answers */
        $answers = []; // per row: the row, and for each of its claims that was searched, the outcome, the completion and the claim
        $contradictions = []; // each contradicted claim with its completion
        foreach ($results as $k => $result) {
            [$row, $which] = $owners[$k];
            $answer = $result['answer'];
            if (isset($result['fault'])) {
                Log::error('The search of a solver claim found a completion the standings code does not accept', ['snapshot_id' => $snapshot->id]
                    + array_intersect_key($result, array_flip(['team', 'target', 'question', 'conditions', 'fault'])));
            }
            // Undecided because the run's time was up before the claim had its search: the next run searches it.
            if ($answer === self::UNDECIDED && ($result['searched'] ?? true) === false) {
                continue;
            }
            $counts[$answer]++;
            if ($answer === self::CONTRADICTED) {
                Log::error('A completion contradicts a claim that rests on the solver', ['snapshot_id' => $snapshot->id]
                    + array_intersect_key($result, array_flip(['team', 'target', 'question', 'conditions', 'results'])));
                $contradictions[] = $claims[$k] + ['results' => $result['results'], 'season_team_id' => $row->season_team_id];
            }
            $outcome = $long && $answer === self::UNDECIDED ? self::UNDECIDED_LONG : $answer;
            $answers[$row::class.':'.$row->id] ??= ['row' => $row, 'claims' => []];
            $answers[$row::class.':'.$row->id]['claims'][$which] = [$outcome, $answer === self::CONTRADICTED ? $result['results'] : null, $claims[$k]];
        }

        $kept = [];
        DB::transaction(function () use ($snapshot, $output, $answers, $counts, $contradictions, $had, $long, &$kept): void {
            // The snapshot first, as every writer of its rows takes it: the refresh after a long run replaces them.
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->firstOrFail();
            $kept = [];
            foreach ($answers as ['row' => $asked, 'claims' => $found]) {
                // As it is now, once for all of its claims: a row replaced since the claims were read has none.
                $row = $asked->newQuery()->whereKey($asked->id)->lockForUpdate()->first();
                if ($row instanceof ClinchStatus) {
                    self::keepStatus($row, $found, $had);
                } elseif ($row instanceof ClinchScenario) {
                    self::keepWays($row, $found, $had);
                }
            }
            // The engine contradicted itself: what it has written for the season so far is not handed to a later
            // run, in the transaction that records the contradiction, so the one is never there without the other.
            if ($counts[self::CONTRADICTED] > 0) {
                ScenarioOutputs::voidSeason($snapshot);
            }
            foreach ($contradictions as $contradiction) {
                ClinchContradiction::create([
                    'snapshot_id' => $snapshot->id,
                    'season_team_id' => $contradiction['season_team_id'],
                    'target' => $contradiction['target'],
                    'question' => $contradiction['question'],
                    'conditions' => $contradiction['conditions'] ?? null,
                    'results' => $contradiction['results'],
                ]);
                self::withdrawStatus($snapshot->id, $contradiction['season_team_id'], $contradiction['target'], $contradiction['question'], $contradiction['results']);
            }
            // What stands for each claim now, after every write above: a status may have been confirmed and then
            // withdrawn by a completion against a way of the team's list, in this one batch.
            foreach ($answers as ['row' => $asked, 'claims' => $found]) {
                $row = $asked->newQuery()->whereKey($asked->id)->first();
                foreach ($found as $which => [$outcome, $completion, $claim]) {
                    [$now, $against] = match (true) {
                        $row instanceof ClinchStatus => [$which === 'status' ? $row->reproof : $row->destiny_reproof, $row->contradiction[$which] ?? $completion],
                        $row instanceof ClinchScenario => [
                            ($row->kept_reproof ?? [])[(int) $which] ?? null,
                            collect($row->contradiction ?? [])->last(fn (array $on): bool => $on['way'] === (int) $which)['results'] ?? $completion,
                        ],
                        default => [$outcome === self::CONTRADICTED ? $outcome : null, $completion],
                    };
                    if ($now !== null) {
                        $kept[] = ['row' => $asked, 'which' => $which, 'outcome' => $now, 'completion' => $now === self::CONTRADICTED ? $against : null, 'claim' => $claim];
                    }
                }
            }
            // The search's counts, and under `long` the long search's, each of the claims it was asked.
            $reproof = $locked->diagnostics['reproof'] ?? [];
            $before = ($long ? $reproof['long'] ?? [] : $reproof) + ['claims' => 0, 'confirmed' => 0, 'undecided' => 0, 'contradicted' => 0, 'runtime_ms' => 0];
            $after = array_merge($before, [
                'claims' => $before['claims'] + array_sum($counts),
                'confirmed' => $before['confirmed'] + $counts[self::CONFIRMED],
                'undecided' => $before['undecided'] + $counts[self::UNDECIDED],
                'contradicted' => $before['contradicted'] + $counts[self::CONTRADICTED],
                'runtime_ms' => $before['runtime_ms'] + (int) ($output['runtime_ms'] ?? 0),
            ]);
            $locked->update(['diagnostics' => array_merge($locked->diagnostics ?? [], ['reproof' => array_merge($reproof, $long ? ['long' => $after] : $after, [
                // The first contradicted claims, each with the completion that breaks it, for whoever reads the
                // diagnostics; `contradicted` counts them all, and each has its row (`ClinchContradiction`).
                'contradictions' => array_slice([...($reproof['contradictions'] ?? []), ...array_map(fn (array $c): array => Arr::except($c, 'season_team_id'), $contradictions)], 0, self::KEPT_CONTRADICTIONS),
            ])])]);
        });
        $snapshot->refresh();

        return $kept;
    }

    /**
     * Keeps outcomes for a status's claims (`status`, `destiny`), each with the completion a contradiction comes
     * with. An outcome is kept only for a claim that still has on record what it had when it was asked (`$had`):
     * one answered since keeps its answer. But a contradiction is kept whatever the claim has: it comes with the
     * completion that breaks the claim, so a confirmation of the claim doesn't stand beside it.
     *
     * @param  array<int|string, array{0: string, 1: list<array{game: string, result: string}>|null, 2?: array<string, mixed>}>  $found
     */
    private static function keepStatus(ClinchStatus $row, array $found, ?string $had): void
    {
        $contradiction = $row->contradiction ?? [];
        foreach ($found as $which => $answer) {
            [$outcome, $completion] = $answer;
            $column = $which === 'status' ? 'reproof' : 'destiny_reproof';
            if ($outcome !== self::CONTRADICTED && $row->{$column} !== $had) {
                continue;
            }
            $row->{$column} = $outcome;
            $contradiction += $completion === null ? [] : [(string) $which => $completion];
        }
        $row->contradiction = $contradiction === [] ? null : $contradiction;
        $row->save();
    }

    /**
     * Keeps outcomes for a list's kept ways, by their place among them, under the rule of `keepStatus`, and with them
     * the list's own outcome.
     *
     * @param  array<int|string, array{0: string, 1: list<array{game: string, result: string}>|null, 2?: array<string, mixed>}>  $found
     */
    private static function keepWays(ClinchScenario $row, array $found, ?string $had): void
    {
        // An outcome for each way the list has to prove, in their order. A row with fewer on record has none for the
        // rest, so the list isn't taken as proved before every one of its ways is.
        $outcomes = array_replace(array_fill(0, count($row->solver_kept ?? []), null), $row->kept_reproof ?? []);
        $contradiction = $row->contradiction ?? [];
        foreach ($found as $way => $answer) {
            [$outcome, $completion] = $answer;
            $way = (int) $way;
            if (! array_key_exists($way, $outcomes) || ($outcome !== self::CONTRADICTED && $outcomes[$way] !== $had)) {
                continue;
            }
            $outcomes[$way] = $outcome;
            if ($completion !== null) {
                $contradiction[] = ['way' => $way, 'results' => $completion];
            }
        }
        $row->kept_reproof = $outcomes;
        $row->contradiction = $contradiction === [] ? null : $contradiction;
        // The list's own outcome once each kept way has one: the worst of them.
        $row->reproof = in_array(null, $outcomes, true) ? null : collect($outcomes)->sortByDesc(fn (string $outcome): int => self::RANK[$outcome])->first();
        $row->save();
    }

    /**
     * Gives what stands for a claim of `$from` (`record`) to the same claim in `$to`: a snapshot that became current
     * while the claim was searched. If it is a copy, with the same standings (for a status) or the same scenarios
     * (for a way of a list), it has the claim on the same results, undecided as it was copied. Without this the copy
     * would have the claim searched again, and with a copy during every search the long search would get nowhere.
     *
     * A completion against the claim is the copy's too, with a row of its own there, whether or not the copy has the
     * claim's row or the same lists: a list it stands against shows nothing (`LeagueOdds::scenarios`), and neither
     * does the status (`withdrawStatus`).
     *
     * @param  array{row: ClinchStatus|ClinchScenario, which: int|string, outcome: string, completion: list<array{game: string, result: string}>|null, claim: array<string, mixed>}  $kept
     * @param  string|null  $had  What the claim had when it was asked, which is what the copy has for it.
     */
    private function carry(Snapshot $from, Snapshot $to, array $kept, ?string $had): void
    {
        DB::transaction(function () use ($from, $to, $kept, $had): void {
            ['row' => $asked, 'which' => $which, 'outcome' => $outcome, 'completion' => $completion, 'claim' => $claim] = $kept;
            // The snapshot first, as every writer of its rows takes it.
            $locked = Snapshot::whereKey($to->id)->lockForUpdate()->first();
            if ($locked === null) {
                return;
            }
            $sameStandings = $from->standings_sha256 !== null && $from->standings_sha256 === $locked->standings_sha256;
            $sameScenarios = $from->scenarios_sha256 !== null && $from->scenarios_sha256 === $locked->scenarios_sha256;
            // A completion is of the season as both snapshots have it, whatever lists the copy has: it is on record
            // there, and stands against the team's status there.
            if ($outcome === self::CONTRADICTED && $completion !== null && ($sameStandings || $sameScenarios)) {
                ClinchContradiction::create([
                    'snapshot_id' => $locked->id,
                    'season_team_id' => $asked->season_team_id,
                    'target' => $asked->target,
                    'question' => $claim['question'],
                    'conditions' => $claim['conditions'] ?? null,
                    'results' => $completion,
                ]);
                self::withdrawStatus($locked->id, $asked->season_team_id, $asked->target, $claim['question'], $completion);
            }
            if ($asked instanceof ClinchStatus) {
                $twin = ! $sameStandings ? null
                    : ClinchStatus::where(['snapshot_id' => $locked->id, 'season_team_id' => $asked->season_team_id, 'target' => $asked->target])->lockForUpdate()->first();
                // The same claim: the status that was claimed, or that the team controls its destiny, on the solver's word.
                $same = $twin !== null && $twin->status === $asked->status
                    && ($which === 'status' ? $twin->by_solver : $twin->destiny_by_solver && $twin->controls_destiny === $asked->controls_destiny);
                if ($twin !== null && $same) {
                    self::keepStatus($twin, [$which => [$outcome, $completion]], $had);
                }

                return;
            }
            $twin = ! $sameScenarios ? null
                : ClinchScenario::where(['snapshot_id' => $locked->id, 'season_team_id' => $asked->season_team_id, 'target' => $asked->target, 'outcome' => $asked->outcome, 'by_solver' => true])->lockForUpdate()->first();
            // The same claim: the kept way with the same conditions, at the same place.
            $way = ($asked->solver_kept ?? [])[(int) $which] ?? null;
            $twinWay = ($twin->solver_kept ?? [])[(int) $which] ?? null;
            if ($twin !== null && $way !== null && $twinWay !== null && ClinchScenario::wayKey($way) === ClinchScenario::wayKey($twinWay)) {
                self::keepWays($twin, [$which => [$outcome, $completion]], $had);
            }
        });
    }

    /**
     * Holds a completion against a clinch or an elimination, of a way of a list or of the status itself, against the
     * team's status in the snapshot: in it the team reaches what it is said to be out of, or misses what it is said
     * to have clinched, so the status doesn't stand, whatever proved it (`ClinchStatus::shownStatus`).
     *
     * @param  list<array{game: string, result: string}>  $completion
     */
    private static function withdrawStatus(string $snapshotId, int $seasonTeamId, string $target, string $question, array $completion): void
    {
        if (! in_array($question, ['clinched', 'eliminated'], true)) {
            return;
        }
        $status = ClinchStatus::where(['snapshot_id' => $snapshotId, 'season_team_id' => $seasonTeamId, 'target' => $target, 'status' => $question])->lockForUpdate()->first();
        if ($status !== null && $status->reproof !== self::CONTRADICTED) {
            self::keepStatus($status, ['status' => [self::CONTRADICTED, $completion]], null);
        }
    }

    /**
     * Holds every completion on record for the snapshot (`ClinchContradiction`) against its statuses, as
     * `withdrawStatus` does for one when it is found. For whoever writes a snapshot's statuses, or copies completions
     * to it, apart from a search: a completion can be on record before the status it stands against is written
     * (carried to a snapshot whose clinch job had not run), and a copy takes its statuses and its completions from
     * snapshots that need not be the same one.
     */
    public static function withdrawDisprovedStatuses(string $snapshotId): void
    {
        $recorded = ClinchContradiction::where('snapshot_id', $snapshotId)->whereIn('question', ['clinched', 'eliminated'])->orderBy('id')->get();
        foreach ($recorded as $against) {
            self::withdrawStatus($snapshotId, $against->season_team_id, $against->target, $against->question, $against->results);
        }
    }

    /**
     * Counts a search of the long search that failed, with the time it took, in the snapshot's diagnostics, and keeps
     * which claims failed, the last to fail last (`failedKey`): the next runs take them after the claims that have
     * not failed, the one that failed longest ago first.
     */
    private function chargeFailure(Snapshot $snapshot, int $ms, string $claim): void
    {
        Cache::put(self::failedKey($snapshot), [...array_values(array_diff(Cache::get(self::failedKey($snapshot), []), [$claim])), $claim], now()->addDays(14));
        DB::transaction(function () use ($snapshot, $ms): void {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked === null) {
                return;
            }
            $reproof = $locked->diagnostics['reproof'] ?? [];
            $long = ($reproof['long'] ?? []) + ['claims' => 0, 'confirmed' => 0, 'undecided' => 0, 'contradicted' => 0, 'runtime_ms' => 0];
            $long = array_merge($long, [
                'runtime_ms' => $long['runtime_ms'] + $ms,
                'failed' => ($long['failed'] ?? 0) + 1,
            ]);
            $locked->update(['diagnostics' => array_merge($locked->diagnostics ?? [], ['reproof' => array_merge($reproof, ['long' => $long])])]);
        });
    }

    /**
     * Where the claims whose long search failed are kept, in the order they failed: for the season and the results
     * the claims are on, so for a snapshot and its copies alike.
     */
    private static function failedKey(Snapshot $snapshot): string
    {
        return "reproof-long-failed:{$snapshot->season_id}:".($snapshot->scenarios_sha256 ?? $snapshot->id);
    }

    /**
     * The engine's replies, held against the claims they answer: as many as the claims, in their order, each naming
     * its claim's team, target, question and conditions, and each with an answer that is one:
     *
     * - a claim that had no time for its search, or whose search found a completion the standings code doesn't
     *   accept (`fault`), is undecided and nothing else;
     * - a contradiction comes with its completion, and no other answer comes with one: one result for each game of
     *   the input that is still to play, and for no other (none when the season is over), inside the claim's
     *   conditions, and with the team winning each of its games where the claim is that it controls its destiny.
     *
     * Anything else and none of the replies is used: which claim an answer is for, or what it says, would be a
     * guess, and a confirmation taken for the wrong claim puts it on a page.
     *
     * @param  array<string, mixed>  $input
     * @param  list<array{team: string, target: string, question: string, conditions?: list<array{game: string, results: list<string>}>}>  $claims
     * @param  array<string, mixed>  $output
     * @return list<array<string, mixed>>
     */
    private static function replies(Snapshot $snapshot, array $input, array $claims, array $output): array
    {
        $results = $output['results'] ?? null;
        if (! is_array($results) || ! array_is_list($results) || count($results) !== count($claims)) {
            throw new SnapshotException("The solver reproof of snapshot {$snapshot->id} came back with ".(is_array($results) ? count($results) : 'no').' replies to '.count($claims).' claims');
        }
        // A claim's conditions as a comparable value: the order of games and of a game's results says nothing.
        $conditions = function (mixed $conditions): ?array {
            $byGame = [];
            foreach (is_array($conditions) ? $conditions : [] as $condition) {
                if (! is_array($condition) || ! is_string($condition['game'] ?? null) || ! is_array($condition['results'] ?? null) || isset($byGame[$condition['game']])) {
                    return null;
                }
                $byGame[$condition['game']] = array_values($condition['results']);
                sort($byGame[$condition['game']]);
            }
            ksort($byGame);

            return $byGame;
        };
        $toPlay = array_column(array_filter($input['games'], fn (array $game): bool => $game['status'] === 'scheduled' && ($game['season_type'] ?? 'regular') === 'regular'), null, 'id');
        ksort($toPlay);
        // Whether `$completion` gives each game still to play one result, those of the claim's games inside the
        // claim's conditions, and with `$winsOut` a win to that team in each of its games.
        $completes = function (mixed $completion, array $within, ?string $winsOut) use ($toPlay): bool {
            $byGame = [];
            foreach (is_array($completion) ? $completion : [null] as $game) {
                if (! is_array($game) || ! is_string($game['game'] ?? null) || isset($byGame[$game['game']]) || ! in_array($game['result'] ?? null, ['home', 'away', 'tie'], true)) {
                    return false;
                }
                $byGame[$game['game']] = $game['result'];
            }
            ksort($byGame);
            if (array_keys($byGame) !== array_keys($toPlay)) {
                return false;
            }
            foreach ($within as $game => $results) {
                if (! in_array($byGame[$game] ?? null, $results, true)) {
                    return false;
                }
            }
            foreach ($winsOut === null ? [] : $toPlay as $id => $game) {
                if (in_array($winsOut, [$game['home'], $game['away']], true) && $byGame[$id] !== ($game['home'] === $winsOut ? 'home' : 'away')) {
                    return false;
                }
            }

            return true;
        };
        foreach ($claims as $k => $claim) {
            $result = $results[$k];
            $answers = is_array($result)
                && ($result['team'] ?? null) === $claim['team']
                && ($result['target'] ?? null) === $claim['target']
                && ($result['question'] ?? null) === $claim['question']
                && $conditions($result['conditions'] ?? []) === $conditions($claim['conditions'] ?? [])
                && in_array($result['answer'] ?? null, [self::CONFIRMED, self::UNDECIDED, self::CONTRADICTED], true)
                && is_bool($result['searched'] ?? null)
                && ($result['answer'] === self::UNDECIDED || ($result['searched'] && ! array_key_exists('fault', $result)))
                && ($result['answer'] === self::CONTRADICTED
                    ? $completes($result['results'] ?? null, $conditions($claim['conditions'] ?? []) ?? [], $claim['question'] === 'controls_destiny' ? $claim['team'] : null)
                    : ! array_key_exists('results', $result));
            if (! $answers) {
                throw new SnapshotException("The solver reproof of snapshot {$snapshot->id} came back with a reply that doesn't answer its claim ({$claim['team']} {$claim['target']} {$claim['question']})");
            }
        }

        return $results;
    }

    /**
     * The statuses with a claim that rests on the solver and has `$at` on record: null for one that hasn't been
     * searched again, undecided for one left to the long search.
     *
     * @return Builder<ClinchStatus>
     */
    private static function statusesAt(Snapshot $snapshot, ?string $at): Builder
    {
        // `where` with null asks for a column that is null.
        return ClinchStatus::where('snapshot_id', $snapshot->id)->where(fn (Builder $claims) => $claims
            ->where(fn (Builder $status) => $status->where('by_solver', true)->where('reproof', $at)->where('status', '!=', ClinchStatus::ALIVE))
            ->orWhere(fn (Builder $destiny) => $destiny->where('destiny_by_solver', true)->where('destiny_reproof', $at)));
    }

    /**
     * The lists that rest on the solver with a kept way that has `$at` on record: null for a way that hasn't been
     * searched again, undecided for one left to the long search. With them a list that has `$at` for its own outcome
     * and names no kept way (`settleUnprovable`).
     *
     * A list's own outcome is null while a way of it hasn't been searched, and the long search leaves the list to the
     * search until then. It is the worst of its ways' after that, so a list with a contradicted way can still have
     * one left to the long search.
     *
     * In the order the lists were written, which is put here and not asked of the database: a row holds its kept
     * ways, hundreds of them in a large list, and MySQL fails a query that has it sort a row larger than its sort
     * buffer ("Out of sort memory", 256 KB as installed).
     *
     * @return Collection<int, ClinchScenario>
     */
    private static function listsAt(Snapshot $snapshot, ?string $at): Collection
    {
        $lists = ClinchScenario::where(['snapshot_id' => $snapshot->id, 'by_solver' => true]);
        if ($at === null) {
            return $lists->whereNull('reproof')->get()->sortBy('id')->values();
        }

        return $lists->whereIn('reproof', [$at, self::CONTRADICTED])->get()->sortBy('id')
            ->filter(fn (ClinchScenario $list): bool => in_array($at, $list->kept_reproof ?? [], true) || ($list->reproof === $at && ($list->solver_kept ?? []) === []))
            ->values();
    }

    /**
     * A list that rests on the solver and names no way to prove again can't be proved by a search: it stays pending,
     * and has the outcome of a search that didn't settle it.
     */
    private static function settleUnprovable(Snapshot $snapshot, ?string $at): void
    {
        foreach (self::listsAt($snapshot, $at) as $list) {
            if (($list->solver_kept ?? []) === []) {
                $list->update(['reproof' => $at === null ? self::UNDECIDED : self::UNDECIDED_LONG]);
            }
        }
    }

    /**
     * Each kept way of each list that has `$at` on record, as a claim in the engine's terms, with the list it
     * belongs to and its place among the list's kept ways.
     *
     * @param  Collection<int, ClinchScenario>  $lists
     * @param  array<int, string>  $teamIds
     * @return list<array{0: array{team: string, target: string, question: string, conditions: list<array{game: string, results: list<string>}>}, 1: ClinchScenario, 2: int}>
     */
    private function listClaims(Collection $lists, array $teamIds, ?string $at): array
    {
        // Read once a list: each read of a list's ways or outcomes decodes all of them.
        $kept = $lists->mapWithKeys(fn (ClinchScenario $list): array => [$list->id => $list->solver_kept ?? []])->all();
        $gameIds = [];
        foreach ($kept as $ways) {
            foreach ($ways as $way) {
                array_push($gameIds, ...array_column($way, 'game_id'));
            }
        }
        $scGameId = Game::whereIn('id', array_unique($gameIds))->pluck('sc_game_id', 'id');
        $claims = [];
        foreach ($lists as $list) {
            $outcomes = $list->kept_reproof ?? [];
            foreach ($kept[$list->id] as $k => $way) {
                if (($outcomes[$k] ?? null) !== $at) {
                    continue;
                }
                $claims[] = [[
                    'team' => $teamIds[$list->season_team_id],
                    'target' => $list->target,
                    // A way to clinch claims that inside it no completion leaves the team out, and the other way round.
                    'question' => $list->outcome === ClinchScenario::CLINCH ? 'clinched' : 'eliminated',
                    'conditions' => array_map(fn (array $c): array => ['game' => "sc-{$scGameId[$c['game_id']]}", 'results' => $c['results']], $way),
                ], $list, $k];
            }
        }

        return $claims;
    }

    /**
     * Whether the long search has a claim of the snapshot's to search, and may search it now:
     *
     * - a claim is undecided, with the long search still to come;
     * - no long scenarios run of the season is queued or running, and the snapshot's lists aren't about to be
     *   computed again from one that finished (`ScenarioRunner::behind`): that run shares the worker and goes first,
     *   and the lists that come of it replace these, with ways of their own to prove;
     * - the claims on these results have the time left for one more search (`total_ms`): no search starts without
     *   it. (One that fails late, past its own limit, can run a little over.)
     */
    private static function longWanted(Snapshot $snapshot): bool
    {
        if (! config()->boolean('snapshots.reproof.long.enabled')) {
            return false;
        }
        if (self::statusesAt($snapshot, self::UNDECIDED)->doesntExist() && self::listsAt($snapshot, self::UNDECIDED)->isEmpty()) {
            return false;
        }
        $longRun = Snapshot::where('season_id', $snapshot->season_id)
            ->whereIn('long_scenarios_status', [Snapshot::LONG_SCENARIOS_PENDING, Snapshot::LONG_SCENARIOS_RUNNING])
            ->exists();
        if ($longRun || app(ScenarioRunner::class)->behind($snapshot)) {
            return false;
        }

        return self::longSpent($snapshot) + config()->integer('snapshots.reproof.long.search_ms') <= config()->integer('snapshots.reproof.long.total_ms');
    }

    /**
     * The time the long search has had, in ms, for the claims on the snapshot's results: with the snapshot itself and
     * with the season's others that have the same scenarios, which are its copies and what it was copied from.
     */
    private static function longSpent(Snapshot $snapshot): int
    {
        $same = Snapshot::where('season_id', $snapshot->season_id);
        $same = $snapshot->scenarios_sha256 === null ? $same->whereKey($snapshot->id) : $same->where('scenarios_sha256', $snapshot->scenarios_sha256);

        return (int) $same->get(['id', 'diagnostics'])->sum(fn (Snapshot $with): int => (int) ($with->diagnostics['reproof']['long']['runtime_ms'] ?? 0));
    }
}
