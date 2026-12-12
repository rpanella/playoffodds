<?php

// How the standings engine is called and what its outputs are kept under, with the engine's process faked.

use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\SnapshotException;
use Illuminate\Support\Facades\Process;

beforeEach(function () {
    // A file stands for the engine's binary: only its bytes matter here.
    $this->binary = tempnam(sys_get_temp_dir(), 'podds-engine-');
    file_put_contents($this->binary, 'a build of the engine');
    config(['snapshots.engine.standings' => $this->binary, 'snapshots.engine.python' => '/opt/standings/bin/python', 'snapshots.engine.workers' => 3]);
    EngineCli::forgetIdentities();
    $this->identity = fn (?string $solver): string => json_encode(['schema' => 'standings-identity/1', 'engine_version' => '0.2.0-rust', 'clinch_method' => 'exact-tiebreaks@2', 'scenario_method' => 'exact-scenarios@3', 'solver' => $solver]);
});

afterEach(function () {
    @unlink($this->binary);
    EngineCli::forgetIdentities();
});

it('keeps outputs under the binary together with whether the engine has its solver', function () {
    $build = function (?string $solver, string $bytes = 'a build of the engine'): string {
        file_put_contents($this->binary, $bytes);
        EngineCli::forgetIdentities();
        Process::fake(['*' => Process::result(($this->identity)($solver))]);

        return app(EngineCli::class)->standingsBuild();
    };

    $withSolver = $build('9.15.6755');

    expect($build('9.15.6755'))->toBe($withSolver)
        ->and($build(null))->not->toBe($withSolver)
        ->and($build('9.16.0'))->not->toBe($withSolver)
        ->and($build('9.15.6755', 'another build of the engine'))->not->toBe($withSolver);
});

it('asks the engine for its identity once in a while, not for every build it is asked for', function () {
    Process::fake(['*' => Process::result(($this->identity)('9.15.6755'))]);
    $engine = app(EngineCli::class);

    $engine->standingsBuild();
    app(EngineCli::class)->standingsBuild();

    expect($engine->identity()['solver'])->toBe('9.15.6755');
    Process::assertRanTimes(fn ($process): bool => $process->command === [$this->binary, 'identity'], 1);
});

it('takes a run as made by a build only while the engine is the one the build names, with its solver or without as the run was', function () {
    Process::fake(['*' => Process::result(($this->identity)('9.15.6755'))]);
    $engine = app(EngineCli::class);
    $build = $engine->standingsBuild();

    expect($engine->madeBy($build, true))->toBeTrue();
    Process::assertRanTimes(fn ($process): bool => $process->command === [$this->binary, 'identity'], 1);

    // A run that had no solver where the build has one: not one of the build, and the engine is asked again what it is.
    expect($engine->madeBy($build, false))->toBeFalse();
    $engine->identity();
    Process::assertRanTimes(fn ($process): bool => $process->command === [$this->binary, 'identity'], 2);

    // Another engine installed while the run ran.
    file_put_contents($this->binary, 'another build of the engine');
    expect($engine->madeBy($build, true))->toBeFalse();
});

it('asks the engine for the digest of an input, and fails when it gives none', function () {
    Process::fake(['*' => Process::sequence()
        ->push(Process::result('{"schema":"standings-digest/1","input_digest":"abc"}'))
        ->push(Process::result('{"schema":"standings-digest/1"}'))]);

    expect(app(EngineCli::class)->inputDigest(['league' => 'nfl']))->toBe('abc');
    Process::assertRan(fn ($process): bool => $process->command === [$this->binary, 'digest']);
    expect(fn () => app(EngineCli::class)->inputDigest(['league' => 'nfl']))->toThrow(SnapshotException::class, 'printed no digest');
});

it('names the Python for the solver and the number of workers to the engine', function () {
    Process::fake(['*' => Process::result('{"statuses": []}')]);

    app(EngineCli::class)->clinch(['league' => 'nfl']);

    Process::assertRan(fn ($process): bool => array_slice($process->command, 0, 4) === [$this->binary, 'clinch', '--workers', '3']
        && in_array('--total-ms', $process->command, true)
        && $process->environment === ['STANDINGS_PYTHON' => '/opt/standings/bin/python']);
});

it('gives the long search its time for each claim and a margin, at the lowest priority where there is one', function () {
    Process::fake(['*' => Process::result('{"results": []}')]);

    app(EngineCli::class)->reproveLong(['league' => 'nfl', 'claims' => [['team' => 'nfl-den'], ['team' => 'nfl-kc']]], 900000);

    $command = [$this->binary, 'reprove'];
    Process::assertRan(fn ($process): bool => $process->command === (PHP_OS_FAMILY === 'Windows' ? $command : ['nice', '-n', '19', ...$command])
        && json_decode($process->input, true) === ['search_time_limit_ms' => 900000, 'total_time_limit_ms' => 1860000, 'league' => 'nfl', 'claims' => [['team' => 'nfl-den'], ['team' => 'nfl-kc']]]
        // Past the engine's own limit for a job on the clinch worker.
        && $process->timeout === 1980);
});

it('says what the engine had to say beside its error', function () {
    Process::fake(['*' => Process::result(
        errorOutput: json_encode(['error' => 'internal_error', 'message' => "can't write the output", 'notices' => ['no solver, answering by search alone (`python3`: program not found)']]),
        exitCode: 1,
    )]);

    expect(fn () => app(EngineCli::class)->clinch(['league' => 'nfl']))
        ->toThrow(SnapshotException::class, "Engine clinch failed (exit 1): can't write the output (no solver, answering by search alone (`python3`: program not found))");
});

it('fails when the engine cannot say what it is', function () {
    Process::fake(['*' => Process::result(errorOutput: 'not an engine', exitCode: 127)]);

    expect(fn () => app(EngineCli::class)->standingsBuild())->toThrow(SnapshotException::class, 'Engine identity failed (exit 127): not an engine');
});
