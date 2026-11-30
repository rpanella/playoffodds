<?php

namespace App\Services\Snapshots;

use App\Jobs\ComputeScenarios;
use App\Jobs\RefreshScenarios;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\Snapshot;
use Closure;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;
use Throwable;

/**
 * A published snapshot's clinching scenarios (features/14 §5), written after its clinch statuses (02 §3 step 9):
 * copied from a snapshot with the same results, schedule and weeks when one has them, skipped once a newer
 * snapshot with other ones is out, else computed by the standings tool from the stored input and the statuses
 * (targets already settled get none). Like the statuses (ClinchRunner), every outcome is set under a row lock and
 * only from `pending`, so a late or repeated job can't undo another's result.
 *
 * Each computation starts from the season's latest lists whose results this one only adds to (D86): their ways still
 * decide, so the engine takes them as decided and searches the rest. A list the job leaves incomplete gets the week's
 * long run (LongScenarioRunner), and once that is done the current snapshot's lists are computed again from it.
 */
class ScenarioRunner
{
    public function __construct(private readonly EngineCli $engine) {}

    /**
     * Queues the scenarios job for a snapshot whose clinch statuses are settled and whose scenarios are pending. If
     * the queue is down, `snapshot:clinch` queues it on its next pass.
     */
    public static function queueIfReady(Snapshot $snapshot): void
    {
        if ($snapshot->scenarios_status !== Snapshot::SCENARIOS_PENDING || ! in_array($snapshot->clinch_status, [Snapshot::CLINCH_DONE, Snapshot::CLINCH_SKIPPED], true)) {
            return;
        }
        try {
            ComputeScenarios::dispatch($snapshot->id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /**
     * Settles a pending snapshot's scenarios. A failed one is tried again (its job was retried, `queue:retry`); one
     * still waiting for its clinch statuses is left pending (the clinch job queues it); any other does nothing.
     */
    public function run(Snapshot $snapshot): void
    {
        Snapshot::whereKey($snapshot->id)->where('scenarios_status', Snapshot::SCENARIOS_FAILED)->update(['scenarios_status' => Snapshot::SCENARIOS_PENDING]);
        $snapshot->refresh();
        if ($snapshot->scenarios_status !== Snapshot::SCENARIOS_PENDING) {
            return;
        }

        $done = $this->doneWithSameScenarios($snapshot);
        if ($done !== null) {
            $this->settle($snapshot, Snapshot::SCENARIOS_DONE, fn (): array => $this->copy($done, $snapshot));

            return;
        }

        // Pages show the newest snapshot's scenarios, so these would never be shown.
        if ($this->superseded($snapshot)) {
            $this->settle($snapshot, Snapshot::SCENARIOS_SKIPPED, fn (): array => ['skipped' => 'newer results are out']);

            return;
        }
        if ($snapshot->clinch_status === Snapshot::CLINCH_SKIPPED) {
            $this->settle($snapshot, Snapshot::SCENARIOS_SKIPPED, fn (): array => ['skipped' => 'the clinch statuses were skipped']);

            return;
        }
        if ($snapshot->clinch_status !== Snapshot::CLINCH_DONE) {
            return;
        }

        $input = InputBuilder::stored($snapshot)
            ?? throw new SnapshotException("Snapshot {$snapshot->id} has no stored input for the clinching scenarios");
        // A deploy since the publish installed another standings tool (see ClinchRunner).
        $build = $this->engine->standingsBuild();
        if (InputBuilder::scenariosHash($input, $build) !== $snapshot->scenarios_sha256) {
            $this->settle($snapshot, Snapshot::SCENARIOS_SKIPPED, fn (): array => ['skipped' => 'the standings tool changed since the publish']);

            return;
        }

        $output = $this->compute($snapshot, $input, $build);
        $this->settle($snapshot, Snapshot::SCENARIOS_DONE, fn (): array => $this->write($snapshot, $output));
        // A long run that finished while this one ran, or the week's first one.
        $this->refreshIfBehind($snapshot);
        LongScenarioRunner::queueIfWanted($snapshot);
    }

    /**
     * Queues the current snapshot's scenarios to be computed again (`RefreshScenarios`) when the week's long run it
     * would now start from isn't the one its lists started from (D86): one that finished while they were computed, say.
     * Asked after each computation, when a long run finishes, and by `snapshot:clinch`, so the handoff never depends on
     * which finished first. A refresh records the run it started from, so it happens once.
     */
    public function refreshIfBehind(Snapshot $snapshot): void
    {
        $snapshot->refresh();
        $diagnostics = $snapshot->diagnostics['scenarios'] ?? [];
        if ($snapshot->scenarios_status !== Snapshot::SCENARIOS_DONE || ! CurrentSnapshot::where('snapshot_id', $snapshot->id)->exists()) {
            return;
        }
        $input = InputBuilder::stored($snapshot);
        $build = $this->engine->standingsBuild();
        if ($input === null || InputBuilder::scenariosHash($input, $build) !== $snapshot->scenarios_sha256) {
            return;
        }
        $long = $this->longSource($snapshot, $input, $build);
        if ($long === null || $long->id === ($diagnostics['long_from'] ?? null) || ($long->diagnostics['long_scenarios']['week'] ?? null) !== ($diagnostics['week'] ?? null)) {
            return;
        }
        try {
            RefreshScenarios::dispatch($snapshot->id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /**
     * Computes a snapshot's scenarios again once the week's long run is done (D86), starting from its lists, and puts
     * them in place of the ones it has, in one transaction, so pages see one set or the other. Only for a snapshot
     * whose scenarios are done, and computed with the standings tool installed now.
     */
    public function refresh(Snapshot $snapshot): void
    {
        $snapshot->refresh();
        $input = $snapshot->scenarios_status === Snapshot::SCENARIOS_DONE ? InputBuilder::stored($snapshot) : null;
        $build = $this->engine->standingsBuild();
        if ($input === null || InputBuilder::scenariosHash($input, $build) !== $snapshot->scenarios_sha256) {
            return;
        }
        $output = $this->compute($snapshot, $input, $build);
        $refreshed = DB::transaction(function () use ($snapshot, $output): bool {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked?->scenarios_status !== Snapshot::SCENARIOS_DONE) {
                return false;
            }
            ClinchScenario::where('snapshot_id', $snapshot->id)->delete();
            $diagnostics = $this->write($snapshot, $output) + ['refreshed_at' => now()->toIso8601String()];
            $locked->update(['diagnostics' => array_merge($locked->diagnostics ?? [], ['scenarios' => $diagnostics])]);

            return true;
        });
        $snapshot->refresh();
        if ($refreshed) {
            SolverReproof::queueIfNeeded($snapshot);
        }
    }

    /**
     * The earlier runs a run of the snapshot's scenarios starts from (D86), as the files the engine reads: the season's
     * latest long run, and the latest scenarios job's output, the snapshot's own included, each made by this standings
     * build, on results this input only adds to. The engine checks that again, and leaves out a run that doesn't
     * qualify.
     *
     * @param  array<string, mixed>  $input
     * @return list<array{id: string, input_file: string, output_file: string}>
     */
    public function earlier(Snapshot $snapshot, array $input, string $build): array
    {
        return array_values(array_map(fn (array $source): array => array_intersect_key($source, ['id' => 1, 'input_file' => 1, 'output_file' => 1]), $this->sources($snapshot, $input, $build)));
    }

    /**
     * What the engine said of the earlier runs it was given (D86): a run it couldn't use, though chosen here, is
     * marked so it isn't chosen again (its file unreadable, say), and the long run it used, if any, is returned.
     *
     * @param  array<string, array{snapshot: Snapshot, id: string, input_file: string, output_file: string}>  $sources
     * @param  array<string, mixed>  $output
     */
    private function acknowledge(array $sources, array $output): ?string
    {
        $reports = collect($output['earlier'] ?? [])->keyBy('id');
        $longFrom = null;
        foreach ($sources as $kind => $source) {
            $report = $reports->get($source['id']);
            if (($report['used'] ?? false) === true) {
                $longFrom = $kind === ScenarioOutputs::LONG ? $source['snapshot']->id : $longFrom;
            } elseif ($report !== null) {
                ScenarioOutputs::reject($source['snapshot'], $kind, (string) ($report['reason'] ?? 'not used'));
            }
        }

        return $longFrom;
    }

    /**
     * The season's latest long run whose lists a run of the snapshot's scenarios would start from now (D86), if any.
     *
     * @param  array<string, mixed>  $input
     */
    public function longSource(Snapshot $snapshot, array $input, string $build): ?Snapshot
    {
        return $this->sources($snapshot, $input, $build)[ScenarioOutputs::LONG]['snapshot'] ?? null;
    }

    /**
     * Per kind (`ScenarioOutputs`), the latest earlier run a run of the snapshot's scenarios can start from (see
     * `earlier`), with the snapshot it belongs to.
     *
     * @param  array<string, mixed>  $input
     * @return array<string, array{snapshot: Snapshot, id: string, input_file: string, output_file: string}>
     */
    private function sources(Snapshot $snapshot, array $input, string $build): array
    {
        if (! config()->boolean('snapshots.scenarios.carry')) {
            return [];
        }
        $before = fn (): Builder => Snapshot::where('season_id', $snapshot->season_id)->where('as_of', '<=', $snapshot->as_of)->orderByDesc('as_of');
        $found = [];
        foreach ([
            [ScenarioOutputs::LONG, $before()->where('long_scenarios_status', Snapshot::LONG_SCENARIOS_DONE)],
            [ScenarioOutputs::REGULAR, $before()->where('scenarios_status', Snapshot::SCENARIOS_DONE)],
        ] as [$kind, $query]) {
            foreach ($query->limit(5)->get() as $source) {
                $output = ScenarioOutputs::file($source, $kind, $build);
                $sourceInput = $output === null ? null : InputBuilder::stored($source);
                if ($sourceInput !== null && InputBuilder::extendsResults($sourceInput, $input)) {
                    $found[$kind] = ['snapshot' => $source, 'id' => "{$source->id}:{$kind}", 'input_file' => Storage::disk(config()->string('snapshots.disk'))->path($source->input_path), 'output_file' => $output];
                    break;
                }
            }
        }

        return $found;
    }

    /**
     * The snapshot's clinch statuses as the engine names teams.
     *
     * @return list<array{team: string, target: string, status: string}>
     */
    public function statuses(Snapshot $snapshot): array
    {
        $teamIds = InputBuilder::engineTeamIds($snapshot->season);

        return ClinchStatus::where('snapshot_id', $snapshot->id)->get()
            ->map(fn (ClinchStatus $c): array => ['team' => $teamIds[$c->season_team_id], 'target' => $c->target, 'status' => $c->status])
            ->values()->all();
    }

    /**
     * Runs the engine on the snapshot's input with its statuses, starting from the earlier runs, and keeps the output
     * beside the input for the runs after it.
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    private function compute(Snapshot $snapshot, array $input, string $build): array
    {
        $sources = $this->sources($snapshot, $input, $build);
        $earlier = array_values(array_map(fn (array $source): array => array_intersect_key($source, ['id' => 1, 'input_file' => 1, 'output_file' => 1]), $sources));
        $output = $this->engine->scenarios($input + ['clinch_statuses' => $this->statuses($snapshot)] + ($earlier === [] ? [] : ['earlier_scenarios' => $earlier]));
        $longFrom = $this->acknowledge($sources, $output);
        // Kept only for later runs to start from: if it can't be kept, they start from an older one.
        $kept = true;
        try {
            ScenarioOutputs::put($snapshot, ScenarioOutputs::REGULAR, InputBuilder::json($output));
        } catch (SnapshotException $e) {
            report($e);
            $kept = false;
        }

        return $output + ['standings_build' => $kept ? $build : null, 'long_from' => $longFrom];
    }

    /**
     * Writes the output's lists for the snapshot, with game and team IDs mapped to local ones, and returns its
     * scenario diagnostics.
     *
     * @param  array<string, mixed>  $output
     * @return array<string, mixed>
     */
    private function write(Snapshot $snapshot, array $output): array
    {
        $seasonTeamId = InputBuilder::seasonTeamIdResolver($snapshot->season);
        $gameId = $this->gameIdResolver($snapshot, $output['games']);
        foreach ($output['scenarios'] as $sc) {
            ClinchScenario::create([
                'snapshot_id' => $snapshot->id,
                'season_team_id' => $seasonTeamId($sc['team']),
                'target' => $sc['target'],
                'outcome' => $sc['outcome'],
                'week' => $output['week'],
                'complete' => $sc['complete'],
                'by_solver' => $sc['by_solver'] ?? false,
                'alternatives' => array_map(fn (array $alternative): array => array_map(fn (array $c): array => [
                    'game_id' => $gameId($c['game']),
                    'results' => $c['results'],
                    'season_team_id' => $seasonTeamId($c['team']),
                    'result' => $c['result'],
                ], $alternative), $sc['alternatives']),
                'method_version' => $output['method'],
            ]);
        }

        return [
            'method' => $output['method'],
            'week' => $output['week'],
            // The week before's last games still to play, carried into this week's scenarios.
            'carried' => array_map($gameId, $output['carried'] ?? []),
            'runtime_ms' => $output['runtime_ms'],
            'lists' => count($output['scenarios']),
            'incomplete' => count(array_filter($output['scenarios'], fn (array $sc): bool => ! $sc['complete'])),
            'solver' => $output['solver'] ?? false,
            'by_solver' => count(array_filter($output['scenarios'], fn (array $sc): bool => $sc['by_solver'] ?? false)),
            // The earlier runs it started from (D86): as of when, whether used (or why not), and the ways carried in.
            'earlier' => $output['earlier'] ?? [],
            // The tool that made it: its output, kept beside the input, is handed on only to runs by the same one.
            'standings_build' => $output['standings_build'] ?? null,
            // The week's long run it started from, if any.
            'long_from' => $output['long_from'] ?? null,
        ];
    }

    /**
     * Copies `$from`'s scenarios to `$to` and returns `$to`'s scenario diagnostics. The caller marks `$to` done.
     *
     * @return array<string, mixed>
     */
    public function copy(Snapshot $from, Snapshot $to): array
    {
        foreach (ClinchScenario::where('snapshot_id', $from->id)->get() as $row) {
            $copy = $row->replicate();
            $copy->snapshot_id = $to->id;
            $copy->save();
        }

        return array_merge($from->diagnostics['scenarios'] ?? [], ['copied_from' => $from->id]);
    }

    /** Skips a pending snapshot that is no longer current, unless it was settled meanwhile or is current after all. */
    public function skipObsolete(Snapshot $snapshot): void
    {
        $this->settle($snapshot, Snapshot::SCENARIOS_SKIPPED, fn (): array => ['skipped' => 'no longer current'], unlessCurrent: true);
    }

    /** Marks the job's snapshot failed, unless it was settled meanwhile; pages show no scenarios for it. */
    public function fail(string $snapshotId, string $error): void
    {
        $snapshot = Snapshot::find($snapshotId);
        if ($snapshot !== null) {
            $this->settle($snapshot, Snapshot::SCENARIOS_FAILED, fn (): array => ['error' => $error]);
        }
    }

    /**
     * Maps the output's game IDs ("sc-123") to the season's games.
     *
     * @param  list<string>  $ids
     * @return Closure(string): int
     */
    private function gameIdResolver(Snapshot $snapshot, array $ids): Closure
    {
        $games = Game::where('season_id', $snapshot->season_id)
            ->whereIn('sc_game_id', array_map(fn (string $id): int => (int) Str::after($id, 'sc-'), $ids))
            ->pluck('id', 'sc_game_id');

        return fn (string $id): int => $games[(int) Str::after($id, 'sc-')]
            ?? throw new SnapshotException("Scenario output names game {$id}, which isn't this week's");
    }

    /**
     * Moves the snapshot's scenarios from pending to `$status`, with `$write` (which writes any rows) giving the
     * scenario diagnostics. Does nothing if they're no longer pending, so it happens once, or with `$unlessCurrent`,
     * if it's the current snapshot.
     *
     * @param  Closure(): array<string, mixed>  $write
     */
    private function settle(Snapshot $snapshot, string $status, Closure $write, bool $unlessCurrent = false): void
    {
        DB::transaction(function () use ($snapshot, $status, $write, $unlessCurrent): void {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked?->scenarios_status !== Snapshot::SCENARIOS_PENDING) {
                return;
            }
            // Checked here, not by the caller: a run may have made it current since the caller looked (it sets
            // the pointer in the same transaction that leaves this pending, so after the row lock both show).
            if ($unlessCurrent && CurrentSnapshot::where('snapshot_id', $snapshot->id)->sharedLock()->exists()) {
                return;
            }
            $locked->update([
                'scenarios_status' => $status,
                'diagnostics' => array_merge($locked->diagnostics ?? [], ['scenarios' => $write()]),
            ]);
        });
        $snapshot->refresh();
    }

    /** The latest other snapshot with the same results, schedule and weeks whose scenarios are written. */
    private function doneWithSameScenarios(Snapshot $snapshot): ?Snapshot
    {
        if ($snapshot->scenarios_sha256 === null) {
            return null;
        }

        return Snapshot::where('season_id', $snapshot->season_id)
            ->where('scenarios_sha256', $snapshot->scenarios_sha256)
            ->where('scenarios_status', Snapshot::SCENARIOS_DONE)
            ->whereKeyNot($snapshot->id)
            ->orderByDesc('as_of')
            ->first();
    }

    /** A newer published snapshot with other results, schedule or weeks exists. */
    private function superseded(Snapshot $snapshot): bool
    {
        return Snapshot::where('season_id', $snapshot->season_id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->where('as_of', '>', $snapshot->as_of)
            ->where(fn (Builder $q): Builder => $q->whereNull('scenarios_sha256')->orWhere('scenarios_sha256', '!=', $snapshot->scenarios_sha256))
            ->exists();
    }
}
