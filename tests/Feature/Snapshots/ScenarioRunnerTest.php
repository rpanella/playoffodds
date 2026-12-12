<?php

// The clinching scenarios job (features/14 §5, 02 §3 step 9) with the real engine CLI on the 2024 season with the
// last week unplayed.

use App\Jobs\ComputeClinch;
use App\Jobs\ComputeClinchWeeks;
use App\Jobs\ComputePairedOdds;
use App\Jobs\ComputeScenarios;
use App\Jobs\ReproveSolverClaims;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\Game;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Services\Site\LeagueOdds;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\InputBuilder;
use App\Services\Snapshots\ScenarioOutputs;
use App\Services\Snapshots\ScenarioRunner;
use App\Services\Snapshots\SnapshotException;
use App\Services\Snapshots\SnapshotRunner;
use Carbon\CarbonImmutable;
use Illuminate\Support\Facades\Exceptions;
use Illuminate\Support\Facades\Process;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;
use Mockery\MockInterface;

require_once __DIR__.'/helpers.php';

beforeEach(function () {
    if (! is_file(base_path('packages/cli/dist/simulate.mjs')) || ! is_file(config()->string('snapshots.engine.standings'))) {
        Process::path(base_path())->run(['node', 'packages/cli/build.mjs'])->throw();
    }
    config(['services.sportscrunch.url' => 'https://sportscrunch.test', 'services.sportscrunch.token' => 'test-token']);
    Storage::fake('local');
    $this->season = seedMirror2024(unplayed: 16);
    registerOddsFake();
    $this->asOf = CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour();
    $this->run = fn (?CarbonImmutable $at = null) => app(SnapshotRunner::class)
        ->run($this->season, $at ?? $this->asOf, 'manual', 'live', sims: 300, sync: false);
    $this->team = fn (string $abbreviation): int => SeasonTeam::whereRelation('team', 'abbreviation', $abbreviation)->value('id');
    // What the engine answers when a test answers for it: an output of week 17 with these lists.
    $this->output = fn (array $lists, array $more = []): array => $more + [
        'schema' => 'scenarios-output/1',
        'engine_version' => '0.2.0-rust',
        'rules_id' => 'nfl@2020',
        'method' => 'exact-scenarios@3',
        'league' => 'nfl',
        'season' => 2024,
        // The digest of the input it answers: that of the latest snapshot.
        'input_digest' => app(EngineCli::class)->inputDigest(InputBuilder::stored(Snapshot::orderByDesc('as_of')->firstOrFail())),
        'week' => 17,
        'games' => Game::where('week', 17)->orderBy('start_at')->orderBy('sc_game_id')->get()->map(fn (Game $g): string => "sc-{$g->sc_game_id}")->all(),
        'carried' => [],
        'scenarios' => $lists,
        'solver' => app(EngineCli::class)->identity()['solver'] !== null,
        'runtime_ms' => 12,
    ];
    // A condition on Denver's home game of the week, worded from Denver's side.
    $this->denver = function (array $results, string $result): array {
        $game = Game::where(['week' => 17, 'home_season_team_id' => ($this->team)('DEN')])->sole();

        return ['game' => "sc-{$game->sc_game_id}", 'results' => $results, 'team' => 'nfl-den', 'result' => $result];
    };
    // A list's alternatives as "ABBR result" per condition, checking each condition's game is this week's.
    $this->words = function (Snapshot $snapshot, string $abbreviation, string $target, string $outcome): array {
        $row = ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)($abbreviation), 'target' => $target, 'outcome' => $outcome])->sole();

        return array_map(fn (array $alternative): array => array_map(function (array $c): string {
            $game = Game::findOrFail($c['game_id']);
            expect($game->status)->toBe('scheduled')->and([$game->home_season_team_id, $game->away_season_team_id])->toContain($c['season_team_id']);

            return SeasonTeam::with('team')->find($c['season_team_id'])->team->abbreviation.' '.$c['result'];
        }, $alternative), $row->alternatives);
    };
});

it('writes this week\'s scenarios after the clinch statuses, for the targets still open', function () {
    // The test queue runs the clinch job at once, and it queues the scenarios.
    $snapshot = ($this->run)()->snapshot->refresh();

    expect($snapshot->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and($snapshot->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)
        ->and($snapshot->diagnostics['scenarios'])->toMatchArray(['method' => 'exact-scenarios@3', 'week' => 17, 'carried' => [], 'incomplete' => 0, 'missing' => []]);
    // As the league put the 2024 week 18 races (the helper numbers the weeks 1-17).
    expect(($this->words)($snapshot, 'DEN', 'playoffs', 'clinch'))->toBe([['DEN win_or_tie'], ['CIN loss_or_tie', 'MIA loss_or_tie']])
        ->and(($this->words)($snapshot, 'BAL', 'division', 'clinch'))->toBe([['BAL win_or_tie'], ['PIT loss_or_tie']])
        ->and(($this->words)($snapshot, 'DEN', 'playoffs', 'eliminate'))->toBe([['DEN loss', 'CIN win'], ['DEN loss', 'MIA win']]);

    // One list each way per target still alive, none for those already settled.
    $alive = ClinchStatus::where(['snapshot_id' => $snapshot->id, 'status' => 'alive'])->get();
    $rows = ClinchScenario::where('snapshot_id', $snapshot->id)->get();
    expect($rows)->toHaveCount(2 * $alive->count())
        ->and($rows->every(fn (ClinchScenario $sc): bool => $alive->contains(fn (ClinchStatus $c): bool => $c->season_team_id === $sc->season_team_id && $c->target === $sc->target)))->toBeTrue()
        ->and($rows->every(fn (ClinchScenario $sc): bool => $sc->complete && $sc->week === 17 && $sc->method_version === 'exact-scenarios@3'))->toBeTrue();
});

it('carries the last two games of a week into the next week scenarios', function () {
    // Week 16's last two games still to play.
    $lastTwo = Game::where('week', 16)->orderByDesc('start_at')->orderByDesc('sc_game_id')->limit(2)->get();
    Game::whereKey($lastTwo->modelKeys())->update(['status' => 'scheduled', 'home_score' => null, 'away_score' => null]);
    $at = CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour();

    $snapshot = ($this->run)($at)->snapshot->refresh();

    expect($snapshot->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)
        ->and($snapshot->diagnostics['scenarios']['week'])->toBe(17)
        ->and($snapshot->diagnostics['scenarios']['carried'])->toEqualCanonicalizing($lastTwo->modelKeys())
        ->and(ClinchScenario::where('snapshot_id', $snapshot->id)->pluck('week')->unique()->all())->toBe([17]);
});

it('copies the scenarios when only the odds moved', function () {
    $first = ($this->run)()->snapshot;
    fakeOdds(pHome: 0.60);
    Queue::fake();
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldNotReceive('scenarios'));

    $moved = ($this->run)($this->asOf->addMinutes(20))->snapshot->refresh();

    expect($moved->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)
        ->and($moved->scenarios_sha256)->toBe($first->scenarios_sha256)
        ->and($moved->diagnostics['scenarios'])->toMatchArray(['week' => 17, 'copied_from' => $first->id])
        // The output the lists were written from stays the first one's.
        ->and(ScenarioOutputs::recorded($moved, ScenarioOutputs::REGULAR))->toBeNull()
        ->and(ScenarioOutputs::recorded($first->refresh(), ScenarioOutputs::REGULAR))->not->toBeNull();
    // Only the jobs any publish that makes a snapshot current queues.
    expect(array_keys(Queue::pushedJobs()))->toEqualCanonicalizing([ComputePairedOdds::class, ComputeClinchWeeks::class]);
    $rows = fn (Snapshot $s) => ClinchScenario::where('snapshot_id', $s->id)->orderBy('season_team_id')->orderBy('target')->orderBy('outcome')
        ->get(['season_team_id', 'target', 'outcome', 'week', 'complete', 'alternatives', 'method_version'])->toArray();
    expect($rows($moved))->toBe($rows($first))->not->toBeEmpty();
});

it('waits for the clinch statuses, which queue the scenarios when they finish', function () {
    ($this->run)();
    Queue::fake();
    $snapshot = ($this->run)(playNextGame())->snapshot->refresh();
    expect($snapshot->clinch_status)->toBe(Snapshot::CLINCH_PENDING)->and($snapshot->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING);
    Queue::assertNotPushed(ComputeScenarios::class);

    // An early scenarios job leaves them pending.
    app(ScenarioRunner::class)->run($snapshot);
    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING);

    (new ComputeClinch($snapshot->id))->handle(app(ClinchRunner::class));
    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE);
    Queue::assertPushedOn('clinch', ComputeScenarios::class, fn (ComputeScenarios $job): bool => $job->snapshotId === $snapshot->id);

    (new ComputeScenarios($snapshot->id))->handle(app(ScenarioRunner::class));
    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)
        ->and($snapshot->diagnostics['scenarios'])->not->toHaveKey('copied_from')
        ->and(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBeGreaterThan(0);
});

it('works the scenarios out again when a game moves to another week, keeping the clinch statuses', function () {
    $first = ($this->run)()->snapshot;
    Queue::fake();
    $moved = Game::where('status', 'scheduled')->orderByDesc('start_at')->first();
    $moved->update(['week' => 18]);

    $snapshot = ($this->run)($this->asOf->addMinutes(20))->snapshot->refresh();

    expect($snapshot->standings_sha256)->toBe($first->standings_sha256)
        ->and($snapshot->scenarios_sha256)->not->toBe($first->scenarios_sha256)
        ->and($snapshot->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and($snapshot->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING);
    Queue::assertPushed(ComputeScenarios::class, fn (ComputeScenarios $job): bool => $job->snapshotId === $snapshot->id);

    app(ScenarioRunner::class)->run($snapshot);
    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)
        ->and(ClinchScenario::where('snapshot_id', $snapshot->id)->get()->flatMap(fn (ClinchScenario $sc) => array_column(array_merge(...$sc->alternatives), 'game_id')))
        ->not->toContain($moved->id);
});

it('skips scenarios that would never be shown or no longer match the tool', function (string $why) {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    match ($why) {
        'newer results are out' => ($this->run)(playNextGame()),
        'the clinch statuses were skipped' => $snapshot->update(['clinch_status' => Snapshot::CLINCH_SKIPPED]),
        'the standings tool changed' => $this->partialMock(EngineCli::class, function (MockInterface $engine): void {
            $engine->shouldReceive('standingsBuild')->andReturn('another-build');
            $engine->shouldNotReceive('scenarios');
        }),
    };

    app(ScenarioRunner::class)->run($snapshot->refresh());

    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_SKIPPED)
        ->and($snapshot->diagnostics['scenarios']['skipped'])->toContain($why)
        ->and(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe(0);
})->with(['newer results are out', 'the clinch statuses were skipped', 'the standings tool changed']);

it('marks a failed scenarios job and runs it again when retried, which a late failure can\'t undo', function () {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    $disk = Storage::disk('local');
    $stored = $disk->get($snapshot->input_path);
    $disk->put($snapshot->input_path, gzencode('{"tampered": true}'));

    $job = new ComputeScenarios($snapshot->id);
    expect(fn () => $job->handle(app(ScenarioRunner::class)))->toThrow(SnapshotException::class, 'no stored input');
    $job->failed(new SnapshotException('no stored input'));
    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_FAILED)
        ->and($snapshot->diagnostics['scenarios']['error'])->toBe('no stored input');

    $disk->put($snapshot->input_path, $stored);
    (new ComputeScenarios($snapshot->id))->handle(app(ScenarioRunner::class));
    $count = ClinchScenario::where('snapshot_id', $snapshot->id)->count();
    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)->and($count)->toBeGreaterThan(0);

    $job->failed(new SnapshotException('late'));
    (new ComputeScenarios($snapshot->id))->handle(app(ScenarioRunner::class));
    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)
        ->and(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe($count);
});

it('queues pending scenarios on the next pass once their statuses are in, and skips those no longer current', function () {
    Queue::fake();
    $old = ($this->run)()->snapshot;
    $current = ($this->run)(playNextGame())->snapshot;
    app(ClinchRunner::class)->run($current);
    Queue::fake(); // as if the dispatches were lost

    $this->artisan('snapshot:clinch')->assertSuccessful();

    expect($old->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_SKIPPED)
        ->and($current->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING);
    Queue::assertPushedTimes(ComputeScenarios::class, 1);
    Queue::assertPushed(ComputeScenarios::class, fn (ComputeScenarios $job): bool => $job->snapshotId === $current->id);
});

it('never skips the current snapshot as obsolete, though the caller saw another current one', function () {
    // snapshot:clinch reads the current pointer before it settles pending rows; a run can publish in between.
    Queue::fake();
    $current = ($this->run)()->snapshot;

    app(ClinchRunner::class)->skipObsolete($current);
    app(ScenarioRunner::class)->skipObsolete($current);

    expect($current->refresh()->clinch_status)->toBe(Snapshot::CLINCH_PENDING)
        ->and($current->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING);
});

it('writes a way that rests on the solver with the rest, pending, and asks for the lists of a team whose elimination is pending', function () {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    // An elimination that rests on the solver: until a search has confirmed it, the team counts as alive.
    $out = ClinchStatus::where(['snapshot_id' => $snapshot->id, 'status' => 'eliminated'])->with('seasonTeam.team')->orderBy('id')->firstOrFail();
    $out->update(['by_solver' => true]);
    $status = fn (string $status): array => ['team' => 'nfl-'.strtolower($out->seasonTeam->team->abbreviation), 'target' => $out->target, 'status' => $status];
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()
        ->withArgs(fn (array $input): bool => in_array($status('alive'), $input['clinch_statuses'], true))
        // Denver clinches with a win or with a tie; the tie rests on the solver, held as the wider way "win or tie".
        ->andReturn(($this->output)([[
            'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => true, 'by_solver' => true,
            'alternatives' => [[($this->denver)(['home'], 'win')], [($this->denver)(['tie'], 'tie')]],
            'ways_by_solver' => [false, true],
            'solver_kept' => [[($this->denver)(['home', 'tie'], 'win_or_tie')]],
        ]])));

    // The job, which then queues the search that proves what rests on the solver.
    (new ComputeScenarios($snapshot->id))->handle(app(ScenarioRunner::class));

    $game = Game::where(['week' => 17, 'home_season_team_id' => ($this->team)('DEN')])->sole();
    $stored = fn (array $results, string $result): array => ['game_id' => $game->id, 'results' => $results, 'season_team_id' => ($this->team)('DEN'), 'result' => $result];
    $row = ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)('DEN'), 'target' => 'playoffs', 'outcome' => 'clinch'])->sole();
    expect($row->by_solver)->toBeTrue()
        ->and($row->alternatives)->toBe([[$stored(['home'], 'win')], [$stored(['tie'], 'tie')]])
        ->and($row->ways_by_solver)->toBe([false, true])
        ->and($row->solver_kept)->toBe([[$stored(['home', 'tie'], 'win_or_tie')]])
        ->and($row->kept_reproof)->toBe([null])
        ->and($row->reproof)->toBeNull()
        // Until the kept way is proved, the list shows the way a search proved and isn't complete.
        ->and($row->shownAlternatives())->toBe([[$stored(['home'], 'win')]])
        ->and($row->shownComplete())->toBeFalse();
    Queue::assertPushed(ReproveSolverClaims::class);

    // Once a search has confirmed the elimination, it goes to the engine as it is.
    $out->update(['reproof' => 'confirmed']);
    expect(app(ScenarioRunner::class)->statuses($snapshot))->toContain($status('eliminated'));
});

it('refuses a way whose wording is not what its results say', function (array $results, string $team, string $result) {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    $condition = ['team' => $team] + ($this->denver)($results, $result);
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([[
        'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => true, 'alternatives' => [[$condition]],
    ]])));

    expect(fn () => app(ScenarioRunner::class)->run($snapshot->refresh()))->toThrow(SnapshotException::class, 'Scenario output words a condition');
    expect(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe(0)
        ->and($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING);
})->with([
    'a home win worded as the home team\'s loss' => [['home'], 'nfl-den', 'loss'],
    'a home win or tie worded as a win' => [['home', 'tie'], 'nfl-den', 'win'],
    'worded from the side of a team that does not play in the game' => [['home'], 'nfl-buf', 'win'],
    'no result at all' => [[], 'nfl-den', 'win'],
    'a result given twice' => [['home', 'home'], 'nfl-den', 'win'],
]);

it('uses nothing of a run that the build it was started under did not make', function () {
    Queue::fake();
    $first = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($first);
    app(ScenarioRunner::class)->run($first->refresh());
    $build = app(EngineCli::class)->standingsBuild();
    $kept = ScenarioOutputs::file($first->refresh(), ScenarioOutputs::REGULAR, $build);
    $snapshot = ($this->run)(playNextGame())->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    // The run says it had no solver where the build has one (or the other way round), and so that it couldn't use
    // the earlier run.
    $solver = app(EngineCli::class)->identity()['solver'] !== null;
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([], [
        'solver' => ! $solver,
        'earlier' => [['id' => "{$first->id}:scenarios", 'used' => false, 'reason' => 'made with the solver, and this run has none']],
    ])));

    expect(fn () => app(ScenarioRunner::class)->run($snapshot->refresh()))->toThrow(SnapshotException::class, "wasn't made by the standings build it was started under");

    // No lists, no output of its own, and the earlier run is still one to start from.
    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING)
        ->and(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe(0)
        ->and(collect(Storage::disk('local')->allFiles())->filter(fn (string $file): bool => str_contains($file, '.scenarios.'))->count())->toBe(1)
        ->and($first->refresh()->diagnostics['scenarios'])->not->toHaveKey('rejected')
        ->and(ScenarioOutputs::file($first, ScenarioOutputs::REGULAR, $build))->toBe($kept);
});

it('writes a list the engine reports a fault in as one that could not be worked out', function (string $target, string $statuses) {
    Queue::fake();
    Exceptions::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    // A claim without a status is open to the engine, which lists its ways like those of one that is alive: whether
    // one status is missing, or every status of a target.
    match ($statuses) {
        'as they are' => null,
        'without the claim\'s' => ClinchStatus::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)('DEN'), 'target' => $target])->delete(),
        'without the target\'s' => ClinchStatus::where(['snapshot_id' => $snapshot->id, 'target' => $target])->delete(),
    };
    // The engine's own output, without Denver's two lists for the target: it names them among its faults. What it
    // says under names the site uses for what it knows itself counts for nothing.
    $real = new EngineCli;
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturnUsing(function (array $input) use ($real, $target): array {
        $output = $real->scenarios($input);
        expect(collect($output['scenarios'])->filter(fn (array $list): bool => [$list['team'], $list['target']] === ['nfl-den', $target]))->toHaveCount(2);
        $output['scenarios'] = array_values(array_filter($output['scenarios'], fn (array $list): bool => [$list['team'], $list['target']] !== ['nfl-den', $target]));
        $output['faults'] = ["nfl-den {$target} Clinch: the work on the list panicked: no reason", "nfl-den {$target} Eliminate: the work on the list panicked: no reason"];

        return $output + ['open' => [], 'asked' => ['open_games' => [], 'lists' => []], 'kept' => ['output_path' => 'elsewhere', 'standings_build' => 'another', 'carry_epoch' => 7], 'long_from' => 'another'];
    }));

    app(ScenarioRunner::class)->run($snapshot->refresh());

    $denver = ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)('DEN'), 'target' => $target])->orderBy('outcome')->get();
    expect($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)
        ->and($snapshot->diagnostics['scenarios']['faults'])->toHaveCount(2)
        ->and($snapshot->diagnostics['scenarios']['missing'])->toBe(["nfl-den {$target} clinch", "nfl-den {$target} eliminate"])
        ->and($denver->map(fn (ClinchScenario $list): array => [$list->outcome, $list->complete, $list->alternatives, $list->by_solver])->all())
        ->toBe([['clinch', false, [], false], ['eliminate', false, [], false]])
        // The other lists are the engine's, as they are without a fault.
        ->and(($this->words)($snapshot, 'BAL', 'division', 'clinch'))->toBe([['BAL win_or_tie'], ['PIT loss_or_tie']])
        ->and($snapshot->diagnostics['scenarios'])->toMatchArray(['standings_build' => app(EngineCli::class)->standingsBuild(), 'carry_epoch' => 0, 'long_from' => null])
        ->and(ScenarioOutputs::file($snapshot, ScenarioOutputs::REGULAR, app(EngineCli::class)->standingsBuild()))->toBeFile();
    Exceptions::assertReported(fn (SnapshotException $e): bool => str_contains($e->getMessage(), 'reports a fault') && str_contains($e->getMessage(), 'no reason'));
    // Pages say that they couldn't be worked out, not that nothing can happen.
    foreach ([SeasonTeam::find(($this->team)('DEN')), null] as $team) {
        $shown = collect(app(LeagueOdds::class)->scenarios($this->season, $snapshot, $team)['lists'])
            ->filter(fn (array $list): bool => $list['team']['abbreviation'] === 'DEN' && $list['target'] === $target);
        expect($shown->map(fn (array $list): array => [$list['outcome'], $list['complete'], $list['alternatives']])->values()->all())
            ->toBe([['clinch', false, []], ['eliminate', false, []]]);
    }
})->with([
    'a claim that went to the engine as alive' => ['playoffs', 'as they are'],
    'a claim without a status' => ['playoffs', 'without the claim\'s'],
    'a target without a status for any team' => ['top_seed', 'without the target\'s'],
]);

it('refuses an output that does not fit what the engine was asked', function (Closure $reply, string $why) {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([], $reply())));

    expect(fn () => app(ScenarioRunner::class)->run($snapshot->refresh()))->toThrow(SnapshotException::class, $why);
    // Nothing is written: with no week, pages would say that the season is over.
    expect(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe(0)
        ->and($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING);
})->with([
    'no week, with games still to play' => [fn (): array => ['week' => null, 'games' => []], 'names no week or no games, though 16 games are still to play'],
    'no games, with games still to play' => [fn (): array => ['games' => []], 'names no week or no games, though 16 games are still to play'],
    'a game that has been played' => [fn (): array => ['games' => ['sc-'.Game::where('status', 'final')->value('sc_game_id')]], 'names a game that is not one still to play'],
    'an answer to another input' => [fn (): array => ['input_digest' => str_repeat('0', 64)], "answers another input than the snapshot's"],
]);

it('keeps the first ways of a list, those a search proved before those that rest on the solver, and counts the rest', function () {
    Queue::fake();
    config(['snapshots.scenarios.ways' => 4]);
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    // Five ways, each one condition on Denver's game.
    $way = fn (array $results, string $result): array => [($this->denver)($results, $result)];
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([
        [
            'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => true, 'by_solver' => true,
            'alternatives' => [$way(['tie'], 'tie'), $way(['home'], 'win'), $way(['away', 'tie'], 'loss_or_tie'), $way(['away'], 'loss'), $way(['home', 'tie'], 'win_or_tie')],
            'ways_by_solver' => [true, false, true, false, false],
            'solver_kept' => [$way(['home', 'away'], 'win_or_loss')],
        ],
        [
            'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'eliminate', 'complete' => true,
            'alternatives' => [$way(['away'], 'loss'), $way(['tie'], 'tie'), $way(['home'], 'win'), $way(['home', 'tie'], 'win_or_tie'), $way(['away', 'tie'], 'loss_or_tie')],
        ],
    ])));

    app(ScenarioRunner::class)->run($snapshot->refresh());

    $list = fn (string $outcome): ClinchScenario => ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)('DEN'), 'target' => 'playoffs', 'outcome' => $outcome])->sole();
    $results = fn (array $ways): array => array_map(fn (array $way): array => $way[0]['results'], $ways);
    // The three ways a search proved, in the engine's order, then the first of the two that rest on the solver.
    $clinch = $list('clinch');
    expect($results($clinch->alternatives))->toBe([['home'], ['away'], ['home', 'tie'], ['tie']])
        ->and($clinch->ways_by_solver)->toBe([false, false, false, true])
        ->and([$clinch->ways_total, $clinch->ways_proven])->toBe([5, 3])
        // While those two wait for their proof, a page has the three, and no more that it may count.
        ->and($results($clinch->shownAlternatives()))->toBe([['home'], ['away'], ['home', 'tie']])
        ->and($clinch->moreWays())->toBe(0)
        ->and($clinch->shownComplete())->toBeFalse();
    // Once a search has confirmed the way to prove: the four it holds, and one more.
    $clinch->update(['kept_reproof' => ['confirmed'], 'reproof' => 'confirmed']);
    expect($clinch->shownAlternatives())->toHaveCount(4)->and($clinch->moreWays())->toBe(1)->and($clinch->shownComplete())->toBeTrue();

    $eliminate = $list('eliminate');
    expect($results($eliminate->alternatives))->toBe([['away'], ['tie'], ['home'], ['home', 'tie']])
        ->and([$eliminate->ways_total, $eliminate->ways_proven, $eliminate->moreWays()])->toBe([5, 5, 1]);
    $shown = collect(app(LeagueOdds::class)->scenarios($this->season, $snapshot->refresh(), SeasonTeam::find(($this->team)('DEN')))['lists'])
        ->first(fn (array $shown): bool => $shown['target'] === 'playoffs' && $shown['outcome'] === 'eliminate');
    expect([count($shown['alternatives']), $shown['more'], $shown['complete']])->toBe([4, 1, true]);
});

it('shows a way that rests on the solver once a search has confirmed the kept way with its conditions, and counts those the row does not hold', function () {
    Queue::fake();
    config(['snapshots.scenarios.ways' => 3]);
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    // Four ways, each one condition on Denver's game; all but the win rest on the solver.
    $way = fn (array $results, string $result): array => [($this->denver)($results, $result)];
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([[
        'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => true, 'by_solver' => true,
        'alternatives' => [$way(['tie'], 'tie'), $way(['home'], 'win'), $way(['away', 'tie'], 'loss_or_tie'), $way(['away'], 'loss')],
        'ways_by_solver' => [true, false, true, true],
        // The ways to prove: two of the written ways (one with its results in another order), and one that isn't written.
        'solver_kept' => [$way(['tie', 'away'], 'loss_or_tie'), $way(['away'], 'loss'), $way(['home', 'away'], 'win_or_loss')],
    ]])));

    app(ScenarioRunner::class)->run($snapshot->refresh());

    $row = ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)('DEN'), 'target' => 'playoffs', 'outcome' => 'clinch'])->sole();
    $shown = fn (): array => [array_map(fn (array $way): array => $way[0]['results'], $row->shownAlternatives()), $row->moreWays(), $row->shownComplete()];
    // The row holds the win and the first two ways that rest on the solver, and shows the win.
    expect(array_map(fn (array $way): array => $way[0]['results'], $row->alternatives))->toBe([['home'], ['tie'], ['away', 'tie']])
        ->and($row->kept_written)->toBe([true, true, false])
        ->and($shown())->toBe([[['home']], 0, false]);

    // A search confirms "loss or tie": that way is shown, while the list waits for the others.
    $row->update(['kept_reproof' => ['confirmed', null, null]]);
    expect($shown())->toBe([[['home'], ['away', 'tie']], 0, false]);
    // Then the loss, which the row doesn't hold: it is shown from the kept ways. The third isn't settled.
    $row->update(['kept_reproof' => ['confirmed', 'confirmed', 'undecided'], 'reproof' => 'undecided']);
    expect($shown())->toBe([[['home'], ['away', 'tie'], ['away']], 0, false]);
    $page = collect(app(LeagueOdds::class)->scenarios($this->season, $snapshot->refresh(), SeasonTeam::find(($this->team)('DEN')))['lists'])
        ->first(fn (array $list): bool => $list['target'] === 'playoffs' && $list['outcome'] === 'clinch');
    expect([array_map(fn (array $way): string => $way[0]['text'], $page['alternatives']), $page['more'], $page['complete']])->toBe([['DEN win', 'DEN loss or tie', 'DEN loss'], 0, false]);
    // With room for one way, the page counts the two others that are proved.
    config(['snapshots.scenarios.ways' => 1]);
    expect($shown())->toBe([[['home']], 2, false]);
    config(['snapshots.scenarios.ways' => 3]);
    // A row from before it was kept which kept ways are written shows and counts the confirmed ways it holds.
    $row->update(['kept_written' => null]);
    expect($shown())->toBe([[['home'], ['away', 'tie']], 0, false]);

    // A confirmed kept way that isn't one of the written ways shows none of them.
    $row->update(['kept_written' => [true, true, false], 'kept_reproof' => ['undecided_long', 'undecided', 'confirmed'], 'reproof' => 'undecided']);
    expect($shown())->toBe([[['home']], 0, false]);

    // A list with no way a search proved at first, whose row holds one way that isn't settled: the way confirmed
    // since is shown, not a list that couldn't be worked out with one more way.
    config(['snapshots.scenarios.ways' => 1]);
    $row->update(['alternatives' => [$row->alternatives[1]], 'ways_by_solver' => [true], 'ways_total' => 3, 'ways_proven' => 0, 'kept_reproof' => ['undecided', 'confirmed', 'undecided']]);
    expect($shown())->toBe([[['away']], 0, false]);
});

it('refuses a list that gives a way twice', function (array $list) {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    $ways = ['win' => [($this->denver)(['home'], 'win')], 'tie' => [($this->denver)(['tie'], 'tie')]];
    $given = fn (array $names): array => array_map(fn (string $name): array => $ways[$name], $names);
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([[
        'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => true, 'alternatives' => $given($list['alternatives']),
    ] + (isset($list['solver_kept']) ? ['by_solver' => true, 'ways_by_solver' => [false, true], 'solver_kept' => $given($list['solver_kept'])] : [])])));

    expect(fn () => app(ScenarioRunner::class)->run($snapshot->refresh()))->toThrow(SnapshotException::class, 'with a way given twice');
    expect(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe(0);
})->with([
    'among its ways' => [['alternatives' => ['win', 'win']]],
    // A search would be asked the same claim twice, and the page count one way as two.
    'among its ways to prove' => [['alternatives' => ['win', 'tie'], 'solver_kept' => ['tie', 'tie']]],
]);

it('refuses a way with two conditions on one game', function (array $list) {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    $conditions = ['win' => ($this->denver)(['home'], 'win'), 'loss' => ($this->denver)(['away'], 'loss')];
    $way = fn (array $names): array => array_map(fn (string $name): array => $conditions[$name], $names);
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([[
        'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => $list['complete'],
        'alternatives' => array_map($way, $list['alternatives']),
    ] + (isset($list['solver_kept']) ? ['by_solver' => true, 'ways_by_solver' => [true], 'solver_kept' => array_map($way, $list['solver_kept'])] : [])])));

    expect(fn () => app(ScenarioRunner::class)->run($snapshot->refresh()))->toThrow(SnapshotException::class, 'a way with two conditions on one game');
    expect(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe(0);
})->with([
    'in a list a search proved' => [['complete' => true, 'alternatives' => [['loss', 'win']]]],
    // The search would confirm the win, and the page show the loss with it.
    'in a list that was stopped, with one of the two to prove' => [['complete' => false, 'alternatives' => [['loss', 'win']], 'solver_kept' => [['win']]]],
]);

it('takes a list that was stopped with the ways it holds, when its ways to prove are its flagged ways and no others', function (array $kept, bool $taken) {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    $ways = ['win' => [($this->denver)(['home'], 'win')], 'tie' => [($this->denver)(['tie'], 'tie')], 'loss' => [($this->denver)(['away'], 'loss')]];
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([[
        'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => false, 'by_solver' => true,
        'alternatives' => [$ways['win'], $ways['tie']],
        'ways_by_solver' => [false, true],
        'solver_kept' => array_map(fn (string $way): array => $ways[$way], $kept),
    ]])));

    if (! $taken) {
        // A search would confirm one way, and the page show another.
        expect(fn () => app(ScenarioRunner::class)->run($snapshot->refresh()))->toThrow(SnapshotException::class, 'contradicts itself on which of its ways rest on the solver');
        expect(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe(0);

        return;
    }
    app(ScenarioRunner::class)->run($snapshot->refresh());
    $row = ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)('DEN'), 'target' => 'playoffs', 'outcome' => 'clinch'])->sole();
    expect($row->shownAlternatives())->toHaveCount(1)->and($row->solver_kept)->toHaveCount(1)->and($row->kept_reproof)->toBe([null]);
})->with([
    'the flagged way' => [['tie'], true],
    'another way' => [['loss'], false],
    'the flagged way and another' => [['tie', 'loss'], false],
]);

it('refuses a list that contradicts itself on which of its ways rest on the solver', function (array $proof) {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    $kept = [[($this->denver)(['home', 'tie'], 'win_or_tie')]];
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([array_map(
        fn (mixed $value): mixed => $value === 'kept' ? $kept : $value,
        $proof,
    ) + [
        'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => true,
        'alternatives' => [[($this->denver)(['home'], 'win')], [($this->denver)(['tie'], 'tie')]],
    ]])));

    expect(fn () => app(ScenarioRunner::class)->run($snapshot->refresh()))->toThrow(SnapshotException::class, 'contradicts itself on which of its ways rest on the solver');
    expect(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe(0)
        ->and($snapshot->refresh()->scenarios_status)->toBe(Snapshot::SCENARIOS_PENDING);
})->with([
    'no way rests on the solver, and one is flagged' => [['by_solver' => false, 'ways_by_solver' => [false, true], 'solver_kept' => 'kept']],
    'no way rests on the solver, and there is a way to prove' => [['by_solver' => false, 'solver_kept' => 'kept']],
    'a way rests on the solver, and none is flagged' => [['by_solver' => true, 'ways_by_solver' => [false, false], 'solver_kept' => 'kept']],
    'a way rests on the solver, and there is none to prove' => [['by_solver' => true, 'ways_by_solver' => [false, true]]],
    'a way rests on the solver, and not every way has a flag' => [['by_solver' => true, 'ways_by_solver' => [true], 'solver_kept' => 'kept']],
]);

it('keeps the output a snapshot had when its lists are refused on a refresh, and replaces it when they are written', function () {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    app(ClinchRunner::class)->run($snapshot);
    app(ScenarioRunner::class)->run($snapshot->refresh());
    $build = app(EngineCli::class)->standingsBuild();
    $outputs = fn (): array => collect(Storage::disk('local')->allFiles())->filter(fn (string $file): bool => str_contains($file, '.scenarios.'))->values()->all();
    $path = ScenarioOutputs::recorded($snapshot->refresh(), ScenarioOutputs::REGULAR);
    $bytes = Storage::disk('local')->get($path);
    $lists = ClinchScenario::where('snapshot_id', $snapshot->id)->count();
    // A home win worded as Denver's loss: the lists are refused.
    $real = new EngineCli;
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use ($real): void {
        $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([[
            'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => true, 'alternatives' => [[($this->denver)(['home'], 'loss')]],
        ]]));
        $engine->shouldReceive('scenarios')->once()->andReturnUsing(fn (array $input): array => $real->scenarios($input));
    });

    expect(fn () => app(ScenarioRunner::class)->refresh($snapshot))->toThrow(SnapshotException::class, 'Scenario output words a condition');

    expect(ScenarioOutputs::file($snapshot->refresh(), ScenarioOutputs::REGULAR, $build))->toBe(Storage::disk('local')->path($path))
        ->and(Storage::disk('local')->get($path))->toBe($bytes)
        ->and($outputs())->toBe([$path])
        ->and(ClinchScenario::where('snapshot_id', $snapshot->id)->count())->toBe($lists);

    // A refresh whose lists are written records its own output, and the one before is gone.
    app(ScenarioRunner::class)->refresh($snapshot);

    $after = ScenarioOutputs::recorded($snapshot->refresh(), ScenarioOutputs::REGULAR);
    expect($after)->not->toBe($path)
        ->and($outputs())->toBe([$after])
        ->and(ScenarioOutputs::file($snapshot, ScenarioOutputs::REGULAR, $build))->toBe(Storage::disk('local')->path($after));
});

it('writes a refreshed list as pending again, whatever a search had found for the one before', function () {
    $snapshot = ($this->run)()->snapshot->refresh();
    $row = ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)('DEN'), 'target' => 'playoffs', 'outcome' => 'clinch'])->sole();
    $row->update(['by_solver' => true, 'ways_by_solver' => [false, true], 'solver_kept' => [$row->alternatives[1]], 'kept_reproof' => ['confirmed'], 'reproof' => 'confirmed']);
    expect($row->shownComplete())->toBeTrue();
    Queue::fake();
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenarios')->once()->andReturn(($this->output)([[
        'team' => 'nfl-den', 'target' => 'playoffs', 'outcome' => 'clinch', 'complete' => true, 'by_solver' => true,
        'alternatives' => [[($this->denver)(['home'], 'win')], [($this->denver)(['tie'], 'tie')]],
        'ways_by_solver' => [false, true],
        'solver_kept' => [[($this->denver)(['home', 'tie'], 'win_or_tie')]],
    ]])));

    app(ScenarioRunner::class)->refresh($snapshot);

    $again = ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => ($this->team)('DEN'), 'target' => 'playoffs', 'outcome' => 'clinch'])->sole();
    expect($again->id)->not->toBe($row->id)
        ->and($again->reproof)->toBeNull()
        ->and($again->kept_reproof)->toBe([null])
        ->and($again->shownAlternatives())->toHaveCount(1)
        ->and($again->shownComplete())->toBeFalse();
    Queue::assertPushed(ReproveSolverClaims::class, fn (ReproveSolverClaims $job): bool => $job->snapshotId === $snapshot->id);
});
