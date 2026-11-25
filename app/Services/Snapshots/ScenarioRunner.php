<?php

namespace App\Services\Snapshots;

use App\Jobs\ComputeScenarios;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\Snapshot;
use Closure;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Str;
use Throwable;

/**
 * A published snapshot's clinching scenarios (features/14 §5), written after its clinch statuses (02 §3 step 9):
 * copied from a snapshot with the same results, schedule and weeks when one has them, skipped once a newer
 * snapshot with other ones is out, else computed by the standings tool from the stored input and the statuses
 * (targets already settled get none). Like the statuses (ClinchRunner), every outcome is set under a row lock and
 * only from `pending`, so a late or repeated job can't undo another's result.
 */
class ScenarioRunner
{
    public function __construct(private readonly EngineCli $engine) {}

    /**
     * Queues the scenarios job for a snapshot whose clinch statuses are settled and whose scenarios are pending. If
     * the queue is down, `snapshot:clinch` queues it on its next pass.
     */
    public static function queueIfReady(Snapshot $snapshot): void
    {
        if ($snapshot->scenarios_status !== Snapshot::SCENARIOS_PENDING || ! in_array($snapshot->clinch_status, [Snapshot::CLINCH_DONE, Snapshot::CLINCH_SKIPPED], true)) {
            return;
        }
        try {
            ComputeScenarios::dispatch($snapshot->id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /**
     * Settles a pending snapshot's scenarios. A failed one is tried again (its job was retried, `queue:retry`); one
     * still waiting for its clinch statuses is left pending (the clinch job queues it); any other does nothing.
     */
    public function run(Snapshot $snapshot): void
    {
        Snapshot::whereKey($snapshot->id)->where('scenarios_status', Snapshot::SCENARIOS_FAILED)->update(['scenarios_status' => Snapshot::SCENARIOS_PENDING]);
        $snapshot->refresh();
        if ($snapshot->scenarios_status !== Snapshot::SCENARIOS_PENDING) {
            return;
        }

        $done = $this->doneWithSameScenarios($snapshot);
        if ($done !== null) {
            $this->settle($snapshot, Snapshot::SCENARIOS_DONE, fn (): array => $this->copy($done, $snapshot));

            return;
        }

        // Pages show the newest snapshot's scenarios, so these would never be shown.
        if ($this->superseded($snapshot)) {
            $this->settle($snapshot, Snapshot::SCENARIOS_SKIPPED, fn (): array => ['skipped' => 'newer results are out']);

            return;
        }
        if ($snapshot->clinch_status === Snapshot::CLINCH_SKIPPED) {
            $this->settle($snapshot, Snapshot::SCENARIOS_SKIPPED, fn (): array => ['skipped' => 'the clinch statuses were skipped']);

            return;
        }
        if ($snapshot->clinch_status !== Snapshot::CLINCH_DONE) {
            return;
        }

        $input = InputBuilder::stored($snapshot)
            ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input for the clinching scenarios");
        // A deploy since the publish installed another standings tool (see ClinchRunner).
        if (InputBuilder::scenariosHash($input, $this->engine->standingsBuild()) !== $snapshot->scenarios_sha256) {
            $this->settle($snapshot, Snapshot::SCENARIOS_SKIPPED, fn (): array => ['skipped' => 'the standings tool changed since the publish']);

            return;
        }

        $teamIds = InputBuilder::engineTeamIds($snapshot->season);
        $statuses = ClinchStatus::where('snapshot_id', $snapshot->id)->get()
            ->map(fn (ClinchStatus $c): array => ['team' => $teamIds[$c->season_team_id], 'target' => $c->target, 'status' => $c->status])
            ->values()->all();
        $output = $this->engine->scenarios($input + ['clinch_statuses' => $statuses]);
        $seasonTeamId = InputBuilder::seasonTeamIdResolver($snapshot->season);
        $gameId = $this->gameIdResolver($snapshot, $output['games']);

        $this->settle($snapshot, Snapshot::SCENARIOS_DONE, function () use ($snapshot, $output, $seasonTeamId, $gameId): array {
            foreach ($output['scenarios'] as $sc) {
                ClinchScenario::create([
                    'snapshot_id' => $snapshot->id,
                    'season_team_id' => $seasonTeamId($sc['team']),
                    'target' => $sc['target'],
                    'outcome' => $sc['outcome'],
                    'week' => $output['week'],
                    'complete' => $sc['complete'],
                    'by_solver' => $sc['by_solver'] ?? false,
                    'alternatives' => array_map(fn (array $alternative): array => array_map(fn (array $c): array => [
                        'game_id' => $gameId($c['game']),
                        'results' => $c['results'],
                        'season_team_id' => $seasonTeamId($c['team']),
                        'result' => $c['result'],
                    ], $alternative), $sc['alternatives']),
                    'method_version' => $output['method'],
                ]);
            }

            return [
                'method' => $output['method'],
                'week' => $output['week'],
                // The week before's last games still to play, carried into this week's scenarios.
                'carried' => array_map($gameId, $output['carried'] ?? []),
                'runtime_ms' => $output['runtime_ms'],
                'lists' => count($output['scenarios']),
                'incomplete' => count(array_filter($output['scenarios'], fn (array $sc): bool => ! $sc['complete'])),
                'solver' => $output['solver'] ?? false,
                'by_solver' => count(array_filter($output['scenarios'], fn (array $sc): bool => $sc['by_solver'] ?? false)),
            ];
        });
    }

    /**
     * Copies `$from`'s scenarios to `$to` and returns `$to`'s scenario diagnostics. The caller marks `$to` done.
     *
     * @return array<string, mixed>
     */
    public function copy(Snapshot $from, Snapshot $to): array
    {
        foreach (ClinchScenario::where('snapshot_id', $from->id)->get() as $row) {
            $copy = $row->replicate();
            $copy->snapshot_id = $to->id;
            $copy->save();
        }

        return array_merge($from->diagnostics['scenarios'] ?? [], ['copied_from' => $from->id]);
    }

    /** Skips a pending snapshot that is no longer current, unless it was settled meanwhile or is current after all. */
    public function skipObsolete(Snapshot $snapshot): void
    {
        $this->settle($snapshot, Snapshot::SCENARIOS_SKIPPED, fn (): array => ['skipped' => 'no longer current'], unlessCurrent: true);
    }

    /** Marks the job's snapshot failed, unless it was settled meanwhile; pages show no scenarios for it. */
    public function fail(string $snapshotId, string $error): void
    {
        $snapshot = Snapshot::find($snapshotId);
        if ($snapshot !== null) {
            $this->settle($snapshot, Snapshot::SCENARIOS_FAILED, fn (): array => ['error' => $error]);
        }
    }

    /**
     * Maps the output's game IDs ("sc-123") to the season's games.
     *
     * @param  list<string>  $ids
     * @return Closure(string): int
     */
    private function gameIdResolver(Snapshot $snapshot, array $ids): Closure
    {
        $games = Game::where('season_id', $snapshot->season_id)
            ->whereIn('sc_game_id', array_map(fn (string $id): int => (int) Str::after($id, 'sc-'), $ids))
            ->pluck('id', 'sc_game_id');

        return fn (string $id): int => $games[(int) Str::after($id, 'sc-')]
            ?? throw new SnapshotException("Scenario output names game {$id}, which isn't this week's");
    }

    /**
     * Moves the snapshot's scenarios from pending to `$status`, with `$write` (which writes any rows) giving the
     * scenario diagnostics. Does nothing if they're no longer pending, so it happens once, or with `$unlessCurrent`,
     * if it's the current snapshot.
     *
     * @param  Closure(): array<string, mixed>  $write
     */
    private function settle(Snapshot $snapshot, string $status, Closure $write, bool $unlessCurrent = false): void
    {
        DB::transaction(function () use ($snapshot, $status, $write, $unlessCurrent): void {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked?->scenarios_status !== Snapshot::SCENARIOS_PENDING) {
                return;
            }
            // Checked here, not by the caller: a run may have made it current since the caller looked (it sets
            // the pointer in the same transaction that leaves this pending, so after the row lock both show).
            if ($unlessCurrent && CurrentSnapshot::where('snapshot_id', $snapshot->id)->sharedLock()->exists()) {
                return;
            }
            $locked->update([
                'scenarios_status' => $status,
                'diagnostics' => array_merge($locked->diagnostics ?? [], ['scenarios' => $write()]),
            ]);
        });
        $snapshot->refresh();
    }

    /** The latest other snapshot with the same results, schedule and weeks whose scenarios are written. */
    private function doneWithSameScenarios(Snapshot $snapshot): ?Snapshot
    {
        if ($snapshot->scenarios_sha256 === null) {
            return null;
        }

        return Snapshot::where('season_id', $snapshot->season_id)
            ->where('scenarios_sha256', $snapshot->scenarios_sha256)
            ->where('scenarios_status', Snapshot::SCENARIOS_DONE)
            ->whereKeyNot($snapshot->id)
            ->orderByDesc('as_of')
            ->first();
    }

    /** A newer published snapshot with other results, schedule or weeks exists. */
    private function superseded(Snapshot $snapshot): bool
    {
        return Snapshot::where('season_id', $snapshot->season_id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->where('as_of', '>', $snapshot->as_of)
            ->where(fn (Builder $q): Builder => $q->whereNull('scenarios_sha256')->orWhere('scenarios_sha256', '!=', $snapshot->scenarios_sha256))
            ->exists();
    }
}
