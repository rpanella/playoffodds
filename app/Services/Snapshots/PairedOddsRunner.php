<?php

namespace App\Services\Snapshots;

use App\Jobs\ComputePairedOdds;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\GameConditional;
use App\Models\GamePairedOdds;
use App\Models\Snapshot;
use App\Services\Site\GameOdds;
use Illuminate\Support\Facades\DB;
use Throwable;

/**
 * Paired runs for the current snapshot's games this week (features/13 §2, D88): each game forced both ways on the same
 * sims of the snapshot's input, so a swing is measured from the sims where the game changes something. Pages use them
 * for this week's games in place of the run's counts once they're written.
 */
class PairedOddsRunner
{
    public function __construct(private readonly EngineCli $engine, private readonly GameOdds $gameOdds) {}

    /** Queues the runs for a snapshot that just became current. A failure to queue leaves pages on the counts. */
    public static function queue(Snapshot $snapshot): void
    {
        if (! config()->boolean('snapshots.paired.enabled')) {
            return;
        }
        try {
            ComputePairedOdds::dispatch($snapshot->id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /**
     * Runs and writes them, unless the snapshot is no longer current (pages read only the current one's), already has
     * them, or has no games this week.
     */
    public function run(Snapshot $snapshot): void
    {
        if (! $this->isCurrent($snapshot) || GamePairedOdds::where('snapshot_id', $snapshot->id)->exists()) {
            return;
        }
        $games = $this->gameOdds->thisWeek($snapshot)->keyBy(fn (Game $g): string => "sc-{$g->sc_game_id}");
        if ($games->isEmpty()) {
            return;
        }
        $input = InputBuilder::stored($snapshot)
            ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input to run paired games from");
        $output = $this->engine->paired($input, array_values($games->keys()->all()), config()->integer('snapshots.paired.sims'));

        $seasonTeamId = InputBuilder::seasonTeamIdResolver($snapshot->season);
        $rows = [];
        foreach ($output['games'] as $engineGameId => $game) {
            $gameModel = $games[$engineGameId] ?? throw new SnapshotException("Paired output names game {$engineGameId}, which wasn't asked for");
            foreach ($game['teams'] as $teamId => $counts) {
                $row = ['snapshot_id' => $snapshot->id, 'game_id' => $gameModel->id, 'season_team_id' => $seasonTeamId($teamId), 'sims' => $output['sims']];
                foreach (GameConditional::TARGETS as $target) {
                    [$row["{$target}_home"], $row["{$target}_away"], $row["{$target}_discordant"]] = $counts[$target];
                }
                $rows[] = $row;
            }
        }

        DB::transaction(function () use ($snapshot, $rows, $output, $games): void {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            // Checked again under the lock: another delivery of the job may have written them while this one ran.
            if ($locked === null || ! $this->isCurrent($locked) || GamePairedOdds::where('snapshot_id', $locked->id)->exists()) {
                return;
            }
            foreach (array_chunk($rows, 500) as $chunk) {
                GamePairedOdds::insert($chunk);
            }
            GameConditional::prune($locked);
            $locked->update(['diagnostics' => array_merge($locked->diagnostics ?? [], [
                'paired' => ['sims' => $output['sims'], 'games' => $games->count(), 'runtime_ms' => $output['runtime_ms']],
            ])]);
        });
    }

    private function isCurrent(Snapshot $snapshot): bool
    {
        return CurrentSnapshot::where('season_id', $snapshot->season_id)->where('snapshot_id', $snapshot->id)->exists();
    }
}
