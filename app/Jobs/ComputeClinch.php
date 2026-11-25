<?php

namespace App\Jobs;

use App\Models\Snapshot;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\ScenarioRunner;
use App\Services\Snapshots\SolverReproof;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Throwable;

/**
 * A published snapshot's clinch statuses (02 §3 step 8), on their own queue and worker so a search that takes
 * minutes never holds up the next odds run. One pending job per snapshot.
 */
class ComputeClinch implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public int $tries = 2;

    public int $backoff = 60;

    /** The standings tool's own limit (`snapshots.engine.timeout`, 300 s) and the time to load the input. */
    public int $timeout = 360;

    public int $uniqueFor = 3600;

    public function __construct(public string $snapshotId)
    {
        $this->onQueue(config()->string('snapshots.clinch_queue'));
    }

    public function uniqueId(): string
    {
        return $this->snapshotId;
    }

    /**
     * Then the clinching scenarios, which skip what the statuses settle, and the solver's eliminations searched again
     * without it (D73): queued here as well as after the scenarios, so a failed scenarios job doesn't keep the
     * statuses from it.
     */
    public function handle(ClinchRunner $runner): void
    {
        $snapshot = Snapshot::find($this->snapshotId);
        if ($snapshot !== null) {
            $runner->run($snapshot);
            ScenarioRunner::queueIfReady($snapshot);
            SolverReproof::queueIfNeeded($snapshot->refresh());
        }
    }

    /** Pages keep showing the last snapshot with statuses (`LeagueOdds::clinchSnapshot`). */
    public function failed(?Throwable $e): void
    {
        app(ClinchRunner::class)->fail($this->snapshotId, $e?->getMessage() ?? 'The clinch job failed');
    }
}
