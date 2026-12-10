<?php

namespace App\Services\Snapshots;

use App\Jobs\ReproveSolverClaims;
use App\Models\ClinchContradiction;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\Game;
use App\Models\Snapshot;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Arr;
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
 */
class SolverReproof
{
    public const CONFIRMED = 'confirmed';

    public const UNDECIDED = 'undecided';

    public const CONTRADICTED = 'contradicted';

    /** How many contradicted claims a snapshot's diagnostics hold with their completions; each has its own row. */
    private const KEPT_CONTRADICTIONS = 20;

    /** The worse an outcome, the higher: a list takes the worst of its kept ways'. */
    private const RANK = [self::CONFIRMED => 0, self::UNDECIDED => 1, self::CONTRADICTED => 2];

    public function __construct(private readonly EngineCli $engine) {}

    /** Queues the job if some claim of the snapshot rests on the solver and hasn't been searched again. */
    public static function queueIfNeeded(Snapshot $snapshot): void
    {
        if (self::pendingStatuses($snapshot)->doesntExist() && self::pendingLists($snapshot)->doesntExist()) {
            return;
        }
        try {
            ReproveSolverClaims::dispatch($snapshot->id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /** Searches the snapshot's solver claims not yet searched again, as far as one run's time goes. */
    public function run(Snapshot $snapshot): void
    {
        $statuses = self::pendingStatuses($snapshot)->orderBy('id')->get();
        $lists = self::pendingLists($snapshot)->orderBy('id')->get();
        // A list that rests on the solver and names no way to prove again can't be proved: it stays pending.
        foreach ($lists->filter(fn (ClinchScenario $list): bool => ($list->solver_kept ?? []) === []) as $unprovable) {
            $unprovable->update(['reproof' => self::UNDECIDED]);
        }
        $lists = $lists->reject(fn (ClinchScenario $list): bool => ($list->solver_kept ?? []) === []);
        if ($statuses->isEmpty() && $lists->isEmpty()) {
            return;
        }
        $teamIds = InputBuilder::engineTeamIds($snapshot->season);
        $claims = [];
        $owners = []; // per claim: the row it is about, and which of the row's claims it is
        foreach ($statuses as $status) {
            $claim = ['team' => $teamIds[$status->season_team_id], 'target' => $status->target];
            if ($status->by_solver && $status->reproof === null && $status->status !== ClinchStatus::ALIVE) {
                $claims[] = $claim + ['question' => $status->status === 'clinched' ? 'clinched' : 'eliminated'];
                $owners[] = [$status, 'status'];
            }
            if ($status->destiny_by_solver && $status->destiny_reproof === null) {
                $claims[] = $claim + ['question' => 'controls_destiny'];
                $owners[] = [$status, 'destiny'];
            }
        }
        foreach ($this->listClaims($lists, $teamIds) as [$claim, $list, $way]) {
            $claims[] = $claim;
            $owners[] = [$list, $way];
        }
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
        // An answer holds for the input the search ran on, which the engine names, and for no other.
        if (($output['input_digest'] ?? null) !== $this->engine->inputDigest($input)) {
            throw new SnapshotException("The solver reproof of snapshot {$snapshot->id} answers another input than the snapshot's (the output names another input digest); nothing of it is used");
        }
        $results = self::replies($snapshot, $input, $claims, $output);

        $counts = [self::CONFIRMED => 0, self::UNDECIDED => 0, self::CONTRADICTED => 0];
        /** @var array<string, array{row: ClinchStatus|ClinchScenario, claims: array<int|string, array{string, list<array{game: string, result: string}>|null}>}> $answers */
        $answers = []; // per row: the row, and for each of its claims that was searched, the answer and the completion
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
            $answers[$row::class.':'.$row->id] ??= ['row' => $row, 'claims' => []];
            $answers[$row::class.':'.$row->id]['claims'][$which] = [$answer, $answer === self::CONTRADICTED ? $result['results'] : null];
        }

        DB::transaction(function () use ($snapshot, $output, $answers, $counts, $contradictions): void {
            // The snapshot first, as every writer of its rows takes it: the refresh after a long run replaces them.
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->firstOrFail();
            foreach ($answers as ['row' => $row, 'claims' => $found]) {
                // As it is now, once for all of its claims: a row replaced since the claims were read has none.
                $row = $row->newQuery()->whereKey($row->id)->lockForUpdate()->first();
                if ($row instanceof ClinchStatus) {
                    $contradiction = $row->contradiction ?? [];
                    foreach ($found as $which => [$answer, $completion]) {
                        $row->{$which === 'status' ? 'reproof' : 'destiny_reproof'} = $answer;
                        $contradiction += $completion === null ? [] : [(string) $which => $completion];
                    }
                    $row->contradiction = $contradiction === [] ? null : $contradiction;
                    $row->save();
                } elseif ($row instanceof ClinchScenario) {
                    // An outcome for each way the list has to prove, in their order. A row with fewer on record has
                    // none for the rest, so the list isn't taken as proved before every one of its ways is.
                    $outcomes = array_replace(array_fill(0, count($row->solver_kept ?? []), null), $row->kept_reproof ?? []);
                    $contradiction = $row->contradiction ?? [];
                    foreach ($found as $way => [$answer, $completion]) {
                        $outcomes[(int) $way] = $answer;
                        if ($completion !== null) {
                            $contradiction[] = ['way' => (int) $way, 'results' => $completion];
                        }
                    }
                    $outcomes = array_values($outcomes);
                    $row->kept_reproof = $outcomes;
                    $row->contradiction = $contradiction === [] ? null : $contradiction;
                    // The list's own outcome once each kept way has one: the worst of them.
                    $row->reproof = in_array(null, $outcomes, true) ? null : collect($outcomes)->sortByDesc(fn (string $outcome): int => self::RANK[$outcome])->first();
                    $row->save();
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
            }
            $before = $locked->diagnostics['reproof'] ?? ['claims' => 0, 'confirmed' => 0, 'undecided' => 0, 'contradicted' => 0, 'runtime_ms' => 0];
            $locked->update(['diagnostics' => array_merge($locked->diagnostics ?? [], ['reproof' => [
                'claims' => $before['claims'] + array_sum($counts),
                'confirmed' => $before['confirmed'] + $counts[self::CONFIRMED],
                'undecided' => $before['undecided'] + $counts[self::UNDECIDED],
                'contradicted' => $before['contradicted'] + $counts[self::CONTRADICTED],
                'runtime_ms' => $before['runtime_ms'] + (int) ($output['runtime_ms'] ?? 0),
                // The first contradicted claims, each with the completion that breaks it, for whoever reads the
                // diagnostics; `contradicted` counts them all, and each has its row (`ClinchContradiction`).
                'contradictions' => array_slice([...($before['contradictions'] ?? []), ...array_map(fn (array $c): array => Arr::except($c, 'season_team_id'), $contradictions)], 0, self::KEPT_CONTRADICTIONS),
            ]])]);
        });
        $snapshot->refresh();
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
     * The statuses with a claim that rests on the solver and hasn't been searched again.
     *
     * @return Builder<ClinchStatus>
     */
    private static function pendingStatuses(Snapshot $snapshot): Builder
    {
        return ClinchStatus::where('snapshot_id', $snapshot->id)->where(fn (Builder $claims) => $claims
            ->where(fn (Builder $status) => $status->where('by_solver', true)->whereNull('reproof')->where('status', '!=', ClinchStatus::ALIVE))
            ->orWhere(fn (Builder $destiny) => $destiny->where('destiny_by_solver', true)->whereNull('destiny_reproof')));
    }

    /**
     * The lists with a kept way that rests on the solver and hasn't been searched again.
     *
     * @return Builder<ClinchScenario>
     */
    private static function pendingLists(Snapshot $snapshot): Builder
    {
        return ClinchScenario::where(['snapshot_id' => $snapshot->id, 'by_solver' => true])->whereNull('reproof');
    }

    /**
     * Each kept way of each list that hasn't been searched, as a claim in the engine's terms, with the list it
     * belongs to and its place among the list's kept ways.
     *
     * @param  Collection<int, ClinchScenario>  $lists
     * @param  array<int, string>  $teamIds
     * @return list<array{0: array{team: string, target: string, question: string, conditions: list<array{game: string, results: list<string>}>}, 1: ClinchScenario, 2: int}>
     */
    private function listClaims(Collection $lists, array $teamIds): array
    {
        $gameIds = [];
        foreach ($lists as $list) {
            foreach ($list->solver_kept ?? [] as $way) {
                array_push($gameIds, ...array_column($way, 'game_id'));
            }
        }
        $scGameId = Game::whereIn('id', array_unique($gameIds))->pluck('sc_game_id', 'id');
        $claims = [];
        foreach ($lists as $list) {
            foreach ($list->solver_kept ?? [] as $k => $way) {
                if (($list->kept_reproof[$k] ?? null) !== null) {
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
}
