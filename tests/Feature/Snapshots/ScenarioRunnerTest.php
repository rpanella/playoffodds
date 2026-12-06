<?php

// The clinching scenarios job (features/14 §5, 02 §3 step 9) with the real engine CLI on the 2024 season with the
// last week unplayed.

use App\Jobs\ComputeClinch;
use App\Jobs\ComputeScenarios;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\Game;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\ScenarioRunner;
use App\Services\Snapshots\SnapshotException;
use App\Services\Snapshots\SnapshotRunner;
use Carbon\CarbonImmutable;
use Illuminate\Support\Facades\Process;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;
use Mockery\MockInterface;

require_once __DIR__.'/helpers.php';

beforeEach(function () {
    if (! is_file(base_path('packages/cli/dist/simulate.mjs')) || ! is_file(base_path('packages/cli/dist/standings.mjs'))) {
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
        ->and($snapshot->diagnostics['scenarios'])->toMatchArray(['method' => 'exact-scenarios@2', 'week' => 17, 'carried' => [], 'incomplete' => 0]);
    // As the league put the 2024 week 18 races (the helper numbers the weeks 1-17).
    expect(($this->words)($snapshot, 'DEN', 'playoffs', 'clinch'))->toBe([['DEN win_or_tie'], ['CIN loss_or_tie', 'MIA loss_or_tie']])
        ->and(($this->words)($snapshot, 'BAL', 'division', 'clinch'))->toBe([['BAL win_or_tie'], ['PIT loss_or_tie']])
        ->and(($this->words)($snapshot, 'DEN', 'playoffs', 'eliminate'))->toBe([['DEN loss', 'CIN win'], ['DEN loss', 'MIA win']]);

    // One list each way per target still alive, none for those already settled.
    $alive = ClinchStatus::where(['snapshot_id' => $snapshot->id, 'status' => 'alive'])->get();
    $rows = ClinchScenario::where('snapshot_id', $snapshot->id)->get();
    expect($rows)->toHaveCount(2 * $alive->count())
        ->and($rows->every(fn (ClinchScenario $sc): bool => $alive->contains(fn (ClinchStatus $c): bool => $c->season_team_id === $sc->season_team_id && $c->target === $sc->target)))->toBeTrue()
        ->and($rows->every(fn (ClinchScenario $sc): bool => $sc->complete && $sc->week === 17 && $sc->method_version === 'exact-scenarios@2'))->toBeTrue();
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
        ->and($moved->diagnostics['scenarios'])->toMatchArray(['week' => 17, 'copied_from' => $first->id]);
    Queue::assertNotPushed(ComputeScenarios::class);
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
