<?php

namespace App\Jobs;

use App\Models\Snapshot;
use App\Services\Snapshots\ScenarioRunner;
use App\Services\Snapshots\SolverReproof;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Throwable;

/**
 * A published snapshot's clinching scenarios (features/14 §5, 02 §3 step 9), queued once its clinch statuses are
 * settled, on the clinch queue and worker. One pending job per snapshot.
 */
class ComputeScenarios implements ShouldBeUnique, ShouldQueue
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

    /** Then the solver's eliminations, searched again without it (D73). */
    public function handle(ScenarioRunner $runner): void
    {
        $snapshot = Snapshot::find($this->snapshotId);
        if ($snapshot !== null) {
            $runner->run($snapshot);
            SolverReproof::queueIfNeeded($snapshot);
        }
    }

    /** Pages show no scenarios for this snapshot; the next run with new results computes them again. */
    public function failed(?Throwable $e): void
    {
        app(ScenarioRunner::class)->fail($this->snapshotId, $e?->getMessage() ?? 'The scenarios job failed');
    }
}
