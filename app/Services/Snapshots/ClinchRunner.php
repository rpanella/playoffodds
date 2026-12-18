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
        $build = $this->engine->standingsBuild();
        if (InputBuilder::standingsHash($input, $build) !== $snapshot->standings_sha256) {
            $this->settle($snapshot, Snapshot::CLINCH_SKIPPED, fn (): array => ['skipped' => 'the standings tool changed since the publish']);

            return;
        }
        $clinch = $this->engine->clinch($input);
        // The statuses are copied to every snapshot with these standings under this build, so a run that the build
        // didn't make (it says of itself that it had no solver where the build has one, say) gives none.
        if (! $this->engine->madeBy($build, ($clinch['solver'] ?? false) === true)) {
            throw new SnapshotException("The clinch run of snapshot {$snapshot->id} wasn't made by the standings build it was started under (the engine or its solver changed while it ran); nothing of it is used");
        }
        // Nor does an answer to another input than this snapshot's: statuses that are right for other results are
        // wrong here, and nothing in them shows it. The engine names the input its statuses were made from.
        if (($clinch['input_digest'] ?? null) !== $this->engine->inputDigest($input)) {
            throw new SnapshotException("The clinch run of snapshot {$snapshot->id} answers another input than the snapshot's (the output names another input digest); nothing of it is used");
        }
        // The targets it names are what the scenarios are held against (`ScenarioRunner::asked`), so they have to be
        // there, and every status has to be for one of them.
        $targets = $clinch['targets'] ?? null;
        if (! is_array($targets) || $targets === [] || ! array_is_list($targets) || array_diff(array_column($clinch['statuses'], 'target'), $targets) !== []) {
            throw new SnapshotException("The clinch run of snapshot {$snapshot->id} has a status for a target that isn't among the targets it names; nothing of it is used");
        }
        // A team whose statuses the engine could not work out because its own work failed: they are left open, and it is a bug.
        foreach ($clinch['faults'] ?? [] as $fault) {
            report(new SnapshotException("The standings engine reports a fault in the clinch statuses of snapshot {$snapshot->id}: {$fault}"));
        }
        $seasonTeamId = InputBuilder::seasonTeamIdResolver($snapshot->season);

        $this->settle($snapshot, Snapshot::CLINCH_DONE, function () use ($snapshot, $clinch, $seasonTeamId, $targets): array {
            foreach ($clinch['statuses'] as $c) {
                ClinchStatus::create([
                    'snapshot_id' => $snapshot->id,
                    'season_team_id' => $seasonTeamId($c['team']),
                    'target' => $c['target'],
                    'status' => $c['status'],
                    'controls_destiny' => $c['controls_destiny'],
                    'timed_out' => $c['timed_out'],
                    // What rests on the solver is pending until a search has proved it (`SolverReproof`).
                    'by_solver' => $c['by_solver'] ?? false,
                    'destiny_by_solver' => $c['destiny_by_solver'] ?? false,
                    'method_version' => $clinch['method'],
                ]);
            }
            // A completion found for another snapshot with these results may be on record here already.
            SolverReproof::withdrawDisprovedStatuses($snapshot->id);

            return [
                'method' => $clinch['method'],
                'runtime_ms' => $clinch['runtime_ms'],
                'timed_out' => count(array_filter($clinch['statuses'], fn (array $c): bool => $c['timed_out'])),
                // What a team can clinch under the season's rules, as the engine has it: the scenarios are held
                // against it (`ScenarioRunner::asked`).
                'targets' => $targets,
                // Whether the tool had its solver, and the claims that rest on it alone (D73).
                'solver' => $clinch['solver'] ?? false,
                'by_solver' => count(array_filter($clinch['statuses'], fn (array $c): bool => ($c['by_solver'] ?? false) || ($c['destiny_by_solver'] ?? false))),
                // Teams whose statuses the engine could not work out because of a fault of its own.
                'faults' => $clinch['faults'] ?? [],
            ];
        });
    }

    /**
     * Copies `$from`'s statuses to `$to` and returns `$to`'s clinch diagnostics. The caller marks `$to` done.
     *
     * A status comes as `$from` has it, with what a search found for it. A completion on record for `$to` itself
     * stands against it as well (`SolverReproof::withdrawDisprovedStatuses`): `$from` need not have it.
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
        SolverReproof::withdrawDisprovedStatuses($to->id);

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
