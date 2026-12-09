<?php

namespace App\Services\Snapshots;

use App\Jobs\ComputeLongScenarios;
use App\Models\CurrentSnapshot;
use App\Models\Snapshot;
use Illuminate\Support\Facades\DB;
use Throwable;

/**
 * The week's long scenarios run (D86). The scenarios job has a few minutes; when it leaves a list incomplete, one run
 * for the week takes hours, without caps, at the lowest priority, on its own queue and worker, starting from the job's
 * lists. Its output is kept beside the snapshot's input, and the week's current snapshot then computes its scenarios
 * again from it. Every later run that week starts from it too (`ScenarioRunner::earlier`), so what it finished stays
 * finished as the week's games are played. It stops when the week's scenarios move on to the next week or a deploy
 * installs another standings tool. One that fails leaves the job's lists as they are.
 */
class LongScenarioRunner
{
    public function __construct(private readonly EngineCli $engine, private readonly ScenarioRunner $scenarios) {}

    /**
     * Queues the week's long run from a current snapshot whose scenarios job left a list incomplete, unless the week
     * has one queued or running, or done with lists this snapshot starts from. One done that it can't start from (made
     * by another standings tool, or on results since corrected) doesn't count. If the queue is down, `snapshot:clinch`
     * queues it on its next pass.
     */
    public static function queueIfWanted(Snapshot $snapshot): void
    {
        if (! config()->boolean('snapshots.scenarios.long.enabled')) {
            return;
        }
        $snapshot->refresh();
        $diagnostics = $snapshot->diagnostics['scenarios'] ?? [];
        $week = $diagnostics['week'] ?? null;
        if ($snapshot->scenarios_status !== Snapshot::SCENARIOS_DONE || $week === null || ($diagnostics['incomplete'] ?? 0) === 0 || $snapshot->long_scenarios_status !== null) {
            return;
        }
        if (! CurrentSnapshot::where('snapshot_id', $snapshot->id)->exists()) {
            return;
        }
        $active = Snapshot::where('season_id', $snapshot->season_id)
            ->whereIn('long_scenarios_status', [Snapshot::LONG_SCENARIOS_PENDING, Snapshot::LONG_SCENARIOS_RUNNING])
            ->where('diagnostics->scenarios->week', $week)
            ->exists();
        if ($active) {
            return;
        }
        $input = InputBuilder::stored($snapshot);
        $done = $input === null ? null : app(ScenarioRunner::class)->longSource($snapshot, $input, app(EngineCli::class)->standingsBuild());
        if (($done?->diagnostics['long_scenarios']['week'] ?? null) === $week) {
            return;
        }
        if (Snapshot::whereKey($snapshot->id)->whereNull('long_scenarios_status')->update(['long_scenarios_status' => Snapshot::LONG_SCENARIOS_PENDING]) !== 1) {
            return;
        }
        self::dispatch($snapshot);
    }

    /** Queues a pending run's job; a job already queued or running holds its uniqueness lock, so this adds none. */
    public static function dispatch(Snapshot $snapshot): void
    {
        try {
            ComputeLongScenarios::dispatch($snapshot->id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /** Runs a pending long run, stores its output, and has the week's current snapshot start from it. */
    public function run(Snapshot $snapshot): void
    {
        if (Snapshot::whereKey($snapshot->id)->where('long_scenarios_status', Snapshot::LONG_SCENARIOS_PENDING)->update(['long_scenarios_status' => Snapshot::LONG_SCENARIOS_RUNNING]) !== 1) {
            return;
        }
        $snapshot->refresh();
        $week = $snapshot->diagnostics['scenarios']['week'] ?? null;
        $build = $this->engine->standingsBuild();
        $stopIf = fn (): ?string => $this->movedOn($snapshot, $week)
            ? 'the scenarios moved on to another week'
            : ($this->engine->standingsBuild() !== $build ? 'another standings tool was installed' : null);
        $reason = $stopIf();
        if ($reason !== null) {
            $this->settle($snapshot, Snapshot::LONG_SCENARIOS_SKIPPED, ['skipped' => $reason]);

            return;
        }
        $input = InputBuilder::stored($snapshot)
            ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input for the long scenarios run");
        if (InputBuilder::scenariosHash($input, $build) !== $snapshot->scenarios_sha256) {
            $this->settle($snapshot, Snapshot::LONG_SCENARIOS_SKIPPED, ['skipped' => 'the standings tool changed since the publish']);

            return;
        }

        // Read before anything is chosen to start from: a contradiction found from here on leaves this run's output
        // behind it, as it does the outputs the run started from (`ScenarioOutputs`).
        $epoch = ScenarioOutputs::epoch($snapshot);
        $earlier = $this->scenarios->earlier($snapshot, $input, $build, $epoch);
        $output = $this->engine->scenariosLong(
            $input + ['clinch_statuses' => $this->scenarios->statuses($snapshot)] + ($earlier === [] ? [] : ['earlier_scenarios' => $earlier]),
            config()->integer('snapshots.scenarios.long.total_ms'),
            config()->integer('snapshots.scenarios.long.check_seconds'),
            $stopIf,
        );
        if (is_string($output)) {
            $this->settle($snapshot, Snapshot::LONG_SCENARIOS_SKIPPED, ['skipped' => $output]);

            return;
        }
        // Before anything of the run is kept: its output would be handed on under the build.
        if (! $this->engine->madeBy($build, ($output['summary']['solver'] ?? false) === true)) {
            throw new SnapshotException("The long scenarios run of snapshot {$snapshot->id} wasn't made by the standings build it was started under (the engine or its solver changed while it ran); its output isn't kept");
        }
        // Nor is an output kept that answers another input than this snapshot's: the engine names the input an
        // output was made from, and a later run would be handed the two as a pair.
        if (($output['summary']['input_digest'] ?? null) !== $this->engine->inputDigest($input)) {
            throw new SnapshotException("The long scenarios run of snapshot {$snapshot->id} answers another input than the snapshot's; its output isn't kept");
        }
        // A list the engine contradicted itself on, or whose work failed: it isn't among the lists, and is a bug.
        foreach ($output['summary']['faults'] ?? [] as $fault) {
            report(new SnapshotException("The standings engine reports a fault in the long scenarios run of snapshot {$snapshot->id}: {$fault}"));
        }
        $kept = ScenarioOutputs::put($snapshot, ScenarioOutputs::LONG, $output['json'], $build, $epoch);
        // The engine's summary (input_digest, week, games, lists, incomplete, by_solver, solver, faults, runtime_ms,
        // earlier), and with it the record that makes the output the snapshot's.
        if (! $this->settle($snapshot, Snapshot::LONG_SCENARIOS_DONE, $output['summary'] + $kept)) {
            ScenarioOutputs::discard($kept['output_path']);
        }

        // The current snapshot starts from it (unless one of its computations already did, or is still to finish:
        // that one asks again when it does).
        $current = CurrentSnapshot::where('season_id', $snapshot->season_id)->first()?->snapshot;
        if ($current !== null) {
            $this->scenarios->refreshIfBehind($current);
        }
    }

    /**
     * A run left `running` past its time limit and two hours: its worker died without the job failing (a server
     * restart, say). It is queued again once; a second time, it is marked failed, and the week can have another.
     */
    public function retryStale(): int
    {
        $limit = now()->subMilliseconds(config()->integer('snapshots.scenarios.long.total_ms'))->subHours(2);
        $stale = Snapshot::where('long_scenarios_status', Snapshot::LONG_SCENARIOS_RUNNING)->where('updated_at', '<', $limit)->get();
        foreach ($stale as $snapshot) {
            $lost = ($snapshot->diagnostics['long_scenarios']['lost'] ?? 0) + 1;
            if ($lost > 1) {
                $this->fail($snapshot->id, 'the run stopped without finishing twice (its worker was lost)');

                continue;
            }
            $this->settle($snapshot, Snapshot::LONG_SCENARIOS_PENDING, ['lost' => $lost]);
            self::dispatch($snapshot);
        }

        return $stale->count();
    }

    /** Marks the job's run failed, unless it was settled meanwhile; the job's lists stay as they are. */
    public function fail(string $snapshotId, string $error): void
    {
        $snapshot = Snapshot::find($snapshotId);
        if ($snapshot !== null) {
            $this->settle($snapshot, Snapshot::LONG_SCENARIOS_FAILED, ['error' => $error], [Snapshot::LONG_SCENARIOS_PENDING, Snapshot::LONG_SCENARIOS_RUNNING]);
        }
    }

    /**
     * The season's current snapshot has its scenarios, for another week than `$week` or for none (the season is over).
     * While its scenarios are still being worked out, its week isn't known yet.
     */
    private function movedOn(Snapshot $snapshot, ?int $week): bool
    {
        $current = CurrentSnapshot::where('season_id', $snapshot->season_id)->first()?->snapshot;
        if ($current?->scenarios_status !== Snapshot::SCENARIOS_DONE) {
            return false;
        }

        return ($current->diagnostics['scenarios']['week'] ?? null) !== $week;
    }

    /**
     * Moves the run from one of `$from` to `$status`, with its diagnostics, under a row lock; does nothing if it is in
     * none of them, so it happens once.
     *
     * @param  array<string, mixed>  $diagnostics
     * @param  list<string>  $from
     * @return bool Whether it moved it.
     */
    private function settle(Snapshot $snapshot, string $status, array $diagnostics, array $from = [Snapshot::LONG_SCENARIOS_RUNNING]): bool
    {
        $settled = DB::transaction(function () use ($snapshot, $status, $diagnostics, $from): bool {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked === null || ! in_array($locked->long_scenarios_status, $from, true)) {
                return false;
            }
            $locked->update([
                'long_scenarios_status' => $status,
                'diagnostics' => array_merge($locked->diagnostics ?? [], ['long_scenarios' => $diagnostics]),
            ]);

            return true;
        });
        $snapshot->refresh();

        return $settled;
    }
}
