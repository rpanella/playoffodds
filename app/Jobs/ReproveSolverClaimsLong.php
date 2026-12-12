<?php

namespace App\Jobs;

use App\Services\Snapshots\SolverReproof;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

/**
 * The claims of a season's current snapshot that the search left undecided (`ReproveSolverClaims`), searched once more
 * at length (`snapshots.reproof.long`), on the long scenarios run's queue and worker. One try: `snapshot:clinch`
 * queues it again while the current snapshot has such a claim and time for it.
 */
class ReproveSolverClaimsLong implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public int $tries = 1;

    public bool $failOnTimeout = true;

    /** The time one run has, the search under way when that is up, and a margin. */
    public int $timeout;

    public int $uniqueFor;

    public function __construct(public int $seasonId)
    {
        $this->onConnection(config('snapshots.scenarios.long.connection'))->onQueue(config()->string('snapshots.scenarios.long.queue'));
        $this->timeout = intdiv(config()->integer('snapshots.reproof.long.total_ms') + config()->integer('snapshots.reproof.long.search_ms'), 1000) + 600;
        $this->uniqueFor = $this->timeout + 600;
    }

    public function uniqueId(): string
    {
        return (string) $this->seasonId;
    }

    public function handle(SolverReproof $reproof): void
    {
        $reproof->runLong($this->seasonId);
    }
}
