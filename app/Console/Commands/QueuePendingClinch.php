<?php

namespace App\Console\Commands;

use App\Jobs\ComputeClinch;
use App\Models\CurrentSnapshot;
use App\Models\Snapshot;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\ScenarioRunner;
use App\Services\Snapshots\SolverReproof;
use Illuminate\Console\Attributes\Description;
use Illuminate\Console\Attributes\Signature;
use Illuminate\Console\Command;

#[Signature('snapshot:clinch')]
#[Description('Queue the clinch search and scenarios for current snapshots still waiting on them (02 §3 steps 8-9)')]
class QueuePendingClinch extends Command
{
    /**
     * The scheduler runs this every few minutes, so a search whose job never reached the queue still runs. A job
     * already queued or running holds its uniqueness lock, so this doesn't add a second one. The scenarios likewise,
     * once the snapshot's clinch statuses are settled.
     */
    public function handle(ClinchRunner $runner, ScenarioRunner $scenarios): int
    {
        // Published by a run from before the clinch job (a deploy mid-run): its statuses are written.
        $legacy = Snapshot::where('status', Snapshot::STATUS_PUBLISHED)
            ->whereNull('clinch_status')
            ->whereHas('clinchStatuses')
            ->update(['clinch_status' => Snapshot::CLINCH_DONE]);

        $current = CurrentSnapshot::pluck('snapshot_id')->flip();
        $queued = 0;
        $skipped = 0;
        foreach (Snapshot::where('clinch_status', Snapshot::CLINCH_PENDING)->get() as $snapshot) {
            if ($current->has($snapshot->id)) {
                ComputeClinch::dispatch($snapshot->id);
                $queued++;
            } else {
                // A newer snapshot is current, so these statuses would never be shown (its job may have been lost).
                $runner->skipObsolete($snapshot);
                $skipped++;
            }
        }

        $this->components->info("{$queued} pending clinch searches queued (unless already queued), {$skipped} no longer current skipped, {$legacy} earlier snapshots marked done");

        $queued = 0;
        $skipped = 0;
        foreach (Snapshot::where('scenarios_status', Snapshot::SCENARIOS_PENDING)->get() as $snapshot) {
            if ($current->has($snapshot->id)) {
                // Queued only once the clinch statuses are settled.
                ScenarioRunner::queueIfReady($snapshot);
                $queued++;
            } else {
                $scenarios->skipObsolete($snapshot);
                $skipped++;
            }
        }
        $this->components->info("{$queued} pending scenario lists queued (once their statuses are in), {$skipped} no longer current skipped");

        // The solver's eliminations not yet searched again without it (D73), should a dispatch have been lost.
        foreach (Snapshot::whereIn('id', $current->keys())->get() as $snapshot) {
            SolverReproof::queueIfNeeded($snapshot);
        }

        return self::SUCCESS;
    }
}
