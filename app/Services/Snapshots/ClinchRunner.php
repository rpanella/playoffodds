<?php

namespace App\Services\Snapshots;

use App\Models\ClinchStatus;
use App\Models\CurrentSnapshot;
use App\Models\Snapshot;
use Closure;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Support\Facades\DB;

/**
 * The clinch statuses of a published snapshot (features/14), written after the run that published it (02 §3
 * step 8): copied from a snapshot with the same results and schedule when one has them, skipped once a newer
 * snapshot with other results is out, else computed by the standings tool from the snapshot's stored input.
 * Every outcome (done, skipped, failed) is set under a row lock and only from `pending`, so a late or repeated
 * job can't undo another's result.
 */
class ClinchRunner
{
    public function __construct(private readonly EngineCli $engine) {}

    /**
     * Settles a pending snapshot's statuses. A failed one is tried again (its job was retried, `queue:retry`);
     * any other does nothing.
     */
    public function run(Snapshot $snapshot): void
    {
        Snapshot::whereKey($snapshot->id)->where('clinch_status', Snapshot::CLINCH_FAILED)->update(['clinch_status' => Snapshot::CLINCH_PENDING]);
        $snapshot->refresh();
        if ($snapshot->clinch_status !== Snapshot::CLINCH_PENDING) {
            return;
        }

        $done = $this->doneWithSameStandings($snapshot);
        if ($done !== null) {
            $this->settle($snapshot, Snapshot::CLINCH_DONE, fn (): array => $this->copy($done, $snapshot));

            return;
        }

        // Pages show the newest snapshot's statuses, so these would never be shown.
        if ($this->superseded($snapshot)) {
            $this->settle($snapshot, Snapshot::CLINCH_SKIPPED, fn (): array => ['skipped' => 'newer results are out']);

            return;
        }

        $input = InputBuilder::stored($snapshot)
            ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input for the clinch search");
        // A deploy since the publish installed another standings tool: its statuses wouldn't match the standings
        // shown or the hash other snapshots copy by. The next run, under the new tool, computes them.
        if (InputBuilder::standingsHash($input, $this->engine->standingsBuild()) !== $snapshot->standings_sha256) {
            $this->settle($snapshot, Snapshot::CLINCH_SKIPPED, fn (): array => ['skipped' => 'the standings tool changed since the publish']);

            return;
        }
        $clinch = $this->engine->clinch($input);
        $seasonTeamId = InputBuilder::seasonTeamIdResolver($snapshot->season);

        $this->settle($snapshot, Snapshot::CLINCH_DONE, function () use ($snapshot, $clinch, $seasonTeamId): array {
            foreach ($clinch['statuses'] as $c) {
                ClinchStatus::create([
                    'snapshot_id' => $snapshot->id,
                    'season_team_id' => $seasonTeamId($c['team']),
                    'target' => $c['target'],
                    'status' => $c['status'],
                    'controls_destiny' => $c['controls_destiny'],
                    'timed_out' => $c['timed_out'],
                    'by_solver' => $c['by_solver'] ?? false,
                    'method_version' => $clinch['method'],
                ]);
            }

            return [
                'method' => $clinch['method'],
                'runtime_ms' => $clinch['runtime_ms'],
                'timed_out' => count(array_filter($clinch['statuses'], fn (array $c): bool => $c['timed_out'])),
                // Whether the tool had its integer-program solver, and the eliminations it alone proved (D73).
                'solver' => $clinch['solver'] ?? false,
                'by_solver' => count(array_filter($clinch['statuses'], fn (array $c): bool => $c['by_solver'] ?? false)),
            ];
        });
    }

    /**
     * Copies `$from`'s statuses to `$to` and returns `$to`'s clinch diagnostics. The caller marks `$to` done.
     *
     * @return array<string, mixed>
     */
    public function copy(Snapshot $from, Snapshot $to): array
    {
        foreach (ClinchStatus::where('snapshot_id', $from->id)->get() as $row) {
            $copy = $row->replicate();
            $copy->snapshot_id = $to->id;
            $copy->save();
        }

        return array_merge($from->diagnostics['clinch'] ?? [], ['copied_from' => $from->id]);
    }

    /**
     * Skips a pending snapshot that is no longer current, unless it was settled meanwhile or is current after all: a
     * newer one is current, and pages never show an older snapshot's own statuses.
     */
    public function skipObsolete(Snapshot $snapshot): void
    {
        $this->settle($snapshot, Snapshot::CLINCH_SKIPPED, fn (): array => ['skipped' => 'no longer current'], unlessCurrent: true);
    }

    /** Marks the job's snapshot failed, unless it was settled meanwhile; pages keep the last statuses. */
    public function fail(string $snapshotId, string $error): void
    {
        $snapshot = Snapshot::find($snapshotId);
        if ($snapshot !== null) {
            $this->settle($snapshot, Snapshot::CLINCH_FAILED, fn (): array => ['error' => $error]);
        }
    }

    /**
     * Moves the snapshot from pending to `$status`, with `$write` (which writes any statuses) giving the clinch
     * diagnostics. Does nothing if it's no longer pending, so it happens once, or with `$unlessCurrent`, if it's the
     * current snapshot.
     *
     * @param  Closure(): array<string, mixed>  $write
     */
    private function settle(Snapshot $snapshot, string $status, Closure $write, bool $unlessCurrent = false): void
    {
        DB::transaction(function () use ($snapshot, $status, $write, $unlessCurrent): void {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked?->clinch_status !== Snapshot::CLINCH_PENDING) {
                return;
            }
            // Checked here, not by the caller: a run may have made it current since the caller looked (it sets
            // the pointer in the same transaction that leaves this pending, so after the row lock both show).
            if ($unlessCurrent && CurrentSnapshot::where('snapshot_id', $snapshot->id)->sharedLock()->exists()) {
                return;
            }
            $locked->update([
                'clinch_status' => $status,
                'diagnostics' => array_merge($locked->diagnostics ?? [], ['clinch' => $write()]),
            ]);
        });
        $snapshot->refresh();
    }

    /** The latest other snapshot with the same results and schedule whose statuses are written. */
    private function doneWithSameStandings(Snapshot $snapshot): ?Snapshot
    {
        if ($snapshot->standings_sha256 === null) {
            return null;
        }

        return Snapshot::where('season_id', $snapshot->season_id)
            ->where('standings_sha256', $snapshot->standings_sha256)
            ->where('clinch_status', Snapshot::CLINCH_DONE)
            ->whereKeyNot($snapshot->id)
            ->orderByDesc('as_of')
            ->first();
    }

    /** A newer published snapshot with other results or schedule exists. */
    private function superseded(Snapshot $snapshot): bool
    {
        return Snapshot::where('season_id', $snapshot->season_id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->where('as_of', '>', $snapshot->as_of)
            ->where(fn (Builder $q): Builder => $q->whereNull('standings_sha256')->orWhere('standings_sha256', '!=', $snapshot->standings_sha256))
            ->exists();
    }
}
