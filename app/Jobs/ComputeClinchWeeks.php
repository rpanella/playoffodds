<?php

namespace App\Jobs;

use App\Services\Snapshots\ClinchWeeksRunner;
use Illuminate\Contracts\Queue\ShouldBeUniqueUntilProcessing;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

/**
 * When each team clinches (features/14 §9, D89), for a season's current snapshot, on a queue and worker of its own. At
 * most one waits per season: a publish while one runs queues the next, which covers the snapshot current by then.
 */
class ComputeClinchWeeks implements ShouldBeUniqueUntilProcessing, ShouldQueue
{
    use Queueable;

    /** Past the engine's time limit: its process timeout's margin and loading the input. */
    public const MARGIN_SECONDS = 180;

    /** How long a job a worker on another engine build hands on waits, for a worker on the snapshot's build. */
    public const HAND_ON_SECONDS = 60;

    /** A delivery to a worker on another engine build hands the job on, which takes a try. */
    public int $tries = 3;

    public int $backoff = 60;

    public int $timeout;

    public int $uniqueFor = 3600;

    /** @param  int  $totalMs  The run's time limit, fixed when queued so the timeout fits it. */
    public function __construct(public int $seasonId, public int $totalMs)
    {
        $this->onQueue(config()->string('snapshots.clinch_weeks.queue'));
        $this->timeout = intdiv($totalMs, 1000) + self::MARGIN_SECONDS;
    }

    public function uniqueId(): string
    {
        return (string) $this->seasonId;
    }

    public function handle(ClinchWeeksRunner $runner): void
    {
        if (! $runner->run($this->seasonId, $this->totalMs)) {
            $this->release(self::HAND_ON_SECONDS);
        }
    }
}
