<?php

// Runs the real engine CLI (packages/cli/dist) on the 2024 season with the last week unplayed.

use App\Jobs\ComputeClinch;
use App\Jobs\ComputeClinchWeeks;
use App\Jobs\ComputePairedOdds;
use App\Models\ClinchStatus;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\GameConditional;
use App\Models\Snapshot;
use App\Models\SnapshotStanding;
use App\Models\TeamOdds;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\SnapshotException;
use App\Services\Snapshots\SnapshotRunner;
use Carbon\CarbonImmutable;
use Illuminate\Support\Facades\Cache;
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
    $this->run = fn (?CarbonImmutable $at = null, string $trigger = 'manual') => app(SnapshotRunner::class)
        ->run($this->season, $at ?? $this->asOf, $trigger, $trigger === 'backfill' ? 'reconstructed' : 'live', sims: 300, sync: false);
});

it('publishes a snapshot, makes it current and writes the current game probabilities', function () {
    $outcome = ($this->run)();

    $snapshot = $outcome->snapshot;
    expect($outcome->current)->toBeTrue()
        ->and($snapshot->status)->toBe(Snapshot::STATUS_PUBLISHED)
        ->and($snapshot)->toMatchArray(['sims' => 300, 'seed' => $snapshot->id, 'rules_id' => 'nfl@2020', 'engine_version' => '0.2.0', 'standings_version' => '0.1.0']);
    expect(CurrentSnapshot::find($this->season->id)->snapshot_id)->toBe($snapshot->id);
    Storage::disk('local')->assertExists($snapshot->input_path);

    expect(TeamOdds::count())->toBe(32)->and(SnapshotStanding::count())->toBe(32);
    foreach (['AFC', 'NFC'] as $conference) {
        $sum = TeamOdds::whereRelation('seasonTeam', 'conference', $conference)->sum('p_playoffs');
        expect((float) $sum)->toEqualWithDelta(7.0, 1e-4);
    }
    expect(SnapshotStanding::whereNotNull('seed')->count())->toBe(14);

    // With only week 18 left, the clinch check has claims to make, and every team has all three targets.
    // The test queue runs the clinch job at once.
    $snapshot->refresh();
    expect($snapshot->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and(ClinchStatus::where('snapshot_id', $snapshot->id)->count())->toBe(96)
        ->and(ClinchStatus::where('status', 'clinched')->count())->toBeGreaterThan(0)
        ->and(ClinchStatus::where('status', 'eliminated')->count())->toBeGreaterThan(0)
        ->and(ClinchStatus::where('status', '!=', 'alive')->whereNotNull('controls_destiny')->count())->toBe(0)
        ->and(ClinchStatus::where('status', 'alive')->whereNull('controls_destiny')->count())->toBe(0)
        ->and(ClinchStatus::value('method_version'))->toBe('exact-tiebreaks@2')
        ->and($snapshot->diagnostics['clinch']['timed_out'])->toBe(0);

    $scheduled = Game::where('status', 'scheduled')->get();
    expect($scheduled->every(fn (Game $g): bool => $g->p_home === 0.57 && $g->odds_snapshot_id === $snapshot->id))->toBeTrue()
        ->and(Game::where('status', 'final')->whereNotNull('p_home')->count())->toBe(0);
});

it('skips a run when nothing material changed, and publishes when a probability moves', function () {
    $first = ($this->run)()->snapshot;

    fakeOdds(pHome: 0.571); // within the 0.002 tolerance
    $skip = ($this->run)($this->asOf->addMinutes(10));
    expect($skip->skipped())->toBeTrue()->and($skip->previous->id)->toBe($first->id)
        ->and(Snapshot::count())->toBe(1);

    fakeOdds(pHome: 0.60);
    $moved = ($this->run)($this->asOf->addMinutes(20));
    expect($moved->skipped())->toBeFalse()->and($moved->current)->toBeTrue()
        ->and(Game::where('status', 'scheduled')->first()->p_home)->toBe(0.6);
});

it('publishes an older backfilled snapshot without making it current', function () {
    $live = ($this->run)()->snapshot;

    fakeOdds(pHome: 0.52);
    Queue::fake();
    $backfilled = ($this->run)($this->asOf->subDays(7), 'backfill');

    expect($backfilled->current)->toBeFalse()
        ->and($backfilled->snapshot->status)->toBe(Snapshot::STATUS_PUBLISHED)
        ->and($backfilled->snapshot->origin)->toBe('reconstructed');
    expect(CurrentSnapshot::find($this->season->id)->snapshot_id)->toBe($live->id)
        ->and(Game::where('status', 'scheduled')->first()->p_home)->toBe(0.57);
    // A week earlier the results differ, and pages never show an older snapshot's statuses.
    expect($backfilled->snapshot->clinch_status)->toBe(Snapshot::CLINCH_SKIPPED)
        ->and(ClinchStatus::where('snapshot_id', $backfilled->snapshot->id)->count())->toBe(0);
    Queue::assertNothingPushed();
});

it('writes the current snapshot\'s odds by each remaining game\'s result, adding up to its team odds', function () {
    $snapshot = ($this->run)()->snapshot;

    $rows = GameConditional::where('snapshot_id', $snapshot->id)->get();
    expect($rows->pluck('game_id')->unique()->sort()->values()->all())
        ->toBe(Game::where('status', 'scheduled')->orderBy('id')->pluck('id')->all());
    foreach ($rows as $row) {
        expect($row->sims_home + $row->sims_away + $row->sims_tie)->toBe(300);
    }
    foreach (TeamOdds::where('snapshot_id', $snapshot->id)->get() as $odds) {
        foreach ($rows->groupBy('game_id') as $byGame) {
            $row = $byGame->firstWhere('season_team_id', $odds->season_team_id);
            $total = fn (string $target): float => $row === null ? 0.0 : ($row->{"{$target}_home"} + $row->{"{$target}_away"} + $row->{"{$target}_tie"}) / 300;
            expect($total('playoffs'))->toEqualWithDelta($odds->p_playoffs, 1e-6)
                ->and($total('division'))->toEqualWithDelta($odds->p_division, 1e-6)
                ->and($total('top_seed'))->toEqualWithDelta($odds->p_top_seed, 1e-6);
        }
    }
});

it('keeps game odds for the latest current snapshots only, and writes none for an older backfilled one', function () {
    $snapshots = [];
    foreach ([0.52, 0.55, 0.58, 0.61] as $i => $p) {
        fakeOdds(pHome: $p);
        $snapshots[] = ($this->run)($this->asOf->addMinutes(10 * $i))->snapshot;
    }
    fakeOdds(pHome: 0.64);
    Queue::fake();
    $backfilled = ($this->run)($this->asOf->subDays(7), 'backfill')->snapshot;

    $kept = GameConditional::distinct()->pluck('snapshot_id')->sort()->values()->all();
    expect($kept)->toBe(collect($snapshots)->slice(-GameConditional::KEEP_SNAPSHOTS)->pluck('id')->sort()->values()->all())
        ->and(GameConditional::where('snapshot_id', $backfilled->id)->exists())->toBeFalse();
});

it('keeps the current snapshot\'s game odds when earlier runs share its as_of', function () {
    Queue::fake();
    $snapshots = [];
    foreach ([0.52, 0.55, 0.58, 0.61] as $p) {
        fakeOdds(pHome: $p);
        $snapshots[] = ($this->run)()->snapshot;
    }

    $current = CurrentSnapshot::find($this->season->id)->snapshot_id;
    expect($current)->toBe(end($snapshots)->id)
        ->and(GameConditional::where('snapshot_id', $current)->exists())->toBeTrue()
        ->and(GameConditional::distinct()->count('snapshot_id'))->toBe(GameConditional::KEEP_SNAPSHOTS);
});

it('counts snapshots with no games left among the latest, so older game odds go', function () {
    Queue::fake();
    $snapshots = [];
    foreach ([0.52, 0.55, 0.58] as $i => $p) {
        fakeOdds(pHome: $p);
        $snapshots[] = ($this->run)($this->asOf->addMinutes(10 * $i))->snapshot;
    }
    Game::where('status', 'scheduled')->update(['status' => 'final', 'home_score' => 24, 'away_score' => 17]);

    $final = ($this->run)(CarbonImmutable::parse(Game::max('start_at'))->addHours(4))->snapshot;

    expect(GameConditional::where('snapshot_id', $final->id)->exists())->toBeFalse()
        ->and(GameConditional::distinct()->pluck('snapshot_id')->sort()->values()->all())
        ->toBe(collect([$snapshots[1]->id, $snapshots[2]->id])->sort()->values()->all());
});

it('copies standings and clinch statuses when only the odds moved', function () {
    $first = ($this->run)()->snapshot;

    fakeOdds(pHome: 0.60);
    Queue::fake();
    $this->partialMock(EngineCli::class, function (MockInterface $engine): void {
        $engine->shouldNotReceive('standings');
        $engine->shouldNotReceive('clinch');
    });
    $moved = ($this->run)($this->asOf->addMinutes(20))->snapshot->refresh();

    expect($moved->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and($moved->standings_sha256)->toBe($first->standings_sha256)
        ->and($moved->diagnostics['clinch'])->toMatchArray(['method' => 'exact-tiebreaks@2', 'copied_from' => $first->id]);
    // Only the jobs any publish that makes a snapshot current queues.
    expect(array_keys(Queue::pushedJobs()))->toEqualCanonicalizing([ComputePairedOdds::class, ComputeClinchWeeks::class]);
    Queue::assertPushed(ComputePairedOdds::class, fn (ComputePairedOdds $job): bool => $job->snapshotId === $moved->id);
    $rows = fn (Snapshot $s, string $model, array $columns) => $model::where('snapshot_id', $s->id)->get($columns)->sortBy(fn ($r): string => $r->season_team_id.($r->target ?? ''))->values()->toArray();
    $clinch = ['season_team_id', 'target', 'status', 'controls_destiny', 'timed_out', 'method_version'];
    expect($rows($moved, ClinchStatus::class, $clinch))->toBe($rows($first, ClinchStatus::class, $clinch))->toHaveCount(96);
    $standing = ['season_team_id', 'wins', 'losses', 'ties', 'win_pct', 'division_rank', 'conference_rank', 'seed', 'extras'];
    expect($rows($moved, SnapshotStanding::class, $standing))->toBe($rows($first, SnapshotStanding::class, $standing))->toHaveCount(32);
});

it('publishes first and queues the clinch search when a result came in', function () {
    $first = ($this->run)()->snapshot;
    Queue::fake();
    $at = playNextGame();

    $outcome = ($this->run)($at);
    $snapshot = $outcome->snapshot->refresh();

    expect($outcome->current)->toBeTrue()
        ->and($snapshot->status)->toBe(Snapshot::STATUS_PUBLISHED)
        ->and($snapshot->clinch_status)->toBe(Snapshot::CLINCH_PENDING)
        ->and($snapshot->clinch_fallback_id)->toBe($first->id) // one more result: its claims still hold
        ->and(ClinchStatus::where('snapshot_id', $snapshot->id)->count())->toBe(0)
        ->and(SnapshotStanding::where('snapshot_id', $snapshot->id)->count())->toBe(32);
    Queue::assertPushedOn('clinch', ComputeClinch::class, fn (ComputeClinch $job): bool => $job->snapshotId === $snapshot->id);

    app(ClinchRunner::class)->run($snapshot);
    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and($snapshot->diagnostics['clinch'])->toHaveKeys(['method', 'runtime_ms', 'timed_out'])->not->toHaveKey('copied_from')
        // What a team can clinch under the season's rules, as the engine has it.
        ->and($snapshot->diagnostics['clinch']['targets'])->toBe(['playoffs', 'division', 'top_seed'])
        ->and(ClinchStatus::where('snapshot_id', $snapshot->id)->count())->toBe(96);
});

it('skips a queued clinch search once newer results are out, and copies one whose results another search settled', function () {
    Queue::fake();
    $a = ($this->run)()->snapshot;
    fakeOdds(pHome: 0.60);
    $b = ($this->run)($this->asOf->addMinutes(20))->snapshot; // same results, before a's statuses exist
    $c = ($this->run)(playNextGame())->snapshot;
    expect([$a, $b, $c])->each(fn ($s) => $s->clinch_status->toBe(Snapshot::CLINCH_PENDING));

    $runner = app(ClinchRunner::class);
    foreach ([$a, $b, $c] as $s) {
        $runner->run($s->refresh());
    }

    expect($a->refresh()->clinch_status)->toBe(Snapshot::CLINCH_SKIPPED)
        ->and($b->refresh()->clinch_status)->toBe(Snapshot::CLINCH_SKIPPED)
        ->and($c->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and(ClinchStatus::whereIn('snapshot_id', [$a->id, $b->id])->count())->toBe(0);

    // Odds move again with c's results: copied from c, which the search just settled.
    fakeOdds(pHome: 0.65);
    $d = ($this->run)(CarbonImmutable::parse($c->as_of)->addMinutes(20))->snapshot;
    expect($d->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE)->and($d->diagnostics['clinch']['copied_from'])->toBe($c->id);
});

it('copies statuses in the job when a snapshot with the same results got them first', function () {
    Queue::fake();
    $a = ($this->run)()->snapshot;
    fakeOdds(pHome: 0.60);
    $b = ($this->run)($this->asOf->addMinutes(20))->snapshot;
    expect($b->clinch_status)->toBe(Snapshot::CLINCH_PENDING);

    app(ClinchRunner::class)->run($a->refresh());
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldNotReceive('clinch'));
    app(ClinchRunner::class)->run($b->refresh());

    expect($b->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and($b->diagnostics['clinch']['copied_from'])->toBe($a->id)
        ->and(ClinchStatus::where('snapshot_id', $b->id)->count())->toBe(96);
});

it('shows no earlier claims while the search runs after a corrected score', function () {
    $first = ($this->run)()->snapshot;
    Queue::fake();
    $game = Game::where('status', 'final')->orderByDesc('start_at')->first();
    $game->update(['home_score' => $game->away_score, 'away_score' => $game->home_score]);

    $corrected = ($this->run)($this->asOf->addMinutes(20))->snapshot;

    expect($corrected->clinch_status)->toBe(Snapshot::CLINCH_PENDING)
        ->and($corrected->standings_sha256)->not->toBe($first->standings_sha256)
        ->and($corrected->clinch_fallback_id)->toBeNull();
});

it('publishes new odds when the fallback candidate\'s stored input is corrupt or from another engine', function (string $break) {
    $first = ($this->run)()->snapshot;
    match ($break) {
        'corrupt' => Storage::disk('local')->put($first->input_path, 'not gzip'),
        'truncated' => Storage::disk('local')->put($first->input_path, substr(Storage::disk('local')->get($first->input_path), 0, 100)),
        'other engine' => $first->update(['engine_build' => 'an-older-build']),
    };
    Queue::fake();

    $outcome = ($this->run)(playNextGame());
    $snapshot = $outcome->snapshot->refresh();

    expect($outcome->current)->toBeTrue()
        ->and($snapshot->status)->toBe(Snapshot::STATUS_PUBLISHED)
        ->and($snapshot->clinch_status)->toBe(Snapshot::CLINCH_PENDING)
        ->and($snapshot->clinch_fallback_id)->toBeNull()
        ->and(TeamOdds::where('snapshot_id', $snapshot->id)->count())->toBe(32);
    app(ClinchRunner::class)->run($snapshot);
    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE);
})->with(['corrupt', 'truncated', 'other engine']);

it('skips a queued search when a deploy changed the standings tool since the publish', function () {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    $this->partialMock(EngineCli::class, function (MockInterface $engine): void {
        $engine->shouldReceive('standingsBuild')->andReturn('another-build');
        $engine->shouldNotReceive('clinch');
    });

    app(ClinchRunner::class)->run($snapshot);

    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_SKIPPED)
        ->and($snapshot->diagnostics['clinch']['skipped'])->toContain('standings tool changed')
        ->and(ClinchStatus::where('snapshot_id', $snapshot->id)->count())->toBe(0);
});

it('uses nothing of a clinch search that is not this snapshot\'s by this build', function (string $case, string $why) {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    // The engine's own answer, but for one thing it says of itself.
    $real = new EngineCli;
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('clinch')->once()->andReturnUsing(fn (array $input): array => match ($case) {
        // It had no solver where the build has one, or the other way round.
        'another build' => ['solver' => $real->identity()['solver'] === null],
        'another input' => ['input_digest' => str_repeat('0', 64)],
        // It has statuses for the top seed, and doesn't name it among what a team can clinch.
        'a target it does not name' => ['targets' => ['playoffs', 'division']],
    } + $real->clinch($input)));

    expect(fn () => app(ClinchRunner::class)->run($snapshot))->toThrow(SnapshotException::class, $why);

    // No statuses for this snapshot, nor for one that would copy them.
    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_PENDING)
        ->and(ClinchStatus::where('snapshot_id', $snapshot->id)->count())->toBe(0);
})->with([
    'another build' => ['another build', "wasn't made by the standings build it was started under"],
    'another input' => ['another input', "answers another input than the snapshot's"],
    'a target it does not name' => ['a target it does not name', "has a status for a target that isn't among the targets it names"],
]);

it('marks a failed clinch search, leaving the snapshot published, and runs it again when the job is retried', function () {
    Queue::fake();
    $snapshot = ($this->run)()->snapshot;
    $disk = Storage::disk('local');
    $stored = $disk->get($snapshot->input_path);
    $disk->put($snapshot->input_path, gzencode('{"tampered": true}'));

    $job = new ComputeClinch($snapshot->id);
    expect(fn () => $job->handle(app(ClinchRunner::class)))->toThrow(SnapshotException::class, 'no stored input');
    $job->failed(new SnapshotException('no stored input'));

    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_FAILED)
        ->and($snapshot->status)->toBe(Snapshot::STATUS_PUBLISHED)
        ->and($snapshot->diagnostics['clinch']['error'])->toBe('no stored input')
        ->and(CurrentSnapshot::find($this->season->id)->snapshot_id)->toBe($snapshot->id);

    // queue:retry delivers the same job again once the input is back.
    $disk->put($snapshot->input_path, $stored);
    (new ComputeClinch($snapshot->id))->handle(app(ClinchRunner::class));
    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and(ClinchStatus::where('snapshot_id', $snapshot->id)->count())->toBe(96);

    // A late failure report or a repeated job can't undo it.
    $job->failed(new SnapshotException('late'));
    (new ComputeClinch($snapshot->id))->handle(app(ClinchRunner::class));
    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and(ClinchStatus::where('snapshot_id', $snapshot->id)->count())->toBe(96);
});

it('publishes the odds when the queue is down, and queues the search on the next pass', function () {
    config(['queue.default' => 'missing']);
    $outcome = ($this->run)();
    expect($outcome->current)->toBeTrue()
        ->and($outcome->snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_PENDING);

    config(['queue.default' => 'sync']);
    $this->artisan('snapshot:clinch')->assertSuccessful();
    expect($outcome->snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE);
});

it('queues only the current snapshot\'s search, and settles one left pending by a lost job once it is not current', function () {
    Queue::fake();
    $old = ($this->run)()->snapshot;
    $current = ($this->run)(playNextGame())->snapshot;
    Queue::fake(); // forget the dispatches at publish: as if both jobs were lost

    $this->artisan('snapshot:clinch')->assertSuccessful();

    expect($old->refresh()->clinch_status)->toBe(Snapshot::CLINCH_SKIPPED)
        ->and($current->refresh()->clinch_status)->toBe(Snapshot::CLINCH_PENDING);
    Queue::assertPushedTimes(ComputeClinch::class, 1);
    Queue::assertPushed(ComputeClinch::class, fn (ComputeClinch $job): bool => $job->snapshotId === $current->id);
});

it('marks statuses written by a run from before the clinch job as done', function () {
    $snapshot = ($this->run)()->snapshot;
    $snapshot->update(['clinch_status' => null]);

    $this->artisan('snapshot:clinch')->assertSuccessful();

    expect($snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE);
});

it('marks a failed run and leaves the current snapshot alone', function () {
    $live = ($this->run)()->snapshot;

    fakeOdds(matrix: 1.0); // the engine rejects a certain matchup
    expect(fn () => ($this->run)($this->asOf->addHour()))->toThrow(SnapshotException::class, 'Engine simulate failed (exit 2)');

    $failed = Snapshot::where('status', Snapshot::STATUS_FAILED)->sole();
    expect($failed->error)->toContain('matchups.home')
        ->and(CurrentSnapshot::find($this->season->id)->snapshot_id)->toBe($live->id)
        ->and(TeamOdds::where('snapshot_id', $failed->id)->count())->toBe(0);
});

it('records a run that fails before the engine starts', function () {
    Game::where('status', 'scheduled')->first()->update(['sc_game_id' => 999999]);

    expect(fn () => ($this->run)())->toThrow(SnapshotException::class, 'no odds for game 999999');
    expect(Snapshot::sole())->status->toBe(Snapshot::STATUS_FAILED)->input_path->toBeNull();
});

it('refuses to start while another run holds the season', function () {
    $lock = Cache::lock("snapshot-season-{$this->season->id}", 60);
    $lock->get();

    expect(fn () => ($this->run)())->toThrow(SnapshotException::class, 'in progress');
    $lock->release();
});
