<?php

namespace App\Services\Snapshots;

use App\Jobs\ComputeScenarios;
use App\Jobs\RefreshScenarios;
use App\Models\ClinchContradiction;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\Snapshot;
use Closure;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Support\Arr;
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
 *
 * A way that rests on the engine's solver is written with the rest and is pending: pages show nothing of it until a
 * search has proved it (`SolverReproof`, `ClinchScenario::shownAlternatives`). The same holds for a status, so a
 * clinch or an elimination that is still pending goes to the engine as alive, and its lists are computed.
 *
 * A list the engine was asked for and didn't write (it reports a fault of its own in it) is written without a way
 * and not complete, so pages say that it couldn't be worked out, not that nothing can happen. An output is refused
 * whole when what it says doesn't hold together (`write`), and a run that wasn't made by the build it was started
 * under isn't used at all (`compute`).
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

        $computed = $this->compute($snapshot, $input, $build);
        $this->recording($computed, fn (): bool => $this->settle($snapshot, Snapshot::SCENARIOS_DONE, fn (): array => $this->write($snapshot, $computed)));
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
        if (! $this->behind($snapshot)) {
            return;
        }
        try {
            RefreshScenarios::dispatch($snapshot->id);
        } catch (Throwable $e) {
            report($e);
        }
    }

    /**
     * Whether the snapshot is the current one and the week's long run it would now start from isn't the one its lists
     * started from (`refreshIfBehind`): its lists are about to be computed again, and the rows it has replaced.
     */
    public function behind(Snapshot $snapshot): bool
    {
        $snapshot->refresh();
        $diagnostics = $snapshot->diagnostics['scenarios'] ?? [];
        if ($snapshot->scenarios_status !== Snapshot::SCENARIOS_DONE || ! CurrentSnapshot::where('snapshot_id', $snapshot->id)->exists()) {
            return false;
        }
        $input = InputBuilder::stored($snapshot);
        $build = $this->engine->standingsBuild();
        if ($input === null || InputBuilder::scenariosHash($input, $build) !== $snapshot->scenarios_sha256) {
            return false;
        }
        $long = $this->longSource($snapshot, $input, $build);

        return $long !== null && $long->id !== ($diagnostics['long_from'] ?? null) && ($long->diagnostics['long_scenarios']['week'] ?? null) === ($diagnostics['week'] ?? null);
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
        $computed = $this->compute($snapshot, $input, $build);
        $before = null;
        $refreshed = $this->recording($computed, function () use ($snapshot, $computed, &$before): bool {
            return DB::transaction(function () use ($snapshot, $computed, &$before): bool {
                $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
                if ($locked?->scenarios_status !== Snapshot::SCENARIOS_DONE) {
                    return false;
                }
                $before = ScenarioOutputs::recorded($locked, ScenarioOutputs::REGULAR);
                ClinchScenario::where('snapshot_id', $snapshot->id)->delete();
                $diagnostics = $this->write($snapshot, $computed) + ['refreshed_at' => now()->toIso8601String()];
                $locked->update(['diagnostics' => array_merge($locked->diagnostics ?? [], ['scenarios' => $diagnostics])]);

                return true;
            });
        });
        $snapshot->refresh();
        if ($refreshed) {
            // The output the lists before were written from: the snapshot records the new one in its place.
            ScenarioOutputs::discard($before);
            SolverReproof::queueIfNeeded($snapshot);
        }
    }

    /**
     * The earlier runs a run of the snapshot's scenarios starts from (D86), as the files the engine reads: the season's
     * latest long run, and the latest scenarios job's output, the snapshot's own included, each made by this standings
     * build, on results this input only adds to. The engine checks that again, and leaves out a run that doesn't
     * qualify.
     *
     * `$epoch` is the season's carry epoch (`ScenarioOutputs`) for a caller that has read it, as one that keeps an
     * output of its own has to before it chooses what to start from.
     *
     * @param  array<string, mixed>  $input
     * @return list<array{id: string, input_file: string, output_file: string}>
     */
    public function earlier(Snapshot $snapshot, array $input, string $build, ?int $epoch = null): array
    {
        return array_values(array_map(fn (array $source): array => array_intersect_key($source, ['id' => 1, 'input_file' => 1, 'output_file' => 1]), $this->sources($snapshot, $input, $build, $epoch)));
    }

    /**
     * What the engine said of the earlier runs it was given (D86): a run it couldn't use, though chosen here, is
     * marked so it isn't chosen again (its file unreadable, say), and the long run it used, if any, is returned.
     *
     * @param  array<string, array{snapshot: Snapshot, id: string, input_file: string, output_file: string, output_path: string}>  $sources
     * @param  array<string, mixed>  $output
     */
    private function acknowledge(array $sources, array $output): ?string
    {
        /** @var list<array{id?: string, used?: bool, reason?: string}> $earlier */
        $earlier = $output['earlier'] ?? [];
        $reports = collect($earlier)->keyBy('id');
        $longFrom = null;
        foreach ($sources as $kind => $source) {
            $report = $reports->get($source['id']);
            if (($report['used'] ?? false) === true) {
                $longFrom = $kind === ScenarioOutputs::LONG ? $source['snapshot']->id : $longFrom;
            } elseif ($report !== null) {
                ScenarioOutputs::reject($source['snapshot'], $kind, (string) ($report['reason'] ?? 'not used'), $source['output_path']);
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
     * @return array<string, array{snapshot: Snapshot, id: string, input_file: string, output_file: string, output_path: string}>
     */
    private function sources(Snapshot $snapshot, array $input, string $build, ?int $epoch = null): array
    {
        if (! config()->boolean('snapshots.scenarios.carry')) {
            return [];
        }
        $epoch ??= ScenarioOutputs::epoch($snapshot);
        $before = fn (): Builder => Snapshot::where('season_id', $snapshot->season_id)->where('as_of', '<=', $snapshot->as_of)->orderByDesc('as_of');
        $found = [];
        foreach ([
            [ScenarioOutputs::LONG, $before()->where('long_scenarios_status', Snapshot::LONG_SCENARIOS_DONE)],
            [ScenarioOutputs::REGULAR, $before()->where('scenarios_status', Snapshot::SCENARIOS_DONE)],
        ] as [$kind, $query]) {
            foreach ($query->limit(5)->get() as $source) {
                $output = ScenarioOutputs::file($source, $kind, $build, $epoch);
                $sourceInput = $output === null ? null : InputBuilder::stored($source);
                if ($sourceInput !== null && InputBuilder::extendsResults($sourceInput, $input)) {
                    $found[$kind] = [
                        'snapshot' => $source,
                        'id' => "{$source->id}:{$kind}",
                        'input_file' => Storage::disk(config()->string('snapshots.disk'))->path($source->input_path),
                        'output_file' => $output,
                        'output_path' => (string) ScenarioOutputs::recorded($source, $kind),
                    ];
                    break;
                }
            }
        }

        return $found;
    }

    /**
     * The snapshot's clinch statuses as the engine names teams, each as it counts now (`ClinchStatus::shownStatus`):
     * a clinch or an elimination that waits for its proof is alive, so the engine lists its ways.
     *
     * @return list<array{team: string, target: string, status: string}>
     */
    public function statuses(Snapshot $snapshot): array
    {
        $teamIds = InputBuilder::engineTeamIds($snapshot->season);

        return array_values(ClinchStatus::where('snapshot_id', $snapshot->id)->get()
            ->map(fn (ClinchStatus $c): array => ['team' => $teamIds[$c->season_team_id], 'target' => $c->target, 'status' => $c->shownStatus()])
            ->all());
    }

    /**
     * Runs the engine on the snapshot's input with its statuses, starting from the earlier runs, and writes the
     * output beside the input for the runs after it. What the engine answered (`output`) comes back apart from what
     * is known here without it, which the caller needs when it writes the lists (`write`): the output's file
     * (`kept`), the long run it started from, and what the engine was asked (`asked`).
     *
     * @param  array<string, mixed>  $input
     * @return array{output: array<string, mixed>, kept: array{output_path: string, standings_build: string, carry_epoch: int}|null, long_from: string|null, asked: array{open_games: list<string>, lists: list<array{team: string, target: string, outcome: string}>}}
     */
    private function compute(Snapshot $snapshot, array $input, string $build): array
    {
        // Read before anything is chosen to start from: a contradiction found from here on leaves this run's
        // output behind it, as it does the outputs the run started from.
        $epoch = ScenarioOutputs::epoch($snapshot);
        $sources = $this->sources($snapshot, $input, $build, $epoch);
        $earlier = array_values(array_map(fn (array $source): array => array_intersect_key($source, ['id' => 1, 'input_file' => 1, 'output_file' => 1]), $sources));
        $statuses = $this->statuses($snapshot);
        $output = $this->engine->scenarios($input + ['clinch_statuses' => $statuses] + ($earlier === [] ? [] : ['earlier_scenarios' => $earlier]));
        // Before anything the run says is taken: its word on the earlier runs, its lists, its output.
        if (! $this->engine->madeBy($build, ($output['solver'] ?? false) === true)) {
            throw new SnapshotException("The scenarios run of snapshot {$snapshot->id} wasn't made by the standings build it was started under (the engine or its solver changed while it ran); nothing of it is used");
        }
        // Nor an answer to another input than this snapshot's: lists that are right for other results are wrong
        // here, and nothing in them shows it. The engine names the input an output was made from.
        if (($output['input_digest'] ?? null) !== $this->engine->inputDigest($input)) {
            throw new SnapshotException("The scenarios run of snapshot {$snapshot->id} answers another input than the snapshot's (the output names another input digest); nothing of it is used");
        }
        // A list the engine contradicted itself on, or whose work failed: it isn't among the lists, and is a bug.
        foreach ($output['faults'] ?? [] as $fault) {
            report(new SnapshotException("The standings engine reports a fault in the scenarios of snapshot {$snapshot->id}: {$fault}"));
        }
        $longFrom = $this->acknowledge($sources, $output);
        // Kept only for later runs to start from: if it can't be kept, they start from an older one.
        $kept = null;
        try {
            $kept = ScenarioOutputs::put($snapshot, ScenarioOutputs::REGULAR, InputBuilder::json($output), $build, $epoch);
        } catch (SnapshotException $e) {
            report($e);
        }

        // What a team can clinch under the season's rules, as the clinch run that gave the statuses had it. The one
        // set of rules there is has all three; a snapshot whose clinch run didn't say is held to those. A target
        // that a status names is one, whatever was recorded.
        $targets = $snapshot->diagnostics['clinch']['targets'] ?? null;
        $targets = is_array($targets) && $targets !== [] ? $targets : ['playoffs', 'division', 'top_seed'];
        $targets = array_values(array_unique([...array_values($targets), ...array_column($statuses, 'target')]));

        return ['output' => $output, 'kept' => $kept, 'long_from' => $longFrom, 'asked' => self::asked($input, $statuses, $targets)];
    }

    /**
     * What the engine was asked, from the input, the statuses that went to it and the season's targets, and from
     * nothing it answered: the games still to play, and the lists it has to write. Those are both lists (clinch,
     * eliminate) of every team and target, while a game is still to play, but for the claims that went to it as
     * settled; a claim without a status is open to the engine, whether one status is missing or a target's all.
     *
     * @param  array<string, mixed>  $input
     * @param  list<array{team: string, target: string, status: string}>  $statuses
     * @param  list<string>  $targets
     * @return array{open_games: list<string>, lists: list<array{team: string, target: string, outcome: string}>}
     */
    private static function asked(array $input, array $statuses, array $targets): array
    {
        $open = array_column(array_filter($input['games'], fn (array $game): bool => $game['status'] === 'scheduled' && ($game['season_type'] ?? 'regular') === 'regular'), 'id');
        $settled = [];
        foreach ($statuses as $status) {
            $settled["{$status['team']} {$status['target']}"] = $status['status'] !== ClinchStatus::ALIVE;
        }
        $lists = [];
        foreach ($open === [] ? [] : $input['teams'] as $team) {
            foreach ($targets as $target) {
                foreach (($settled["{$team['id']} {$target}"] ?? false) ? [] : [ClinchScenario::CLINCH, ClinchScenario::ELIMINATE] as $outcome) {
                    $lists[] = ['team' => $team['id'], 'target' => $target, 'outcome' => $outcome];
                }
            }
        }

        return ['open_games' => $open, 'lists' => $lists];
    }

    /**
     * Has `$write` write the lists of a computed output, which records the output's file with them, and says whether
     * it did. A file that ends up unrecorded, because the lists were refused or were no longer wanted, is deleted.
     *
     * @param  array{kept: array{output_path: string}|null}  $computed
     * @param  Closure(): bool  $write
     */
    private function recording(array $computed, Closure $write): bool
    {
        try {
            $written = $write();
        } catch (Throwable $e) {
            ScenarioOutputs::discard($computed['kept']['output_path'] ?? null);

            throw $e;
        }
        if (! $written) {
            ScenarioOutputs::discard($computed['kept']['output_path'] ?? null);
        }

        return $written;
    }

    /**
     * Writes the lists of a computed output (`compute`) for the snapshot, with game and team IDs mapped to local
     * ones, and returns its scenario diagnostics, which record the output's file. An output that doesn't hold
     * together, or doesn't fit what was asked, is refused whole, with nothing written: no week or no games while
     * games are still to play, a game that isn't one of those, a condition worded otherwise than its results
     * (`condition`), two conditions on one game in a way, two lists for one claim, a way given twice in a list, or a
     * list whose word on what rests on the solver contradicts itself (`proofFields`).
     *
     * A list the engine was asked for (`asked`) and didn't write gets a row without a way that isn't complete. The
     * engine writes every list it is asked for, so one is missing only when the engine reports a fault of its own in
     * it; without the row, pages would say that nothing can happen.
     *
     * @param  array{output: array<string, mixed>, kept: array{output_path: string, standings_build: string, carry_epoch: int}|null, long_from: string|null, asked: array{open_games: list<string>, lists: list<array{team: string, target: string, outcome: string}>}}  $computed
     * @return array<string, mixed>
     */
    private function write(Snapshot $snapshot, array $computed): array
    {
        ['output' => $output, 'asked' => $asked] = $computed;
        $toPlay = count($asked['open_games']);
        if ($toPlay > 0 && ($output['week'] === null || $output['games'] === [])) {
            throw new SnapshotException("Scenario output names no week or no games, though {$toPlay} games are still to play");
        }
        if (array_diff([...$output['games'], ...($output['carried'] ?? [])], $asked['open_games']) !== []) {
            throw new SnapshotException('Scenario output names a game that is not one still to play');
        }
        $seasonTeamId = InputBuilder::seasonTeamIdResolver($snapshot->season);
        $game = $this->gameResolver($snapshot, $output['games']);
        $gameId = fn (string $id): int => $game($id)->id;
        $ways = fn (array $ways): array => array_map(function (array $way) use ($game, $seasonTeamId): array {
            /** @var list<array{game: string, results: list<string>, team: string, result: string}> $way */
            $conditions = array_map(fn (array $c): array => self::condition($c, $game($c['game']), $seasonTeamId($c['team'])), $way);
            // One condition a game: two on one game would read as both holding, which no result can.
            if (count(array_unique(array_column($conditions, 'game_id'))) !== count($conditions)) {
                throw new SnapshotException('Scenario output has a way with two conditions on one game');
            }

            return $conditions;
        }, $ways);
        $written = [];
        foreach ($output['scenarios'] as $sc) {
            $key = "{$sc['team']} {$sc['target']} {$sc['outcome']}";
            if (isset($written[$key])) {
                throw new SnapshotException("Scenario output has two lists for {$key}");
            }
            $written[$key] = true;
            ['by_solver' => $bySolver, 'flags' => $flags, 'kept' => $kept] = self::proofFields($sc, $key);
            // Every way is read, and the first are kept with the row: as many as a page shows. They are the
            // engine's first (the fewest conditions first), the ways a search proved before those that rest on the
            // solver, so that what a page shows while those wait is as much as it can be.
            $all = $ways($sc['alternatives']);
            $first = array_keys($all);
            usort($first, fn (int $a, int $b): int => [$flags[$a] ?? false, $a] <=> [$flags[$b] ?? false, $b]);
            $first = array_slice($first, 0, max(1, config()->integer('snapshots.scenarios.ways')));
            $keptWays = $bySolver ? array_values($ways($kept)) : null;
            // Each way once: one given twice would be shown twice, or counted as two.
            foreach ([$all, $keptWays ?? []] as $given) {
                $values = array_map(ClinchScenario::wayKey(...), $given);
                if (count(array_unique($values)) !== count($values)) {
                    throw new SnapshotException("Scenario output has a list for {$key} with a way given twice");
                }
            }
            ClinchScenario::create([
                'snapshot_id' => $snapshot->id,
                'season_team_id' => $seasonTeamId($sc['team']),
                'target' => $sc['target'],
                'outcome' => $sc['outcome'],
                'week' => $output['week'],
                'complete' => $sc['complete'],
                'by_solver' => $bySolver,
                'alternatives' => array_map(fn (int $way): array => $all[$way], $first),
                'ways_total' => count($all),
                'ways_proven' => count($all) - count(array_filter($flags)),
                // What rests on the solver is pending until a search has proved the kept ways (`SolverReproof`).
                'ways_by_solver' => $bySolver ? array_map(fn (int $way): bool => $flags[$way], $first) : null,
                'solver_kept' => $keptWays,
                'kept_reproof' => $bySolver ? array_fill(0, count($kept), null) : null,
                'kept_written' => $keptWays === null ? null : self::keptWritten($keptWays, array_values(array_intersect_key($all, array_filter($flags)))),
                'method_version' => $output['method'],
            ]);
        }
        $missing = [];
        foreach ($asked['lists'] as $list) {
            $key = "{$list['team']} {$list['target']} {$list['outcome']}";
            if (isset($written[$key])) {
                continue;
            }
            $missing[] = $key;
            ClinchScenario::create([
                'snapshot_id' => $snapshot->id,
                'season_team_id' => $seasonTeamId($list['team']),
                'target' => $list['target'],
                'outcome' => $list['outcome'],
                'week' => $output['week'],
                'complete' => false,
                'by_solver' => false,
                'alternatives' => [],
                'ways_total' => 0,
                'ways_proven' => 0,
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
            // Lists the engine left out because of a fault of its own (reported when the run came back), and the
            // lists it was asked for and didn't write, which are written without a way.
            'faults' => $output['faults'] ?? [],
            'missing' => $missing,
            // The earlier runs it started from (D86): as of when, whether used (or why not), and the ways carried in.
            'earlier' => $output['earlier'] ?? [],
            // Its output, kept beside the input: where, the tool that made it (it is handed on only to runs by the
            // same one) and the season's carry epoch its run began in (`ScenarioOutputs`). Without one, null.
            'standings_build' => $computed['kept']['standings_build'] ?? null,
            'output_path' => $computed['kept']['output_path'] ?? null,
            'carry_epoch' => $computed['kept']['carry_epoch'] ?? null,
            // The week's long run it started from, if any.
            'long_from' => $computed['long_from'],
        ];
    }

    /**
     * What a list of the output says about resting on the solver, held against itself: `by_solver` says that some
     * way does, `ways_by_solver` which, and `solver_kept` names the ways a search has to prove before those are
     * shown. A list that says a way rests on the solver in one place and not in another is refused: read one way
     * it would be shown at once, read the other it is pending. And a list that isn't complete writes the ways it
     * holds as they are, so its ways to prove are its flagged ways and no others: with others, a search would
     * confirm one way and the page show another.
     *
     * A complete list writes the ways that follow from the ones it holds (the merge), and whether its flagged ways
     * do follow from its ways to prove is not looked at here: that takes the engine's cover test, which the engine
     * runs on every list it writes and reads (`fullset::check_proof_records`).
     *
     * @param  array<string, mixed>  $list
     * @return array{by_solver: bool, flags: list<bool>, kept: list<list<array<string, mixed>>>}
     */
    private static function proofFields(array $list, string $key): array
    {
        $bySolver = $list['by_solver'] ?? false;
        $flags = $list['ways_by_solver'] ?? [];
        $kept = $list['solver_kept'] ?? [];
        $wellFormed = is_bool($bySolver) && is_array($flags) && array_is_list($flags) && is_array($kept) && array_is_list($kept)
            && $flags === array_filter($flags, is_bool(...));
        $consistent = $wellFormed && ($bySolver
            // A flag for each way, some way flagged, and a way to prove.
            ? count($flags) === count($list['alternatives']) && in_array(true, $flags, true) && $kept !== []
            : ! in_array(true, $flags, true) && $kept === []);
        if ($consistent && $bySolver && ($list['complete'] ?? null) !== true) {
            // A way as a value: the order of its games and of a game's results says nothing.
            $ways = function (array $ways): array {
                $values = array_map(function (array $way): string {
                    $byGame = [];
                    foreach ($way as $condition) {
                        if (isset($byGame[$condition['game']])) {
                            throw new SnapshotException('Scenario output has a way with two conditions on one game');
                        }
                        $results = array_values($condition['results']);
                        sort($results);
                        $byGame[$condition['game']] = $results;
                    }
                    ksort($byGame);

                    return json_encode($byGame, JSON_THROW_ON_ERROR);
                }, $ways);
                sort($values);

                return array_values(array_unique($values));
            };
            $consistent = $ways(array_values(array_intersect_key($list['alternatives'], array_filter($flags)))) === $ways($kept);
        }
        if (! $consistent) {
            throw new SnapshotException("Scenario output has a list for {$key} that contradicts itself on which of its ways rest on the solver");
        }

        /**
         * @var list<bool> $flags
         * @var list<list<array<string, mixed>>> $kept
         */
        return ['by_solver' => $bySolver === true, 'flags' => $flags, 'kept' => $kept];
    }

    /**
     * Per kept way, whether it is one of the list's ways that rest on the solver, as written: the same games with
     * the same results (no way is given twice, `write`). A search that confirms such a kept way has proved that way
     * of the list, which is then shown (`ClinchScenario::shownAlternatives`).
     *
     * @param  list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>  $kept
     * @param  list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>  $flagged
     * @return list<bool>
     */
    private static function keptWritten(array $kept, array $flagged): array
    {
        $written = array_fill_keys(array_map(ClinchScenario::wayKey(...), $flagged), true);

        return array_map(fn (array $way): bool => isset($written[ClinchScenario::wayKey($way)]), $kept);
    }

    /**
     * Copies `$from`'s scenarios to `$to` and returns `$to`'s scenario diagnostics. The caller marks `$to` done. The
     * output the lists were written from stays `$from`'s: `$to` has none of its own for a later run to start from.
     *
     * With the lists go the completions on record against a clinch or an elimination (`ClinchContradiction`): a list
     * one of them stands against shows nothing, in the copy as in the snapshot it was found for, and the team's status
     * doesn't stand there either. `$to` may have its statuses from another snapshot than `$from`, which had no such
     * completion.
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
        foreach (ClinchContradiction::where('snapshot_id', $from->id)->whereIn('question', ['clinched', 'eliminated'])->get() as $against) {
            $copy = $against->replicate();
            $copy->snapshot_id = $to->id;
            $copy->save();
        }
        SolverReproof::withdrawDisprovedStatuses($to->id);

        return array_merge(Arr::except($from->diagnostics['scenarios'] ?? [], ['standings_build', 'output_path', 'carry_epoch', 'rejected']), ['copied_from' => $from->id]);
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
     * @return Closure(string): Game
     */
    private function gameResolver(Snapshot $snapshot, array $ids): Closure
    {
        $games = Game::where('season_id', $snapshot->season_id)
            ->whereIn('sc_game_id', array_map(fn (string $id): int => (int) Str::after($id, 'sc-'), $ids))
            ->get(['id', 'sc_game_id', 'home_season_team_id', 'away_season_team_id'])
            ->keyBy('sc_game_id');

        return fn (string $id): Game => $games[(int) Str::after($id, 'sc-')]
            ?? throw new SnapshotException("Scenario output names game {$id}, which isn't this week's");
    }

    /**
     * One condition of a way as it is stored: the game, the results that meet it, and the same worded from a team's
     * side. The engine writes both; the search reads the results and pages print the wording, so here the two are held
     * against each other, and a condition whose wording says anything but its results is refused.
     *
     * @param  array{game: string, results: list<string>, team: string, result: string}  $condition
     * @return array{game_id: int, results: list<string>, season_team_id: int, result: string}
     */
    private static function condition(array $condition, Game $game, int $seasonTeamId): array
    {
        [$own, $other] = match ($seasonTeamId) {
            $game->home_season_team_id => ['home', 'away'],
            $game->away_season_team_id => ['away', 'home'],
            default => throw new SnapshotException("Scenario output words a condition on game {$condition['game']} from the side of {$condition['team']}, which doesn't play in it"),
        };
        $worded = match ($condition['result']) {
            'win' => [$own],
            'loss' => [$other],
            'tie' => ['tie'],
            'win_or_tie' => [$own, 'tie'],
            'loss_or_tie' => [$other, 'tie'],
            'win_or_loss' => ['home', 'away'],
            default => [],
        };
        $results = $condition['results'];
        sort($results);
        sort($worded);
        // As lists, so a result given twice is refused as well: the engine writes each once.
        if ($results === [] || $results !== $worded) {
            throw new SnapshotException("Scenario output words a condition on game {$condition['game']} as \"{$condition['team']} {$condition['result']}\", which isn't what its results say (".implode(', ', $condition['results']).')');
        }

        return ['game_id' => $game->id, 'results' => $condition['results'], 'season_team_id' => $seasonTeamId, 'result' => $condition['result']];
    }

    /**
     * Moves the snapshot's scenarios from pending to `$status`, with `$write` (which writes any rows) giving the
     * scenario diagnostics. Does nothing if they're no longer pending, so it happens once, or with `$unlessCurrent`,
     * if it's the current snapshot.
     *
     * @param  Closure(): array<string, mixed>  $write
     * @return bool Whether it moved them.
     */
    private function settle(Snapshot $snapshot, string $status, Closure $write, bool $unlessCurrent = false): bool
    {
        $settled = DB::transaction(function () use ($snapshot, $status, $write, $unlessCurrent): bool {
            $locked = Snapshot::whereKey($snapshot->id)->lockForUpdate()->first();
            if ($locked?->scenarios_status !== Snapshot::SCENARIOS_PENDING) {
                return false;
            }
            // Checked here, not by the caller: a run may have made it current since the caller looked (it sets
            // the pointer in the same transaction that leaves this pending, so after the row lock both show).
            if ($unlessCurrent && CurrentSnapshot::where('snapshot_id', $snapshot->id)->sharedLock()->exists()) {
                return false;
            }
            $locked->update([
                'scenarios_status' => $status,
                'diagnostics' => array_merge($locked->diagnostics ?? [], ['scenarios' => $write()]),
            ]);

            return true;
        });
        $snapshot->refresh();

        return $settled;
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
