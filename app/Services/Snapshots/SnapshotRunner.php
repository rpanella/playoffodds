<?php

namespace App\Services\Snapshots;

use App\Jobs\ComputeClinch;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\GameConditional;
use App\Models\Season;
use App\Models\Snapshot;
use App\Models\SnapshotStanding;
use App\Models\TeamOdds;
use App\Services\SportsCrunch\SeasonSync;
use Carbon\CarbonImmutable;
use Closure;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;
use Throwable;

/**
 * One snapshot run for a season at `as_of` (02 §3): sync, build the input, skip if nothing changed,
 * store the input, run the engine, then publish in one transaction. Standings and clinch statuses depend
 * only on results and schedule, so a run whose results match an earlier snapshot copies them; otherwise
 * the clinch statuses come from their own job after the publish, and the clinching scenarios (which also
 * depend on which week is next) from another after that. A failure after the run starts marks the snapshot
 * failed and leaves the current snapshot alone.
 */
class SnapshotRunner
{
    public const TRIGGERS = ['scheduled', 'game_final', 'backfill', 'manual'];

    public function __construct(
        private readonly SeasonSync $sync,
        private readonly InputBuilder $builder,
        private readonly EngineCli $engine,
        private readonly ClinchRunner $clinch,
        private readonly ScenarioRunner $scenarios,
    ) {}

    /**
     * @param  string  $origin  live (computed now) or reconstructed (a past as_of).
     * @param  bool  $sync  Refresh the mirror from SportsCrunch first.
     */
    public function run(Season $season, CarbonImmutable $asOf, string $trigger, string $origin, ?int $sims = null, bool $sync = true): RunOutcome
    {
        // One run at a time per season, so runs can't race on the current pointer.
        $lock = Cache::lock("snapshot-season-{$season->id}", 1800);
        if (! $lock->get()) {
            throw new SnapshotLockedException("Another snapshot run for {$season->league->code} {$season->year} is in progress");
        }

        try {
            if ($sync) {
                $this->sync->sync($season->league->code, $season->year);
            }

            return $this->runLocked($season, $asOf, $trigger, $origin, $sims ?? config()->integer('snapshots.sims'));
        } finally {
            $lock->release();
        }
    }

    private function runLocked(Season $season, CarbonImmutable $asOf, string $trigger, string $origin, int $sims): RunOutcome
    {
        $id = strtolower((string) Str::ulid());
        $attributes = [
            'id' => $id,
            'league_id' => $season->league_id,
            'season_id' => $season->id,
            'as_of' => $asOf,
            'trigger' => $trigger,
            'origin' => $origin,
            'seed' => $id,
            'sims' => $sims,
        ];

        try {
            $input = $this->builder->build($season, $asOf, $id, $sims);
            $contentHash = InputBuilder::contentHash($input);
            $engineBuild = $this->engine->build();
            $standingsHash = InputBuilder::standingsHash($input, $this->engine->standingsBuild());
            $scenariosHash = InputBuilder::scenariosHash($input, $this->engine->standingsBuild());
        } catch (Throwable $e) {
            Snapshot::create($attributes + ['status' => Snapshot::STATUS_FAILED, 'error' => $e->getMessage()]);
            throw $e;
        }

        // Skip if the latest published snapshot up to this as_of saw the same results, schedule and
        // engine, and no probability has moved by more than the tolerance since (02 §3 step 4).
        $previous = Snapshot::where('season_id', $season->id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->where('as_of', '<=', $asOf)
            ->orderByDesc('as_of')
            ->first();
        if ($previous && $previous->content_sha256 === $contentHash && $previous->engine_build === $engineBuild) {
            $previousInput = InputBuilder::stored($previous);
            if ($previousInput !== null && InputBuilder::maxProbabilityChange($previousInput, $input) <= config()->float('snapshots.skip_tolerance')) {
                return new RunOutcome(null, false, $previous);
            }
        }

        $json = InputBuilder::json($input);
        $path = "snapshots/{$season->league->code}/{$season->year}/{$id}.json.gz";
        $snapshot = Snapshot::create($attributes + [
            'status' => Snapshot::STATUS_RUNNING,
            'input_path' => $path,
            'input_sha256' => hash('sha256', $json),
            'content_sha256' => $contentHash,
            'results_sha256' => InputBuilder::resultsHash($input),
            'standings_sha256' => $standingsHash,
            'scenarios_sha256' => $scenariosHash,
            'engine_build' => $engineBuild,
        ]);

        try {
            $gzipped = gzencode($json, 9);
            if ($gzipped === false) {
                throw new SnapshotException('Could not compress the snapshot input');
            }
            Storage::disk(config()->string('snapshots.disk'))->put($path, $gzipped);
            $sim = $this->engine->simulate($input);
            $same = $this->sameStandings($snapshot);
            $standings = $same === null ? $this->engine->standings($input) : null;
            $current = $this->publish($snapshot, $season, $input, $sim, $standings, $same, $this->sameScenarios($snapshot));
        } catch (Throwable $e) {
            $snapshot->update(['status' => Snapshot::STATUS_FAILED, 'error' => $e->getMessage()]);
            throw $e;
        }

        // After the commit, so the job sees the published snapshot. The odds are out either way: if the queue is
        // down, `snapshot:clinch` queues the search on its next pass.
        if ($snapshot->clinch_status === Snapshot::CLINCH_PENDING) {
            try {
                ComputeClinch::dispatch($snapshot->id);
            } catch (Throwable $e) {
                report($e);
            }
        }
        // With the statuses copied, the scenarios can start now; otherwise the clinch job queues them.
        ScenarioRunner::queueIfReady($snapshot);

        return new RunOutcome($snapshot, $current);
    }

    /**
     * For a snapshot waiting on its clinch statuses: the latest earlier one with statuses, if this one's results only
     * add to its results under the same engine build, so that everything it proved still holds (pages show it
     * meanwhile). Otherwise none: after a corrected score or a schedule change, pages show no claim until the search
     * finishes.
     *
     * @param  array<string, mixed>  $input
     */
    private function clinchFallback(Snapshot $snapshot, array $input): ?string
    {
        $earlier = Snapshot::where('season_id', $snapshot->season_id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->where('clinch_status', Snapshot::CLINCH_DONE)
            ->where('as_of', '<=', $snapshot->as_of)
            ->whereKeyNot($snapshot->id)
            ->orderByDesc('as_of')
            ->first();
        if ($earlier === null || $earlier->engine_build !== $snapshot->engine_build) {
            return null;
        }
        $earlierInput = InputBuilder::stored($earlier);

        return $earlierInput !== null && InputBuilder::extendsResults($earlierInput, $input) ? $earlier->id : null;
    }

    /**
     * An earlier published snapshot with the same results and schedule, to copy standings (and clinch statuses,
     * if written) from: one with its clinch statuses first, then the latest.
     */
    private function sameStandings(Snapshot $snapshot): ?Snapshot
    {
        return Snapshot::where('season_id', $snapshot->season_id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->where('standings_sha256', $snapshot->standings_sha256)
            ->orderByRaw('clinch_status = ? desc', [Snapshot::CLINCH_DONE])
            ->orderByDesc('as_of')
            ->first();
    }

    /** An earlier snapshot with the same results, schedule and weeks whose clinching scenarios are written, to copy. */
    private function sameScenarios(Snapshot $snapshot): ?Snapshot
    {
        return Snapshot::where('season_id', $snapshot->season_id)
            ->where('scenarios_sha256', $snapshot->scenarios_sha256)
            ->where('scenarios_status', Snapshot::SCENARIOS_DONE)
            ->orderByDesc('as_of')
            ->first();
    }

    /**
     * Writes the results and, when this is the newest snapshot, makes it current (02 §3 step 7). Standings come
     * from the run (`$standings`) or are copied from `$same`, as are its clinch statuses if it has them; otherwise
     * a snapshot that becomes current waits for the clinch job, and one that doesn't skips it (history pages don't
     * show clinch statuses). Likewise its clinching scenarios, copied from `$sameScenarios` or left to their job.
     *
     * @param  array<string, mixed>  $input
     * @param  array<string, mixed>  $sim
     * @param  array<string, mixed>|null  $standings  Null when copied from `$same`.
     */
    private function publish(Snapshot $snapshot, Season $season, array $input, array $sim, ?array $standings, ?Snapshot $same, ?Snapshot $sameScenarios): bool
    {
        $seasonTeamId = InputBuilder::seasonTeamIdResolver($season);

        return DB::transaction(function () use ($snapshot, $season, $input, $sim, $standings, $same, $sameScenarios, $seasonTeamId): bool {
            foreach ($sim['teams'] as $teamId => $odds) {
                TeamOdds::create([
                    'snapshot_id' => $snapshot->id,
                    'season_team_id' => $seasonTeamId($teamId),
                    'p_playoffs' => $odds['p_playoffs'],
                    'p_division' => $odds['p_division'],
                    'p_top_seed' => $odds['p_seed'][0],
                    'p_champion' => $odds['p_round']['champion'],
                    'p_seed' => $odds['p_seed'],
                    'p_round' => $odds['p_round'],
                    'wins_mean' => $odds['wins']['mean'],
                    'wins_p10' => $odds['wins']['p10'],
                    'wins_p50' => $odds['wins']['p50'],
                    'wins_p90' => $odds['wins']['p90'],
                    'wins_hist' => $odds['wins']['hist'],
                ]);
            }
            if ($standings === null) {
                foreach (SnapshotStanding::where('snapshot_id', $same?->id)->get() as $row) {
                    $copy = $row->replicate();
                    $copy->snapshot_id = $snapshot->id;
                    $copy->save();
                }
            }
            foreach ($standings['teams'] ?? [] as $t) {
                SnapshotStanding::create([
                    'snapshot_id' => $snapshot->id,
                    'season_team_id' => $seasonTeamId($t['id']),
                    'wins' => $t['record']['w'],
                    'losses' => $t['record']['l'],
                    'ties' => $t['record']['t'],
                    'win_pct' => $t['pct'],
                    'division_rank' => $t['division_rank'],
                    'conference_rank' => $t['conference_rank'],
                    'seed' => $t['seed'],
                    'extras' => [
                        'division_record' => $t['division_record'],
                        'conference_record' => $t['conference_record'],
                        'points_for' => $t['points_for'],
                        'points_against' => $t['points_against'],
                        'division_winner' => $t['division_winner'],
                    ],
                ]);
            }

            // A backfilled snapshot older than the current one is published but doesn't become current.
            $current = CurrentSnapshot::with('snapshot')->find($season->id);
            $becomesCurrent = $current === null || ! $current->snapshot->as_of->gt($snapshot->as_of);

            $clinch = $same !== null && $same->clinch_status === Snapshot::CLINCH_DONE ? $this->clinch->copy($same, $snapshot) : null;
            $pending = $clinch === null && $becomesCurrent;
            $scenarios = $sameScenarios !== null ? $this->scenarios->copy($sameScenarios, $snapshot) : null;
            $snapshot->update([
                'status' => Snapshot::STATUS_PUBLISHED,
                'clinch_status' => $clinch !== null ? Snapshot::CLINCH_DONE : ($pending ? Snapshot::CLINCH_PENDING : Snapshot::CLINCH_SKIPPED),
                'clinch_fallback_id' => $pending ? $this->clinchFallback($snapshot, $input) : null,
                'scenarios_status' => $scenarios !== null ? Snapshot::SCENARIOS_DONE : ($becomesCurrent ? Snapshot::SCENARIOS_PENDING : Snapshot::SCENARIOS_SKIPPED),
                'engine_version' => $sim['engine_version'],
                'standings_version' => $sim['standings_version'],
                'rules_id' => $sim['rules_id'],
                'runtime_ms' => $sim['runtime_ms'],
                'diagnostics' => $sim['diagnostics'] + [
                    'standings_unresolved' => $standings['unresolved'] ?? $same?->diagnostics['standings_unresolved'] ?? [],
                ] + ($clinch !== null ? ['clinch' => $clinch] : []) + ($scenarios !== null ? ['scenarios' => $scenarios] : []),
                'published_at' => now(),
            ]);

            if (! $becomesCurrent) {
                return false;
            }
            CurrentSnapshot::updateOrCreate(['season_id' => $season->id], ['snapshot_id' => $snapshot->id]);
            $this->writeConditionals($snapshot, $season, $sim['conditionals'] ?? [], $seasonTeamId);

            // The current snapshot's game probabilities, for pages that show them (02 §2).
            foreach ($input['games'] as $g) {
                if ($g['status'] === 'scheduled') {
                    Game::where('sc_game_id', (int) Str::after($g['id'], 'sc-'))->update([
                        'p_home' => $g['p_home'],
                        'p_source' => $g['p_source'],
                        'odds_snapshot_id' => $snapshot->id,
                    ]);
                }
            }

            return true;
        });
    }

    /**
     * The current snapshot's odds by each remaining game's result (features/13 §2), as counts per game and team. Only
     * the latest few current snapshots keep theirs: pages read the current one's, and history keeps only team odds.
     *
     * @param  array<string, array{sims: array{int, int, int}, teams: array<string, array<string, array{int, int, int}>>}>  $conditionals
     * @param  Closure(string): int  $seasonTeamId
     */
    private function writeConditionals(Snapshot $snapshot, Season $season, array $conditionals, Closure $seasonTeamId): void
    {
        $gameIds = Game::where('season_id', $season->id)->pluck('id', 'sc_game_id');
        $rows = [];
        foreach ($conditionals as $engineGameId => $game) {
            $gameId = $gameIds[(int) Str::after($engineGameId, 'sc-')]
                ?? throw new SnapshotException("Engine output names game {$engineGameId}, which isn't in the season");
            foreach ($game['teams'] as $teamId => $counts) {
                $row = ['snapshot_id' => $snapshot->id, 'game_id' => $gameId, 'season_team_id' => $seasonTeamId($teamId)];
                foreach (['sims' => $game['sims']] + $counts as $count => $byResult) {
                    [$row["{$count}_home"], $row["{$count}_away"], $row["{$count}_tie"]] = $byResult;
                }
                $rows[] = $row;
            }
        }
        foreach (array_chunk($rows, 500) as $chunk) {
            GameConditional::insert($chunk);
        }

        // The latest published snapshots, those with no games left among them, and always this one (it may share its
        // as_of with earlier ones). IDs are ULIDs, so they break ties in the order the runs started.
        $keep = Snapshot::where('season_id', $season->id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->orderByDesc('as_of')
            ->orderByDesc('id')
            ->limit(GameConditional::KEEP_SNAPSHOTS)
            ->pluck('id')
            ->push($snapshot->id);
        GameConditional::whereIn('snapshot_id', Snapshot::where('season_id', $season->id)->select('id'))
            ->whereNotIn('snapshot_id', $keep)
            ->delete();
    }
}
