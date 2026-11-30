<?php

namespace App\Services\Snapshots;

use App\Models\Snapshot;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;

/**
 * A snapshot's scenarios output as the engine wrote it, gzipped beside its input (D86): the scenarios job's
 * (`REGULAR`) and the week's long run's (`LONG`), so a later run can start from their lists. The engine reads them
 * itself, so a long run's output, tens of megabytes as PHP arrays, is never decoded here. The standings build that
 * made each is in the snapshot's diagnostics, and one from another build is never handed on: its ways were proved by
 * another engine.
 */
class ScenarioOutputs
{
    public const REGULAR = 'scenarios';

    public const LONG = 'scenarios-long';

    /** Where the snapshot's output of `$kind` is kept, beside its input, on the snapshots disk. */
    public static function path(Snapshot $snapshot, string $kind): ?string
    {
        return $snapshot->input_path === null ? null : Str::replaceLast('.json.gz', ".{$kind}.json.gz", $snapshot->input_path);
    }

    /**
     * Keeps the output (the engine's JSON) of `$kind` for the snapshot: written beside it first, then moved into place,
     * so a failed write leaves the one before whole. Throws if it can't be kept.
     */
    public static function put(Snapshot $snapshot, string $kind, string $json): void
    {
        $path = self::path($snapshot, $kind) ?? throw new SnapshotException("Snapshot {$snapshot->id} has no input path to keep its scenarios beside");
        $gzipped = gzencode($json, 6);
        if ($gzipped === false) {
            throw new SnapshotException('Could not compress the scenarios output');
        }
        $disk = Storage::disk(config()->string('snapshots.disk'));
        if (! $disk->put("{$path}.tmp", $gzipped) || ! $disk->move("{$path}.tmp", $path)) {
            throw new SnapshotException("Could not keep the scenarios output at {$path}");
        }
    }

    /**
     * The file holding the snapshot's output of `$kind`, if it has one that `$standingsBuild` made (as its diagnostics
     * record) and the engine hasn't rejected, for the engine to read.
     */
    public static function file(Snapshot $snapshot, string $kind, string $standingsBuild): ?string
    {
        $path = self::path($snapshot, $kind);
        $recorded = $snapshot->diagnostics[self::key($kind)] ?? [];
        $disk = Storage::disk(config()->string('snapshots.disk'));
        $usable = ($recorded['standings_build'] ?? null) === $standingsBuild && ! isset($recorded['rejected']);

        return $path !== null && $usable && $disk->exists($path) ? $disk->path($path) : null;
    }

    /**
     * Marks the snapshot's output of `$kind` rejected, so it isn't handed on again: the engine couldn't use it (its file
     * unreadable, say). A later computation of it records it afresh.
     */
    public static function reject(Snapshot $snapshot, string $kind, string $reason): void
    {
        DB::transaction(function () use ($snapshot, $kind, $reason): void {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked !== null) {
                $diagnostics = $locked->diagnostics ?? [];
                $diagnostics[self::key($kind)] = ($diagnostics[self::key($kind)] ?? []) + ['rejected' => $reason];
                $locked->update(['diagnostics' => $diagnostics]);
            }
        });
        $snapshot->refresh();
    }

    /** The snapshot diagnostics that record the output of `$kind`. */
    private static function key(string $kind): string
    {
        return $kind === self::LONG ? 'long_scenarios' : 'scenarios';
    }
}
