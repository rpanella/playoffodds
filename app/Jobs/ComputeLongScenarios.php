<?php

namespace App\Jobs;

use App\Models\Snapshot;
use App\Services\Snapshots\LongScenarioRunner;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Queue\MaxAttemptsExceededException;
use Illuminate\Queue\TimeoutExceededException;
use Throwable;

/**
 * The week's long scenarios run (D86), on its own queue and worker, and a connection whose `retry_after` outlasts it
 * (`snapshots.scenarios.long`). One try: a run that fails would fail again, and the job's lists stay meanwhile.
 */
class ComputeLongScenarios implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public int $tries = 1;

    public bool $failOnTimeout = true;

    /** The run's own limit, the engine's margin past it, then time to store its output. */
    public int $timeout;

    public int $uniqueFor;

    public function __construct(public string $snapshotId)
    {
        $this->onConnection(config('snapshots.scenarios.long.connection'))->onQueue(config()->string('snapshots.scenarios.long.queue'));
        $this->timeout = intdiv(config()->integer('snapshots.scenarios.long.total_ms'), 1000) + 2400;
        $this->uniqueFor = $this->timeout + 600;
    }

    public function uniqueId(): string
    {
        return $this->snapshotId;
    }

    public function handle(LongScenarioRunner $runner): void
    {
        $snapshot = Snapshot::find($this->snapshotId);
        if ($snapshot !== null) {
            $runner->run($snapshot);
        }
    }

    /**
     * A run that failed. Not one handed out again after its worker died (Redis gives a lost job back once its
     * `retry_after` is up, and with one try the worker fails it unrun): `snapshot:clinch` finds that run left
     * `running` and queues it again once (`LongScenarioRunner::retryStale`), and failing it here would undo that. A
     * timeout (which Laravel makes a kind of the same exception) is a failure like any other.
     */
    public function failed(?Throwable $e): void
    {
        if ($e instanceof MaxAttemptsExceededException && ! $e instanceof TimeoutExceededException) {
            return;
        }
        app(LongScenarioRunner::class)->fail($this->snapshotId, $e?->getMessage() ?? 'The long scenarios job failed');
    }
}
