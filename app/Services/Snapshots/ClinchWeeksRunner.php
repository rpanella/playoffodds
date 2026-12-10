<?php

namespace App\Services\Snapshots;

use App\Jobs\ComputeClinchWeeks;
use App\Models\ClinchWeekOdds;
use App\Models\CurrentSnapshot;
use App\Models\Snapshot;
use App\Services\Site\GameOdds;
use Illuminate\Support\Facades\DB;
use Throwable;

/**
 * When each team clinches (features/14 §9, D89): the current snapshot's first sims replayed by the engine, each team's
 * claims searched week by week. A job per season, run after the odds are out and on a queue of its own: it takes
 * minutes, so it covers whichever snapshot is current when it starts, and one queued while it runs covers the next.
 */
class ClinchWeeksRunner
{
    public function __construct(private readonly EngineCli $engine) {}

    /** The shortest run worth queueing. */
    public const MIN_TOTAL_MS = 30_000;

    /**
     * Queues a run for the snapshot's season, after a publish that made it current, with its time limit. A failure to
     * queue waits for the next; a queue whose `retry_after` leaves no room for a run is reported instead.
     */
    public static function queue(Snapshot $snapshot): void
    {
        if (! config()->boolean('snapshots.clinch_weeks.enabled')) {
            return;
        }
        try {
            $totalMs = self::totalMs() ?? throw new SnapshotException("The queue connection's retry_after is too short for a clinch weeks run");
            ComputeClinchWeeks::dispatch($snapshot->season_id, $totalMs);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /**
     * The run's time limit: the configured one, or less so the job ends within its queue connection's `retry_after`
     * (for a failover connection, the shortest of those it sends to), after which another worker would be handed the
     * same job. Null when that leaves under `MIN_TOTAL_MS`.
     */
    public static function totalMs(): ?int
    {
        $configured = config()->integer('snapshots.clinch_weeks.total_ms');
        $connection = config('queue.connections.'.config()->string('queue.default'));
        $connections = is_array($connection) && ($connection['driver'] ?? null) === 'failover'
            ? array_map(fn (string $name): mixed => config("queue.connections.{$name}"), $connection['connections'] ?? [])
            : [$connection];
        $retryAfters = array_filter(array_map(fn (mixed $c): mixed => is_array($c) ? ($c['retry_after'] ?? null) : null, $connections), is_numeric(...));
        if ($retryAfters === []) {
            return $configured; // a connection that never hands a job out again (sync)
        }
        $limit = ((int) min($retryAfters) - ComputeClinchWeeks::MARGIN_SECONDS - 30) * 1000;

        return $limit < self::MIN_TOTAL_MS ? null : min($configured, $limit);
    }

    /**
     * Runs the season's current snapshot for up to `$totalMs` (the configured limit by default) and writes its counts,
     * unless it has run already. The snapshot's diagnostics (`clinch_weeks`) record the run, rows or not, in the same
     * transaction as its rows. A snapshot published by another engine build is left for a worker running that build
     * (false: the job hands it on), since the sims replayed must be the ones it ran.
     */
    public function run(int $seasonId, ?int $totalMs = null): bool
    {
        $snapshot = Snapshot::whereIn('id', CurrentSnapshot::where('season_id', $seasonId)->select('snapshot_id'))->first();
        if ($snapshot === null || isset($snapshot->diagnostics['clinch_weeks'])) {
            return true;
        }
        if ($this->engine->build() !== $snapshot->engine_build) {
            return false;
        }
        $input = InputBuilder::stored($snapshot)
            ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input to run clinch weeks from");
        $output = $this->engine->clinchWeeks(
            $input,
            min(config()->integer('snapshots.clinch_weeks.sims'), $snapshot->sims),
            $totalMs ?? config()->integer('snapshots.clinch_weeks.total_ms'),
            config()->integer('snapshots.clinch_weeks.search_ms'),
        );
        // None done in time (a slow start, say) isn't a run: the job's retry, or the next publish, tries again.
        if ($output['sims'] === 0 && $output['weeks'] !== []) {
            throw new SnapshotException("Clinch weeks for snapshot {$snapshot->id} finished no sim within its time limit");
        }

        $seasonTeamId = InputBuilder::seasonTeamIdResolver($snapshot->season);
        $rows = [];
        foreach ($output['teams'] as $teamId => $targets) {
            foreach ($targets as $target => $counts) {
                if (! in_array($target, ClinchWeekOdds::TARGETS, true)) {
                    throw new SnapshotException("Clinch weeks output has unknown target {$target}");
                }
                foreach ($counts as $i => $sims) {
                    if ($sims > 0) {
                        $rows[] = [
                            'snapshot_id' => $snapshot->id, 'season_team_id' => $seasonTeamId($teamId), 'target' => $target,
                            'week' => $output['weeks'][$i], 'sims' => $sims, 'run_sims' => $output['sims'],
                        ];
                    }
                }
            }
        }

        $this->write($snapshot, $rows, [
            'sims' => $output['sims'],
            'requested' => $output['requested'],
            'weeks' => $output['weeks'],
            // This week's games by the input's schedule: the week page sums the run's buckets through their week, so it
            // shows them only while the games it lists are these.
            'window_games' => self::windowGames($input),
            // By engine team ID: what was settled before any game left, and what couldn't be settled in time.
            'decided' => $output['decided'],
            'undecided' => $output['undecided'],
            'runtime_ms' => $output['runtime_ms'],
        ] + $output['diagnostics']);

        return true;
    }

    /**
     * The engine IDs of this week's games in the input (games still to play through the window's last week), sorted.
     *
     * @param  array<string, mixed>  $input
     * @return list<string>
     */
    public static function windowGames(array $input): array
    {
        $left = array_filter($input['games'], fn (array $g): bool => $g['status'] === 'scheduled');
        $week = GameOdds::windowWeek(array_values(array_map(fn (array $g): ?int => $g['week'] ?? null, $left)));
        $ids = array_values(array_map(fn (array $g): string => $g['id'], array_filter($left, fn (array $g): bool => $week !== null && ($g['week'] ?? null) !== null && $g['week'] <= $week)));
        sort($ids);

        return $ids;
    }

    /**
     * @param  list<array<string, mixed>>  $rows
     * @param  array<string, mixed>  $diagnostics
     */
    private function write(Snapshot $snapshot, array $rows, array $diagnostics): void
    {
        DB::transaction(function () use ($snapshot, $rows, $diagnostics): void {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            // Checked again under the lock: another delivery of the job may have written them while this one ran.
            if ($locked === null || isset($locked->diagnostics['clinch_weeks'])) {
                return;
            }
            foreach (array_chunk($rows, 500) as $chunk) {
                ClinchWeekOdds::insert($chunk);
            }
            ClinchWeekOdds::prune($locked->season_id);
            $locked->update(['diagnostics' => array_merge($locked->diagnostics ?? [], ['clinch_weeks' => $diagnostics])]);
        });
    }
}
