<?php

// Scenarios carried from run to run and the week's long run (D86), with the real engine CLI on the 2024 season with
// the last week unplayed.

use App\Jobs\ComputeLongScenarios;
use App\Jobs\RefreshScenarios;
use App\Models\ClinchScenario;
use App\Models\Game;
use App\Models\Snapshot;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\InputBuilder;
use App\Services\Snapshots\LongScenarioRunner;
use App\Services\Snapshots\ScenarioOutputs;
use App\Services\Snapshots\ScenarioRunner;
use App\Services\Snapshots\SnapshotException;
use App\Services\Snapshots\SnapshotRunner;
use Carbon\CarbonImmutable;
use Illuminate\Queue\MaxAttemptsExceededException;
use Illuminate\Queue\TimeoutExceededException;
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
    config(['snapshots.scenarios.long.total_ms' => 120000, 'snapshots.scenarios.long.check_seconds' => 1]);
    Storage::fake('local');
    $this->season = seedMirror2024(unplayed: 16);
    registerOddsFake();
    $this->asOf = CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour();
    $this->run = fn (?CarbonImmutable $at = null) => app(SnapshotRunner::class)
        ->run($this->season, $at ?? $this->asOf, 'manual', 'live', sims: 300, sync: false);
    $this->rows = fn (Snapshot $s): array => ClinchScenario::where('snapshot_id', $s->id)->orderBy('season_team_id')->orderBy('target')->orderBy('outcome')
        ->get(['season_team_id', 'target', 'outcome', 'complete', 'alternatives'])->toArray();
    // A published snapshot with its statuses and scenarios, the jobs run by hand.
    $this->settled = function (?CarbonImmutable $at = null): Snapshot {
        $snapshot = ($this->run)($at)->snapshot;
        app(ClinchRunner::class)->run($snapshot);
        app(ScenarioRunner::class)->run($snapshot->refresh());

        return $snapshot->refresh();
    };
});

it('starts each scenarios run from the last one, and lists the ways a fresh run does', function () {
    Queue::fake();
    ($this->settled)();
    $second = ($this->settled)(playNextGame());

    expect($second->diagnostics['scenarios']['earlier'])->toHaveCount(1)
        ->and($second->diagnostics['scenarios']['earlier'][0])->toMatchArray(['used' => true])
        ->and($second->diagnostics['scenarios']['earlier'][0]['ways'])->toBeGreaterThan(0)
        ->and(ScenarioOutputs::file($second, ScenarioOutputs::REGULAR, app(EngineCli::class)->standingsBuild()))->toBeFile();
    $carried = ($this->rows)($second);

    // The same lists computed without it.
    config(['snapshots.scenarios.carry' => false]);
    app(ScenarioRunner::class)->refresh($second);
    expect($second->refresh()->diagnostics['scenarios']['earlier'])->toBe([])
        ->and(($this->rows)($second))->toBe($carried)->not->toBeEmpty();
    expect(collect($carried)->every(fn (array $row): bool => $row['complete']))->toBeTrue();
});

it('starts from no earlier run whose results this one doesn\'t only add to, or that another standings build made', function (string $why) {
    Queue::fake();
    $first = ($this->settled)();
    match ($why) {
        'a corrected score' => Game::where('status', 'final')->orderBy('start_at')->first()->increment('home_score'),
        'another build' => $first->update(['diagnostics' => array_replace_recursive($first->diagnostics, ['scenarios' => ['standings_build' => 'another']])]),
    };
    $second = ($this->settled)(playNextGame());

    expect($second->scenarios_status)->toBe(Snapshot::SCENARIOS_DONE)
        ->and($second->diagnostics['scenarios']['earlier'])->toBe([]);
})->with(['a corrected score', 'another build']);

it('runs the week long when the job leaves a list incomplete, then computes the current lists again from that run', function () {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $snapshot = ($this->settled)();
    expect($snapshot->diagnostics['scenarios']['incomplete'])->toBeGreaterThan(0)
        ->and($snapshot->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_PENDING);
    Queue::assertPushedOn('scenarios-long', ComputeLongScenarios::class, fn (ComputeLongScenarios $job): bool => $job->snapshotId === $snapshot->id);

    (new ComputeLongScenarios($snapshot->id))->handle(app(LongScenarioRunner::class));
    expect($snapshot->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_DONE)
        ->and($snapshot->diagnostics['long_scenarios'])->toMatchArray(['week' => 17, 'incomplete' => 0, 'standings_build' => app(EngineCli::class)->standingsBuild()])
        ->and($snapshot->diagnostics['long_scenarios']['lists'])->toBe(ClinchScenario::where('snapshot_id', $snapshot->id)->count())
        ->and($snapshot->diagnostics['long_scenarios']['earlier'][0]['used'])->toBeTrue()
        ->and(ScenarioOutputs::file($snapshot, ScenarioOutputs::LONG, app(EngineCli::class)->standingsBuild()))->toBeFile();
    Queue::assertPushedOn('clinch', RefreshScenarios::class, fn (RefreshScenarios $job): bool => $job->snapshotId === $snapshot->id);

    config(['snapshots.scenarios.total_ms' => 240000]);
    (new RefreshScenarios($snapshot->id))->handle(app(ScenarioRunner::class));
    expect($snapshot->refresh()->diagnostics['scenarios'])->toMatchArray(['incomplete' => 0])
        ->and($snapshot->diagnostics['scenarios'])->toHaveKey('refreshed_at')
        ->and(collect($snapshot->diagnostics['scenarios']['earlier'])->firstWhere('used', true))->not->toBeNull();

    // A later snapshot that week starts from it too, and takes no long run of its own.
    $later = ($this->settled)(playNextGame());
    expect($later->diagnostics['scenarios']['incomplete'])->toBe(0)
        ->and($later->long_scenarios_status)->toBeNull();
    Queue::assertPushedTimes(ComputeLongScenarios::class, 1);
});

it('takes no long run when every list is complete, when turned off, or once the week has one', function (string $case) {
    Queue::fake();
    if ($case !== 'complete') {
        config(['snapshots.scenarios.total_ms' => 1]);
    }
    if ($case === 'off') {
        config(['snapshots.scenarios.long.enabled' => false]);
    }
    $first = ($this->settled)();
    if ($case === 'the week has one') {
        expect($first->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_PENDING);
        $second = ($this->settled)(playNextGame());
        expect($second->diagnostics['scenarios']['incomplete'])->toBeGreaterThan(0)->and($second->long_scenarios_status)->toBeNull();
        Queue::assertPushedTimes(ComputeLongScenarios::class, 1);

        return;
    }
    expect($first->long_scenarios_status)->toBeNull();
    Queue::assertNotPushed(ComputeLongScenarios::class);
})->with(['complete', 'off', 'the week has one']);

it('stops the long run when the scenarios move on to another week, or another tool is installed', function (?int $week) {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $snapshot = ($this->settled)();
    $rows = ($this->rows)($snapshot);
    // A newer current snapshot whose scenarios are another week's, or none (the season is over).
    $newer = ($this->settled)(playNextGame());
    $newer->update(['diagnostics' => array_replace($newer->diagnostics, ['scenarios' => ['week' => $week] + $newer->diagnostics['scenarios']])]);

    (new ComputeLongScenarios($snapshot->id))->handle(app(LongScenarioRunner::class));

    expect($snapshot->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_SKIPPED)
        ->and($snapshot->diagnostics['long_scenarios']['skipped'])->toContain('another week')
        ->and(ScenarioOutputs::file($snapshot, ScenarioOutputs::LONG, app(EngineCli::class)->standingsBuild()))->toBeNull()
        ->and(($this->rows)($snapshot))->toBe($rows);
    Queue::assertNotPushed(RefreshScenarios::class);

    // Mid-run: the engine is stopped when the check gives a reason.
    Process::fake(['*' => Process::describe()->output('')->runsFor(iterations: 5)]);
    $input = InputBuilder::stored($snapshot);
    $calls = 0;
    $result = app(EngineCli::class)->scenariosLong($input, 60000, 0, function () use (&$calls): ?string {
        return ++$calls === 2 ? 'another standings tool was installed' : null;
    });
    expect($result)->toBe('another standings tool was installed')->and($calls)->toBe(2);
    // The native engine, with the run's time as its only stop: it knows no other flag for one.
    Process::assertRan(fn ($process): bool => in_array(config()->string('snapshots.engine.standings'), $process->command, true)
        && array_slice($process->command, array_search('--total-ms', $process->command, true), 2) === ['--total-ms', '60000']
        && ! in_array('--uncapped', $process->command, true)
        && in_array('--in', $process->command, true) && in_array('--out', $process->command, true));
})->with(['another week' => 18, 'the season is over' => null]);

it('marks the long run failed, not done, when its output can\'t be kept, and the week can have another', function () {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $snapshot = ($this->settled)();
    // Its file can't be written.
    $real = Storage::disk('local');
    $disk = Mockery::mock($real);
    $disk->shouldReceive('put')->withArgs(fn (string $path): bool => str_contains($path, '.scenarios-long.'))->once()->andReturn(false);
    $disk->shouldReceive('put')->andReturnUsing(fn (mixed ...$arguments): mixed => $real->put(...$arguments));
    Storage::set('local', $disk);

    $job = new ComputeLongScenarios($snapshot->id);
    expect(fn () => $job->handle(app(LongScenarioRunner::class)))->toThrow(SnapshotException::class, 'Could not keep');
    $job->failed(new SnapshotException('Could not keep'));
    expect($snapshot->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_FAILED);

    $later = ($this->settled)(playNextGame());
    expect($later->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_PENDING);
});

it('keeps nothing of a long run that the build did not make or that answers another input', function (string $case, string $why) {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $snapshot = ($this->settled)();
    $solver = app(EngineCli::class)->identity()['solver'] !== null;
    $digest = app(EngineCli::class)->inputDigest(InputBuilder::stored($snapshot));
    $summary = match ($case) {
        // The run says it had no solver where the build has one, or the other way round.
        'another build' => ['solver' => ! $solver, 'input_digest' => $digest],
        'another input' => ['solver' => $solver, 'input_digest' => str_repeat('0', 64)],
    };
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('scenariosLong')->once()
        ->andReturn(['summary' => $summary + ['week' => 17, 'games' => 16, 'lists' => 0, 'incomplete' => 0, 'by_solver' => 0, 'faults' => [], 'runtime_ms' => 5, 'earlier' => []], 'json' => '{}']));

    $job = new ComputeLongScenarios($snapshot->id);
    expect(fn () => $job->handle(app(LongScenarioRunner::class)))->toThrow(SnapshotException::class, $why);
    $job->failed(new SnapshotException($why));

    expect($snapshot->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_FAILED)
        ->and(ScenarioOutputs::recorded($snapshot, ScenarioOutputs::LONG))->toBeNull()
        ->and(collect(Storage::disk('local')->allFiles())->filter(fn (string $file): bool => str_contains($file, '.scenarios-long.'))->all())->toBe([]);
})->with([
    'another build' => ['another build', "wasn't made by the standings build it was started under"],
    'another input' => ['another input', "answers another input than the snapshot's"],
]);

it('starts the current lists from a long run that finished while they were computed', function () {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $first = ($this->settled)();
    $current = ($this->settled)(playNextGame());
    expect($current->diagnostics['scenarios']['long_from'])->toBeNull();
    // Its computation still running when the long run ends: no refresh then.
    $current->update(['scenarios_status' => Snapshot::SCENARIOS_PENDING]);
    (new ComputeLongScenarios($first->id))->handle(app(LongScenarioRunner::class));
    expect($first->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_DONE);
    Queue::assertNotPushed(RefreshScenarios::class);

    // It finishes, having started from no long run: it asks for one, as does the next `snapshot:clinch`.
    $current->update(['scenarios_status' => Snapshot::SCENARIOS_DONE]);
    app(ScenarioRunner::class)->refreshIfBehind($current);
    Queue::assertPushed(RefreshScenarios::class, fn (RefreshScenarios $job): bool => $job->snapshotId === $current->id);
    Queue::fake();
    $this->artisan('snapshot:clinch')->assertSuccessful();
    Queue::assertPushed(RefreshScenarios::class, fn (RefreshScenarios $job): bool => $job->snapshotId === $current->id);

    // Once refreshed from it, no more.
    config(['snapshots.scenarios.total_ms' => 240000]);
    (new RefreshScenarios($current->id))->handle(app(ScenarioRunner::class));
    expect($current->refresh()->diagnostics['scenarios']['long_from'])->toBe($first->id)
        ->and($current->diagnostics['scenarios']['incomplete'])->toBe(0);
    Queue::fake();
    app(ScenarioRunner::class)->refreshIfBehind($current);
    $this->artisan('snapshot:clinch')->assertSuccessful();
    Queue::assertNotPushed(RefreshScenarios::class);
});

it('takes another long run for the week when the one done can\'t be started from', function (string $case) {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $first = ($this->settled)();
    (new ComputeLongScenarios($first->id))->handle(app(LongScenarioRunner::class));
    match ($case) {
        // As if a deploy had installed another standings tool since.
        'another build' => $first->update(['diagnostics' => array_replace_recursive($first->refresh()->diagnostics, ['long_scenarios' => ['standings_build' => 'another']])]),
        // Its file no longer reads: the engine leaves it out, and it is marked so.
        'an unreadable output' => Storage::disk('local')->put(ScenarioOutputs::recorded($first->refresh(), ScenarioOutputs::LONG), gzencode('{"cut short')),
    };

    $later = ($this->settled)(playNextGame());
    expect($later->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_PENDING)
        ->and($later->diagnostics['scenarios']['long_from'])->toBeNull();
    if ($case === 'an unreadable output') {
        expect(collect($later->diagnostics['scenarios']['earlier'])->firstWhere('id', "{$first->id}:scenarios-long"))->toMatchArray(['used' => false])
            ->and($first->refresh()->diagnostics['long_scenarios']['rejected'])->toContain("can't read");
    }
})->with(['another build', 'an unreadable output']);

it('queues a run whose worker was lost again once, then marks it failed, and the current snapshot gets one of its own', function () {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $first = ($this->settled)();
    // The current snapshot, waiting on the first one's run.
    $current = ($this->settled)(playNextGame());
    expect($current->long_scenarios_status)->toBeNull();
    $lose = function () use ($first): void {
        $first->update(['long_scenarios_status' => Snapshot::LONG_SCENARIOS_RUNNING]);
        Snapshot::whereKey($first->id)->toBase()->update(['updated_at' => now()->subDays(1)]);
    };

    // Redis gives the lost job back once its retry_after is up, and the worker fails it unrun, before or after the
    // run is queued again: that leaves the run alone.
    $lose();
    $handedBack = fn () => (new ComputeLongScenarios($first->id))->failed(new MaxAttemptsExceededException('attempted too many times'));
    $handedBack();
    expect($first->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_RUNNING);
    $this->artisan('snapshot:clinch')->assertSuccessful();
    expect($first->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_PENDING);
    Queue::assertPushed(ComputeLongScenarios::class, fn (ComputeLongScenarios $job): bool => $job->snapshotId === $first->id);
    $handedBack();
    expect($first->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_PENDING)
        ->and($current->refresh()->long_scenarios_status)->toBeNull();
    // A run past its job's timeout fails, though Laravel makes the timeout a kind of the same exception.
    $first->update(['long_scenarios_status' => Snapshot::LONG_SCENARIOS_RUNNING]);
    (new ComputeLongScenarios($first->id))->failed(new TimeoutExceededException('timed out'));
    expect($first->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_FAILED);
    $first->update(['long_scenarios_status' => Snapshot::LONG_SCENARIOS_PENDING, 'diagnostics' => array_replace($first->diagnostics, ['long_scenarios' => ['lost' => 1]])]);

    $lose();
    $this->artisan('snapshot:clinch')->assertSuccessful();
    expect($first->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_FAILED)
        ->and($first->diagnostics['long_scenarios']['error'])->toContain('worker was lost')
        ->and($current->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_PENDING);
    Queue::assertPushed(ComputeLongScenarios::class, fn (ComputeLongScenarios $job): bool => $job->snapshotId === $current->id);
});

it('marks a failed long run and keeps the job\'s lists, and a late failure can\'t undo a finished one', function () {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $snapshot = ($this->settled)();
    $rows = ($this->rows)($snapshot);
    $disk = Storage::disk('local');
    $stored = $disk->get($snapshot->input_path);
    $disk->put($snapshot->input_path, gzencode('{"tampered": true}'));

    $job = new ComputeLongScenarios($snapshot->id);
    expect(fn () => $job->handle(app(LongScenarioRunner::class)))->toThrow(SnapshotException::class, 'no stored input');
    $job->failed(new SnapshotException('no stored input'));
    expect($snapshot->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_FAILED)
        ->and($snapshot->diagnostics['long_scenarios']['error'])->toBe('no stored input')
        ->and(($this->rows)($snapshot))->toBe($rows);

    // Tried again by hand: it runs, and a late failure leaves it done.
    $disk->put($snapshot->input_path, $stored);
    $snapshot->update(['long_scenarios_status' => Snapshot::LONG_SCENARIOS_PENDING]);
    (new ComputeLongScenarios($snapshot->id))->handle(app(LongScenarioRunner::class));
    $job->failed(new SnapshotException('late'));
    expect($snapshot->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_DONE);
});

it('queues a pending long run on the next pass, should its dispatch have been lost', function () {
    Queue::fake();
    config(['snapshots.scenarios.total_ms' => 1]);
    $snapshot = ($this->settled)();
    Queue::fake(); // as if the dispatch were lost

    $this->artisan('snapshot:clinch')->assertSuccessful();

    Queue::assertPushedOn('scenarios-long', ComputeLongScenarios::class, fn (ComputeLongScenarios $job): bool => $job->snapshotId === $snapshot->id);
});
