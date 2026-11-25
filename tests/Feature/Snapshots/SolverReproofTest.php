<?php

// The eliminations and clinches the integer program proved (D73, D78), searched again by the exact search alone, on
// the 2024 season with the last week unplayed. Its week 17 needs no solver, so the tests mark some as resting on it.

use App\Jobs\ComputeClinch;
use App\Jobs\ReproveSolverClaims;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\Game;
use App\Models\Snapshot;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\SnapshotRunner;
use App\Services\Snapshots\SolverReproof;
use Carbon\CarbonImmutable;
use Illuminate\Support\Facades\Log;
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
    $season = seedMirror2024(unplayed: 16);
    registerOddsFake();
    $this->asOf = CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour();
    // The test queue runs the clinch and scenarios jobs at once.
    $this->run = fn (CarbonImmutable $at) => app(SnapshotRunner::class)->run($season, $at, 'manual', 'live', sims: 300, sync: false)->snapshot->refresh();
    $this->snapshot = ($this->run)($this->asOf);
    // An elimination and an elimination list, marked as resting on the solver.
    $this->status = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'status' => 'eliminated'])->orderBy('id')->firstOrFail();
    $this->list = ClinchScenario::where(['snapshot_id' => $this->snapshot->id, 'outcome' => ClinchScenario::ELIMINATE])
        ->whereJsonLength('alternatives', '>', 1)->orderBy('id')->firstOrFail();
    $this->status->update(['by_solver' => true]);
    $this->list->update(['by_solver' => true]);
});

it('confirms true eliminations with the exact search alone', function () {
    app(SolverReproof::class)->run($this->snapshot);

    // The status, and each way of the list.
    $claims = 1 + count($this->list->alternatives);
    expect($this->status->refresh()->reproof)->toBe('confirmed')
        ->and($this->list->refresh()->reproof)->toBe('confirmed')
        ->and($this->snapshot->refresh()->diagnostics['reproof'])->toMatchArray(['claims' => $claims, 'confirmed' => $claims, 'undecided' => 0, 'contradicted' => 0]);
});

it('logs an elimination a completion contradicts', function () {
    $this->partialMock(EngineCli::class, function (MockInterface $engine): void {
        $engine->shouldReceive('reprove')->once()->withArgs(function (array $input): bool {
            $ways = array_slice($input['claims'], 1);

            return $input['claims'][0] === ['team' => 'nfl-'.strtolower($this->status->seasonTeam->team->abbreviation), 'target' => $this->status->target, 'question' => 'eliminated']
                && count($ways) === count($this->list->alternatives)
                && collect($ways)->every(fn (array $way): bool => $way['target'] === $this->list->target && $way['question'] === 'eliminated'
                    && collect($way['conditions'])->every(fn (array $c): bool => str_starts_with($c['game'], 'sc-') && $c['results'] !== []));
        })->andReturnUsing(fn (array $input): array => [
            'schema' => 'reprove-output/1',
            'results' => [
                ['answer' => 'contradicted', 'results' => [['game' => 'sc-1', 'result' => 'home']]] + $input['claims'][0],
                ...array_map(fn (array $claim): array => ['answer' => 'undecided'] + $claim, array_slice($input['claims'], 1)),
            ],
            'runtime_ms' => 5,
        ]);
    });
    Log::spy();

    app(SolverReproof::class)->run($this->snapshot);

    Log::shouldHaveReceived('error')->once()->withArgs(fn (string $message, array $context): bool => str_contains($message, 'contradicts')
        && $context['snapshot_id'] === $this->snapshot->id && $context['target'] === $this->status->target);
    expect($this->status->refresh()->reproof)->toBe('contradicted')
        ->and($this->list->refresh()->reproof)->toBe('undecided')
        ->and($this->snapshot->refresh()->diagnostics['reproof'])->toMatchArray(['contradicted' => 1, 'undecided' => count($this->list->alternatives), 'confirmed' => 0]);
});

it('searches the clinches it proved for a completion in which the team misses (D78)', function () {
    // Searched as eliminations, these would be contradicted: the team reaches what it clinched.
    $status = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'status' => 'clinched'])->orderBy('id')->firstOrFail();
    $list = ClinchScenario::where(['snapshot_id' => $this->snapshot->id, 'outcome' => ClinchScenario::CLINCH])
        ->whereJsonLength('alternatives', '>', 0)->orderBy('id')->firstOrFail();
    $status->update(['by_solver' => true]);
    $list->update(['by_solver' => true]);

    app(SolverReproof::class)->run($this->snapshot);

    expect($status->refresh()->reproof)->toBe('confirmed')
        ->and($list->refresh()->reproof)->toBe('confirmed')
        ->and($this->snapshot->refresh()->diagnostics['reproof']['contradicted'])->toBe(0);
});

it('queues the search until each claim has been searched, copied ones included', function () {
    Queue::fake([ReproveSolverClaims::class]);
    SolverReproof::queueIfNeeded($this->snapshot);
    Queue::assertPushed(ReproveSolverClaims::class, fn (ReproveSolverClaims $job): bool => $job->snapshotId === $this->snapshot->id);

    // Only the odds move: the next snapshot copies the statuses and lists, still unsearched, so it queues too.
    fakeOdds(pHome: 0.60);
    $copy = ($this->run)($this->asOf->addMinutes(20));
    expect($copy->diagnostics['clinch']['copied_from'])->toBe($this->snapshot->id);
    Queue::fake([ReproveSolverClaims::class]);
    SolverReproof::queueIfNeeded($copy);
    Queue::assertPushed(ReproveSolverClaims::class, fn (ReproveSolverClaims $job): bool => $job->snapshotId === $copy->id);

    // Once searched, neither queues again, and a later copy keeps the outcome.
    app(SolverReproof::class)->run($this->snapshot);
    app(SolverReproof::class)->run($copy);
    fakeOdds(pHome: 0.62);
    $later = ($this->run)($this->asOf->addMinutes(40));
    Queue::fake([ReproveSolverClaims::class]);
    foreach ([$this->snapshot, $copy, $later] as $snapshot) {
        SolverReproof::queueIfNeeded($snapshot);
    }
    Queue::assertNotPushed(ReproveSolverClaims::class);
    expect(ClinchStatus::where(['snapshot_id' => $later->id, 'by_solver' => true])->sole()->reproof)->toBe('confirmed');
});

it('queues the statuses from the clinch job, though the scenarios failed', function () {
    $this->snapshot->update(['scenarios_status' => Snapshot::SCENARIOS_FAILED]);
    $this->list->delete();
    Queue::fake([ReproveSolverClaims::class]);

    (new ComputeClinch($this->snapshot->id))->handle(app(ClinchRunner::class));

    Queue::assertPushed(ReproveSolverClaims::class, fn (ReproveSolverClaims $job): bool => $job->snapshotId === $this->snapshot->id);
});
