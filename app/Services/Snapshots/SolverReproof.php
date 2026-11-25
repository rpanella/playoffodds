<?php

namespace App\Services\Snapshots;

use App\Jobs\ReproveSolverClaims;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\Game;
use App\Models\Snapshot;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * The eliminations and clinches the integer program proved rather than the exact search (D73, D78), searched again
 * by the exact search alone with more time, as the owner asked when he approved the solver (2026-11-24): each status
 * that rests on it, and each way of a list that does. What it finds is kept on the row (`reproof`): confirmed,
 * undecided, or contradicted, when it finds a completion that breaks the claim (the team reaching a target it was
 * said to be out of, or missing one it was said to have clinched), which is also logged as an error. A copied row
 * keeps its outcome, so each claim is searched once; statuses and lists stay as they are.
 *
 * Queued after a snapshot's clinch statuses (so a failed scenarios job doesn't keep them from it) and after its
 * scenarios, and by `snapshot:clinch` for the current snapshots, should a dispatch be lost.
 */
class SolverReproof
{
    public function __construct(private readonly EngineCli $engine) {}

    /** Queues the job if some row of the snapshot rests on the solver and hasn't been searched again. */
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

    /** Searches the snapshot's solver claims not yet searched again. */
    public function run(Snapshot $snapshot): void
    {
        $statuses = self::pendingStatuses($snapshot)->orderBy('id')->get();
        $lists = self::pendingLists($snapshot)->orderBy('id')->get();
        // A list with no ways claims nothing (it shares the solver's searches with a stronger list).
        foreach ($lists->filter(fn (ClinchScenario $list): bool => $list->alternatives === []) as $empty) {
            $empty->update(['reproof' => 'confirmed']);
        }
        $lists = $lists->reject(fn (ClinchScenario $list): bool => $list->alternatives === []);
        if ($statuses->isEmpty() && $lists->isEmpty()) {
            return;
        }
        $teamIds = InputBuilder::engineTeamIds($snapshot->season);
        $claims = [];
        $owners = []; // per claim, the row it is about
        foreach ($statuses as $status) {
            $claims[] = ['team' => $teamIds[$status->season_team_id], 'target' => $status->target, 'question' => self::question($status->status === 'clinched')];
            $owners[] = $status;
        }
        foreach ($this->listClaims($lists, $teamIds) as [$claim, $list]) {
            $claims[] = $claim;
            $owners[] = $list;
        }

        $input = InputBuilder::stored($snapshot)
            ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input for the solver reproof");
        $output = $this->engine->reprove($input + [
            'claims' => $claims,
            'search_time_limit_ms' => config()->integer('snapshots.reproof.search_ms'),
            'total_time_limit_ms' => config()->integer('snapshots.reproof.total_ms'),
        ]);

        // Each row's outcome: a list takes the worst of its ways' (contradicted, then undecided).
        $rank = ['confirmed' => 0, 'undecided' => 1, 'contradicted' => 2];
        $outcomes = [];
        $counts = ['confirmed' => 0, 'undecided' => 0, 'contradicted' => 0];
        foreach ($output['results'] as $k => $result) {
            $row = $owners[$k];
            $key = $row::class.':'.$row->id;
            $answer = $result['answer'];
            $counts[$answer]++;
            if ($answer === 'contradicted') {
                Log::error('A completion contradicts a claim the integer program proved', ['snapshot_id' => $snapshot->id]
                    + array_intersect_key($result, array_flip(['team', 'target', 'question', 'conditions', 'results'])));
            }
            if (! isset($outcomes[$key]) || $rank[$answer] > $rank[$outcomes[$key][1]]) {
                $outcomes[$key] = [$row, $answer];
            }
        }

        DB::transaction(function () use ($snapshot, $outcomes, $counts, $output): void {
            foreach ($outcomes as [$row, $answer]) {
                $row->update(['reproof' => $answer]);
            }
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->firstOrFail();
            $before = $locked->diagnostics['reproof'] ?? ['claims' => 0, 'confirmed' => 0, 'undecided' => 0, 'contradicted' => 0, 'runtime_ms' => 0];
            $locked->update(['diagnostics' => array_merge($locked->diagnostics ?? [], ['reproof' => [
                'claims' => $before['claims'] + array_sum($counts),
                'confirmed' => $before['confirmed'] + $counts['confirmed'],
                'undecided' => $before['undecided'] + $counts['undecided'],
                'contradicted' => $before['contradicted'] + $counts['contradicted'],
                'runtime_ms' => $before['runtime_ms'] + $output['runtime_ms'],
            ]])]);
        });
        $snapshot->refresh();
    }

    /** @return Builder<ClinchStatus> */
    private static function pendingStatuses(Snapshot $snapshot): Builder
    {
        return ClinchStatus::where(['snapshot_id' => $snapshot->id, 'by_solver' => true])->whereNull('reproof');
    }

    /** @return Builder<ClinchScenario> */
    private static function pendingLists(Snapshot $snapshot): Builder
    {
        return ClinchScenario::where(['snapshot_id' => $snapshot->id, 'by_solver' => true])->whereNull('reproof');
    }

    /** The engine's question for a claim: is there a completion that breaks it? */
    private static function question(bool $clinch): string
    {
        return $clinch ? 'clinched' : 'eliminated';
    }

    /**
     * Each way of each list as a claim, in the engine's terms, with the list it belongs to.
     *
     * @param  Collection<int, ClinchScenario>  $lists
     * @param  array<int, string>  $teamIds
     * @return list<array{0: array{team: string, target: string, question: string, conditions: list<array{game: string, results: list<string>}>}, 1: ClinchScenario}>
     */
    private function listClaims(Collection $lists, array $teamIds): array
    {
        $gameIds = [];
        foreach ($lists as $list) {
            foreach ($list->alternatives as $way) {
                array_push($gameIds, ...array_column($way, 'game_id'));
            }
        }
        $scGameId = Game::whereIn('id', array_unique($gameIds))->pluck('sc_game_id', 'id');
        $claims = [];
        foreach ($lists as $list) {
            foreach ($list->alternatives as $way) {
                $claims[] = [[
                    'team' => $teamIds[$list->season_team_id],
                    'target' => $list->target,
                    'question' => self::question($list->outcome === ClinchScenario::CLINCH),
                    'conditions' => array_map(fn (array $c): array => ['game' => "sc-{$scGameId[$c['game_id']]}", 'results' => $c['results']], $way),
                ], $list];
            }
        }

        return $claims;
    }
}
