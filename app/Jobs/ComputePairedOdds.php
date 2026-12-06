<?php

namespace App\Jobs;

use App\Models\Snapshot;
use App\Services\Snapshots\PairedOddsRunner;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

/**
 * A current snapshot's paired runs for this week's games (features/13 §2, D88), on the clinch queue and worker, so
 * the server's heavy runs take turns. One pending job per snapshot. Until it's done, or if it fails, pages use the
 * run's counts.
 */
class ComputePairedOdds implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public int $tries = 2;

    public int $backoff = 60;

    /** The engine's own limit (`snapshots.engine.timeout`, 300 s) and the time to load the input. */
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

    public function handle(PairedOddsRunner $runner): void
    {
        $snapshot = Snapshot::find($this->snapshotId);
        if ($snapshot !== null) {
            $runner->run($snapshot);
        }
    }
}
