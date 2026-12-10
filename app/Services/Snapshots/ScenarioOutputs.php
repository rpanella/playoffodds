<?php

namespace App\Services\Snapshots;

use App\Models\Season;
use App\Models\Snapshot;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;
use Throwable;

/**
 * A snapshot's scenarios output as the engine wrote it, gzipped beside its input (D86): the scenarios job's
 * (`REGULAR`) and the week's long run's (`LONG`), so a later run can start from their lists. The engine reads them
 * itself, so a long run's output, tens of megabytes as PHP arrays, is never decoded here.
 *
 * Each output is written to a path of its own, and is the snapshot's only once the snapshot's diagnostics record it
 * (what `put` returns), which whoever made it does in the transaction that writes what else the output gives. So a
 * run whose lists are refused leaves the snapshot with the output it had.
 *
 * The record names the standings build that made the output, and one from another build is never handed on: its ways
 * were proved by another engine. It also names the season's carry epoch the run began in
 * (`Season::scenario_carry_epoch`). That goes up whenever a search contradicts a claim that rests on the solver
 * (`voidSeason`), and from then on nothing kept before is handed on, whichever run made the claim and whatever that
 * run started from.
 */
class ScenarioOutputs
{
    public const REGULAR = 'scenarios';

    public const LONG = 'scenarios-long';

    /**
     * Writes an output (the engine's JSON) of `$kind` for the snapshot, made by `$standingsBuild` in a run that
     * began in the season's carry epoch `$epoch`, and returns what the snapshot's diagnostics have to record for it
     * to be the snapshot's. Throws if it can't be written.
     *
     * @return array{output_path: string, standings_build: string, carry_epoch: int}
     */
    public static function put(Snapshot $snapshot, string $kind, string $json, string $standingsBuild, int $epoch): array
    {
        if ($snapshot->input_path === null) {
            throw new SnapshotException("Snapshot {$snapshot->id} has no input path to keep its scenarios beside");
        }
        $gzipped = gzencode($json, 6);
        if ($gzipped === false) {
            throw new SnapshotException('Could not compress the scenarios output');
        }
        $path = Str::replaceLast('.json.gz', ".{$kind}.".Str::lower((string) Str::ulid()).'.json.gz', $snapshot->input_path);
        if (! Storage::disk(config()->string('snapshots.disk'))->put($path, $gzipped)) {
            self::discard($path);
            throw new SnapshotException("Could not keep the scenarios output at {$path}");
        }

        return ['output_path' => $path, 'standings_build' => $standingsBuild, 'carry_epoch' => $epoch];
    }

    /**
     * The file holding the snapshot's output of `$kind`, for the engine to read, if the snapshot records one that
     * `$standingsBuild` made, that the engine hasn't rejected, and that was kept in the season's carry epoch as it
     * is now (or `$epoch`, for a caller that has read it).
     */
    public static function file(Snapshot $snapshot, string $kind, string $standingsBuild, ?int $epoch = null): ?string
    {
        $recorded = $snapshot->diagnostics[self::key($kind)] ?? [];
        $path = $recorded['output_path'] ?? null;
        if (! is_string($path) || ($recorded['standings_build'] ?? null) !== $standingsBuild || isset($recorded['rejected'])) {
            return null;
        }
        if (($recorded['carry_epoch'] ?? null) !== ($epoch ?? self::epoch($snapshot))) {
            return null;
        }
        $disk = Storage::disk(config()->string('snapshots.disk'));

        return $disk->exists($path) ? $disk->path($path) : null;
    }

    /** Where the output of `$kind` that the snapshot records is kept, on the snapshots disk. */
    public static function recorded(Snapshot $snapshot, string $kind): ?string
    {
        $path = $snapshot->diagnostics[self::key($kind)]['output_path'] ?? null;

        return is_string($path) ? $path : null;
    }

    /** Deletes an output that no snapshot records: one whose lists weren't written, or that another took the place of. */
    public static function discard(?string $path): void
    {
        if ($path === null) {
            return;
        }
        try {
            Storage::disk(config()->string('snapshots.disk'))->delete($path);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /**
     * Marks the snapshot's output of `$kind` rejected, so it isn't handed on again: the engine couldn't use it (its
     * file unreadable, say). With `$path`, only if that is still the output the snapshot records: the one the engine
     * was given may have been replaced since. A later computation records its output afresh.
     */
    public static function reject(Snapshot $snapshot, string $kind, string $reason, ?string $path = null): void
    {
        DB::transaction(function () use ($snapshot, $kind, $reason, $path): void {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked === null || ($path !== null && self::recorded($locked, $kind) !== $path)) {
                return;
            }
            $diagnostics = $locked->diagnostics ?? [];
            $diagnostics[self::key($kind)] = ($diagnostics[self::key($kind)] ?? []) + ['rejected' => $reason];
            $locked->update(['diagnostics' => $diagnostics]);
        });
        $snapshot->refresh();
    }

    /** The carry epoch of the snapshot's season as it is now. */
    public static function epoch(Snapshot $snapshot): int
    {
        return (int) Season::whereKey($snapshot->season_id)->value('scenario_carry_epoch');
    }

    /**
     * A search contradicted a claim of the snapshot that rests on the solver: no output kept for its season so far
     * is handed on, nor one of a run that is under way. Called in the transaction that records the contradiction.
     */
    public static function voidSeason(Snapshot $snapshot): void
    {
        Season::whereKey($snapshot->season_id)->increment('scenario_carry_epoch');
    }

    /** The snapshot diagnostics that record the output of `$kind`. */
    private static function key(string $kind): string
    {
        return $kind === self::LONG ? 'long_scenarios' : 'scenarios';
    }
}
