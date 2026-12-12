<?php

namespace App\Jobs;

use App\Models\Snapshot;
use App\Services\Snapshots\SolverReproof;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

/**
 * The eliminations a snapshot's integer program proved (D73), searched again by the exact search alone, on the clinch
 * queue and worker. Nothing waits on it: it only logs and records what it finds. A failed one isn't retried at once;
 * `snapshot:clinch` queues it again for a current snapshot while some of its claims are still unsearched. A claim it
 * leaves undecided goes to the long search (`ReproveSolverClaimsLong`).
 */
class ReproveSolverClaims implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public int $tries = 1;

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

    public function handle(SolverReproof $reproof): void
    {
        $snapshot = Snapshot::find($this->snapshotId);
        if ($snapshot !== null) {
            $reproof->run($snapshot);
            SolverReproof::queueLongIfWanted($snapshot);
        }
    }
}
