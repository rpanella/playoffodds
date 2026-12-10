<?php

// When each team clinches (features/14 §9, D89): the 2024 season with its last two weeks (32 games) left, the current
// snapshot's first sims replayed by the engine, each team's claims searched week by week.

use App\Jobs\ComputeClinchWeeks;
use App\Models\ClinchStatus;
use App\Models\ClinchWeekOdds;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Services\Site\ClinchWeeks;
use App\Services\Snapshots\ClinchWeeksRunner;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\InputBuilder;
use App\Services\Snapshots\SnapshotException;
use App\Services\Snapshots\SnapshotRunner;
use App\Services\Snapshots\SolverReproof;
use Carbon\CarbonImmutable;
use Illuminate\Database\Events\QueryExecuted;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Process;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;
use Inertia\Testing\AssertableInertia as Assert;
use Mockery\MockInterface;

require_once __DIR__.'/../Snapshots/helpers.php';

const CLINCH_WEEKS_SIMS = 80;

beforeEach(function () {
    if (! is_file(base_path('packages/cli/dist/simulate.mjs')) || ! is_file(base_path('packages/cli/dist/standings.mjs'))) {
        Process::path(base_path())->run(['node', 'packages/cli/build.mjs'])->throw();
    }
    config([
        'services.sportscrunch.url' => 'https://sportscrunch.test', 'services.sportscrunch.token' => 'test-token', 'inertia.ssr.enabled' => false,
        'snapshots.clinch_weeks.sims' => CLINCH_WEEKS_SIMS,
    ]);
    Storage::fake('local');
    Queue::fake();
    $this->season = seedMirror2024(unplayed: 32);
    registerOddsFake();
    $this->kickoff = CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'));
    $this->run = fn (CarbonImmutable $asOf) => app(SnapshotRunner::class)->run($this->season, $asOf, 'manual', 'live', sims: 2000, sync: false);
    $this->current = fn (): Snapshot => CurrentSnapshot::find($this->season->id)->snapshot;
    $this->firstWeek = (int) Game::where('status', 'scheduled')->min('week');
    ($this->run)($this->kickoff->subHour());
});

it('is queued for the season on its own queue once a snapshot is current, and counts each team\'s claims by week', function () {
    Queue::assertPushed(ComputeClinchWeeks::class, fn (ComputeClinchWeeks $job): bool => $job->seasonId === $this->season->id && $job->queue === 'clinch-weeks'
        && $job->totalMs === ClinchWeeksRunner::totalMs());

    app(ClinchWeeksRunner::class)->run($this->season->id);

    $snapshot = ($this->current)();
    expect($snapshot->diagnostics['clinch_weeks'])
        ->toMatchArray(['sims' => CLINCH_WEEKS_SIMS, 'requested' => CLINCH_WEEKS_SIMS, 'weeks' => [$this->firstWeek, $this->firstWeek + 1], 'stopped' => false])
        ->toHaveKeys(['decided', 'undecided'])
        ->and(ClinchWeekOdds::where('snapshot_id', '!=', $snapshot->id)->exists())->toBeFalse()
        ->and(ClinchWeekOdds::where('run_sims', '!=', CLINCH_WEEKS_SIMS)->exists())->toBeFalse();
    // In every sim a team makes the playoffs or misses them: one with neither decided yet is counted in every sim.
    $open = ClinchWeekOdds::whereIn('target', ['playoffs', 'eliminated'])->get()->groupBy('season_team_id');
    expect($open)->not->toBeEmpty();
    foreach ($open as $rows) {
        expect($rows->sum('sims'))->toBe(CLINCH_WEEKS_SIMS);
    }
});

it('shows a team\'s chances week by week, and who can clinch this week, from the same counts', function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    $teamId = ClinchWeekOdds::where('target', 'playoffs')->where('week', $this->firstWeek)->orderByDesc('sims')->value('season_team_id');
    $slug = SeasonTeam::with('team')->findOrFail($teamId)->team->slug;
    $sims = ClinchWeekOdds::where('season_team_id', $teamId)->where('target', 'playoffs')->pluck('sims', 'week');
    [$first, $second] = [$this->firstWeek, $this->firstWeek + 1];
    [$a, $b] = [$sims[$first] ?? 0, $sims[$second] ?? 0];

    $this->get("/nfl/{$slug}")->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Team')
        ->where('clinch_weeks.as_of', null)
        ->where('clinch_weeks.sims', CLINCH_WEEKS_SIMS)
        ->where('clinch_weeks.targets', fn ($targets) => collect($targets)->firstWhere('target', 'playoffs') == [
            'target' => 'playoffs',
            'total' => fdiv($a + $b, CLINCH_WEEKS_SIMS),
            'weeks' => [
                ['week' => $first, 'p' => fdiv($a, CLINCH_WEEKS_SIMS), 'by' => fdiv($a, CLINCH_WEEKS_SIMS)],
                ['week' => $second, 'p' => fdiv($b, CLINCH_WEEKS_SIMS), 'by' => fdiv($a + $b, CLINCH_WEEKS_SIMS)],
            ],
        ]));

    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('clinchers.week', $first)
        ->where('clinchers.targets.playoffs', function ($list) use ($slug, $a) {
            $chances = collect($list)->pluck('p');

            return $chances->all() === $chances->sortDesc()->values()->all()
                && $chances->every(fn ($c) => $c > 0)
                && collect($list)->firstWhere('slug', $slug)['p'] == fdiv($a, CLINCH_WEEKS_SIMS);
        }));
});

it('takes the next week\'s chances in once this week is down to its last two games, as the team page has them by then', function () {
    $week = Game::where('week', $this->firstWeek)->orderBy('start_at')->orderBy('sc_game_id')->get();
    foreach ($week->slice(0, 14) as $g) {
        $g->update(['status' => 'final', 'home_score' => 24, 'away_score' => 17]);
    }
    ($this->run)(CarbonImmutable::parse($week[13]->start_at)->addHours(4));
    app(ClinchWeeksRunner::class)->run($this->season->id);
    $teams = ClinchWeekOdds::where('target', 'playoffs')->distinct()->pluck('season_team_id');

    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('clinchers.week', $this->firstWeek + 1)
        ->where('clinchers.targets.playoffs', function ($list) use ($teams) {
            if (count($list) !== $teams->count()) {
                return false;
            }
            foreach ($list as $c) {
                $team = SeasonTeam::whereRelation('team', 'slug', $c['slug'])->firstOrFail();
                $odds = app(ClinchWeeks::class)->forTeam($this->season, ($this->current)(), $team);
                if (collect($odds['targets'])->firstWhere('target', 'playoffs')['weeks'][1]['by'] != $c['p']) {
                    return false;
                }
            }

            return true;
        }));
});

it('shows the latest run on the current games, dated once the odds have moved, and none once a result is in', function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    fakeOdds(pHome: 0.62);
    ($this->run)($this->kickoff->subMinutes(30));

    $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('clinch_weeks.as_of', fn ($asOf) => is_string($asOf)));
    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('clinchers.as_of', fn ($asOf) => is_string($asOf)));

    $game = Game::where('status', 'scheduled')->orderBy('start_at')->orderBy('sc_game_id')->firstOrFail();
    $game->update(['status' => 'final', 'home_score' => 24, 'away_score' => 17]);
    ($this->run)(CarbonImmutable::parse($game->start_at)->addHours(4));

    $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page->where('clinch_weeks', null));
    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page->where('clinchers', null));
});

it('shows none once a game left has moved to another week, though no result has changed', function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    $before = ($this->current)();
    Game::where('status', 'scheduled')->where('week', $this->firstWeek + 1)->orderBy('sc_game_id')->firstOrFail()->update(['week' => $this->firstWeek]);
    ($this->run)($this->kickoff->subMinutes(30));

    expect(($this->current)()->id)->not->toBe($before->id)
        ->and(($this->current)()->results_sha256)->toBe($before->results_sha256);
    $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page->where('clinch_weeks', null));
});

it('lists a target still open that no sim had, and leaves out what was settled before any game', function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    $snapshot = ($this->current)();
    $ids = InputBuilder::engineTeamIds($this->season);
    // A team with a division still open: no sim having it win the division must not read as settled.
    $teamId = ClinchWeekOdds::where('target', 'division')->value('season_team_id');
    ClinchWeekOdds::where('season_team_id', $teamId)->where('target', 'division')->delete();
    $team = SeasonTeam::with('team')->findOrFail($teamId);
    $odds = app(ClinchWeeks::class)->forTeam($this->season, $snapshot, $team);
    expect(collect($odds['targets'])->pluck('target'))->not->toContain('division')
        ->and($odds['unseen'])->toContain('division')
        // No clinch statuses yet, so the page says an unseen one may already be out of reach.
        ->and($odds['statuses'])->toBeFalse();

    // One that had clinched a playoff spot already: neither it nor elimination is listed.
    $decided = collect($snapshot->diagnostics['clinch_weeks']['decided'])->filter(fn ($targets) => in_array('playoffs', $targets, true))->keys()->first();
    expect($decided)->not->toBeNull();
    $clinched = SeasonTeam::findOrFail(array_search($decided, $ids, true));
    $odds = app(ClinchWeeks::class)->forTeam($this->season, $snapshot, $clinched);
    expect(collect($odds['targets'])->pluck('target')->merge($odds['unseen']))->not->toContain('playoffs')->not->toContain('eliminated')
        // Said as already had, while the statuses shown don't have it: none are in yet.
        ->and($odds['already'])->toContain('playoffs');

    // Once the statuses shown have it, the clinching status says it and the table doesn't again.
    $snapshot->update(['clinch_status' => Snapshot::CLINCH_DONE]);
    ClinchStatus::create(['snapshot_id' => $snapshot->id, 'season_team_id' => $clinched->id, 'target' => 'playoffs', 'status' => 'clinched', 'method_version' => 'test']);
    $odds = app(ClinchWeeks::class)->forTeam($this->season, $snapshot->refresh(), $clinched);
    expect($odds['already'])->not->toContain('playoffs');
});

it('finds the run again when the one it found is pruned while it reads, rather than show no chances', function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    $team = SeasonTeam::whereRelation('team', 'slug', 'buffalo-bills')->firstOrFail();
    $pruned = false;
    DB::listen(function (QueryExecuted $query) use (&$pruned): void {
        if (! $pruned && str_contains($query->sql, 'from "snapshots"') && str_contains($query->sql, 'clinch_week_odds')) {
            $pruned = true;
            ClinchWeekOdds::query()->delete(); // as a prune would, once newer runs are in
        }
    });

    $odds = app(ClinchWeeks::class)->forTeam($this->season, ($this->current)(), $team);

    expect($pruned)->toBeTrue()->and($odds)->toBeNull();
});

it('writes a snapshot\'s run once, however its deliveries overlap, and keeps the season\'s two latest runs', function () {
    $real = app(EngineCli::class);
    $calls = 0;
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use ($real, &$calls): void {
        $engine->shouldReceive('clinchWeeks')->andReturnUsing(function (...$args) use ($real, &$calls): array {
            if (++$calls === 1) {
                // A second delivery runs and writes while the first is still in the engine.
                app(ClinchWeeksRunner::class)->run($this->season->id);
            }

            return $real->clinchWeeks(...$args);
        });
    });

    app(ClinchWeeksRunner::class)->run($this->season->id);
    app(ClinchWeeksRunner::class)->run($this->season->id); // already run: not again
    expect($calls)->toBe(2)
        ->and(ClinchWeekOdds::distinct()->pluck('snapshot_id')->all())->toBe([($this->current)()->id]);

    $runs = [($this->current)()->id];
    foreach ([0.6, 0.62] as $i => $pHome) {
        fakeOdds(pHome: $pHome);
        ($this->run)($this->kickoff->subMinutes(40 - 10 * $i));
        app(ClinchWeeksRunner::class)->run($this->season->id);
        $runs[] = ($this->current)()->id;
    }

    expect(ClinchWeekOdds::distinct()->orderBy('snapshot_id')->pluck('snapshot_id')->all())->toBe(collect($runs)->slice(1)->sort()->values()->all());
});

it('never prunes a run another job writes while it prunes', function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    fakeOdds(pHome: 0.6);
    ($this->run)($this->kickoff->subMinutes(40));
    app(ClinchWeeksRunner::class)->run($this->season->id);
    fakeOdds(pHome: 0.62);
    ($this->run)($this->kickoff->subMinutes(30));
    $newest = ($this->current)()->id;
    $landed = false;
    DB::listen(function (QueryExecuted $query) use (&$landed): void {
        if (! $landed && str_contains($query->sql, 'from "snapshots"') && str_contains($query->sql, 'clinch_week_odds')) {
            $landed = true; // the newest run lands between this prune's read and its delete
            app(ClinchWeeksRunner::class)->run($this->season->id);
        }
    });

    ClinchWeekOdds::prune($this->season->id);

    expect($landed)->toBeTrue()->and(ClinchWeekOdds::where('snapshot_id', $newest)->exists())->toBeTrue();
});

it('replays only the sims the snapshot ran, leaves one of another engine to a worker running it, and retries a run that finished none', function () {
    app(SnapshotRunner::class)->run($this->season, $this->kickoff->subMinutes(30), 'manual', 'live', sims: 50, sync: false);
    app(ClinchWeeksRunner::class)->run($this->season->id);
    expect(($this->current)()->diagnostics['clinch_weeks']['sims'])->toBe(50);

    fakeOdds(pHome: 0.6);
    ($this->run)($this->kickoff->subMinutes(20));
    $this->partialMock(EngineCli::class, function (MockInterface $engine): void {
        $engine->shouldReceive('build')->andReturn('another build');
        $engine->shouldNotReceive('clinchWeeks');
    });
    // The job a worker on another build gets is handed on, for a worker on the snapshot's build.
    $job = (new ComputeClinchWeeks($this->season->id, 60000))->withFakeQueueInteractions();
    $job->handle(app(ClinchWeeksRunner::class));
    $job->assertReleased(ComputeClinchWeeks::HAND_ON_SECONDS);
    expect(($this->current)()->diagnostics)->not->toHaveKey('clinch_weeks');
    // A worker on the snapshot's own engine still runs it.
    $this->app->forgetInstance(EngineCli::class);
    app(ClinchWeeksRunner::class)->run($this->season->id);
    expect(($this->current)()->diagnostics['clinch_weeks']['sims'])->toBe(CLINCH_WEEKS_SIMS);

    $this->partialMock(EngineCli::class, function (MockInterface $engine): void {
        $engine->shouldReceive('clinchWeeks')->andReturn([
            'sims' => 0, 'requested' => CLINCH_WEEKS_SIMS, 'weeks' => [$this->firstWeek, $this->firstWeek + 1], 'teams' => [],
            'decided' => [], 'undecided' => [], 'runtime_ms' => 1, 'diagnostics' => ['stopped' => true],
        ]);
    });
    fakeOdds(pHome: 0.62);
    ($this->run)($this->kickoff->subMinutes(10));
    expect(fn () => app(ClinchWeeksRunner::class)->run($this->season->id))->toThrow(SnapshotException::class, 'finished no sim');
    expect(($this->current)()->diagnostics)->not->toHaveKey('clinch_weeks');
});

it("fits its time limit within its queue's reservation, never past the configured one, and queues none that can't fit", function () {
    config(['queue.default' => 'redis', 'queue.connections.redis.retry_after' => 400, 'snapshots.clinch_weeks.total_ms' => 300000]);
    expect(ClinchWeeksRunner::totalMs())->toBe(190000);
    config(['queue.connections.redis.retry_after' => 660]);
    expect(ClinchWeeksRunner::totalMs())->toBe(300000);
    config(['snapshots.clinch_weeks.total_ms' => 100000]);
    expect(ClinchWeeksRunner::totalMs())->toBe(100000);
    config(['queue.default' => 'sync']);
    expect(ClinchWeeksRunner::totalMs())->toBe(100000);

    // The job's timeout is fixed with the limit it was queued with.
    expect((new ComputeClinchWeeks($this->season->id, 190000))->timeout)->toBe(190 + ComputeClinchWeeks::MARGIN_SECONDS);

    // A failover connection is held to the shortest reservation it sends to.
    config(['queue.default' => 'failover', 'queue.connections.database.retry_after' => 400]);
    expect(ClinchWeeksRunner::totalMs())->toBe(100000);
    config(['queue.connections.database.retry_after' => 90]);
    expect(ClinchWeeksRunner::totalMs())->toBeNull();

    config(['queue.default' => 'redis', 'queue.connections.redis.retry_after' => 90]);
    expect(ClinchWeeksRunner::totalMs())->toBeNull();
    Queue::fake();
    ClinchWeeksRunner::queue(($this->current)());
    Queue::assertNotPushed(ComputeClinchWeeks::class);
});

it("shows no week's list while the games pages list for this week aren't the run's", function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page->where('clinchers.week', $this->firstWeek));
    $week = Game::where('week', $this->firstWeek)->orderBy('start_at')->orderBy('sc_game_id')->get();

    // Moved in the mirror, not yet published: one of next week's games into this week, the same week.
    $moved = Game::where('week', $this->firstWeek + 1)->orderBy('sc_game_id')->firstOrFail();
    $moved->update(['week' => $this->firstWeek]);
    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page->where('week.week', $this->firstWeek)->where('clinchers', null));

    // Back as it was, the list is back; then most of this week out, so this week takes the next one in.
    $moved->update(['week' => $this->firstWeek + 1]);
    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page->where('clinchers.week', $this->firstWeek));
    $week->slice(2)->each(fn (Game $g) => $g->update(['week' => $this->firstWeek + 1]));
    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page->where('week.week', $this->firstWeek + 1)->where('clinchers', null));
});

it('leaves out a target the clinch statuses have settled, though no sim had it', function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    $snapshot = ($this->current)();
    $teamId = ClinchWeekOdds::where('target', 'division')->value('season_team_id');
    ClinchWeekOdds::where('season_team_id', $teamId)->where('target', 'top_seed')->delete();
    $snapshot->update(['clinch_status' => Snapshot::CLINCH_DONE]);
    foreach (['playoffs' => 'alive', 'division' => 'alive', 'top_seed' => 'eliminated'] as $target => $status) {
        ClinchStatus::create(['snapshot_id' => $snapshot->id, 'season_team_id' => $teamId, 'target' => $target, 'status' => $status, 'method_version' => 'test']);
    }

    $odds = app(ClinchWeeks::class)->forTeam($this->season, $snapshot->refresh(), SeasonTeam::findOrFail($teamId));

    expect(collect($odds['targets'])->pluck('target')->merge($odds['unseen'])->merge($odds['unknown']))->not->toContain('top_seed')
        ->and(collect($odds['targets'])->pluck('target'))->toContain('division')
        ->and($odds['statuses'])->toBeTrue();
});

it('leaves a target open while the status that settles it rests on the solver alone', function () {
    app(ClinchWeeksRunner::class)->run($this->season->id);
    $snapshot = ($this->current)();
    $teamId = ClinchWeekOdds::where('target', 'division')->value('season_team_id');
    ClinchWeekOdds::where('season_team_id', $teamId)->where('target', 'top_seed')->delete();
    $snapshot->update(['clinch_status' => Snapshot::CLINCH_DONE]);
    foreach (['playoffs' => 'alive', 'division' => 'alive', 'top_seed' => 'eliminated'] as $target => $status) {
        ClinchStatus::create(['snapshot_id' => $snapshot->id, 'season_team_id' => $teamId, 'target' => $target, 'status' => $status, 'by_solver' => $target === 'top_seed', 'method_version' => 'test']);
    }
    $unseen = fn (): array => app(ClinchWeeks::class)->forTeam($this->season, $snapshot->refresh(), SeasonTeam::findOrFail($teamId))['unseen'];

    expect($unseen())->toContain('top_seed');

    ClinchStatus::where('target', 'top_seed')->update(['reproof' => SolverReproof::CONFIRMED]);
    expect($unseen())->not->toContain('top_seed');
});
