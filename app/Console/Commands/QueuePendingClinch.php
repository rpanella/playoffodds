<?php

namespace App\Console\Commands;

use App\Jobs\ComputeClinch;
use App\Models\CurrentSnapshot;
use App\Models\Snapshot;
use App\Services\Snapshots\ClinchRunner;
use Illuminate\Console\Attributes\Description;
use Illuminate\Console\Attributes\Signature;
use Illuminate\Console\Command;

#[Signature('snapshot:clinch')]
#[Description('Queue the clinch search for current snapshots still waiting on one (02 §3 step 8)')]
class QueuePendingClinch extends Command
{
    /**
     * The scheduler runs this every few minutes, so a search whose job never reached the queue still runs. A job
     * already queued or running holds its uniqueness lock, so this doesn't add a second one.
     */
    public function handle(ClinchRunner $runner): int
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

        return self::SUCCESS;
    }
}
