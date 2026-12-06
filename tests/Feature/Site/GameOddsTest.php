<?php

// Odds by each remaining game's result on the pages (features/13): the 2024 season with its last two weeks (32 games)
// left, run through the engine.

use App\Jobs\ComputePairedOdds;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\GameConditional;
use App\Models\GamePairedOdds;
use App\Models\SeasonTeam;
use App\Services\Site\GameOdds;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\PairedOddsRunner;
use App\Services\Snapshots\SnapshotRunner;
use Carbon\CarbonImmutable;
use Illuminate\Database\Events\QueryExecuted;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Process;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;
use Inertia\Testing\AssertableInertia as Assert;
use Mockery\MockInterface;

require_once __DIR__.'/../Snapshots/helpers.php';

beforeEach(function () {
    if (! is_file(base_path('packages/cli/dist/simulate.mjs')) || ! is_file(base_path('packages/cli/dist/standings.mjs'))) {
        Process::path(base_path())->run(['node', 'packages/cli/build.mjs'])->throw();
    }
    config(['services.sportscrunch.url' => 'https://sportscrunch.test', 'services.sportscrunch.token' => 'test-token', 'inertia.ssr.enabled' => false]);
    Storage::fake('local');
    Queue::fake(); // no clinch or scenarios jobs: these pages don't need them
    $this->season = seedMirror2024(unplayed: 32);
    registerOddsFake();
    $this->run = fn (CarbonImmutable $asOf) => app(SnapshotRunner::class)->run($this->season, $asOf, 'manual', 'live', sims: 2000, sync: false);
    $this->firstWeek = (int) Game::where('status', 'scheduled')->min('week');
});

it('shows this week\'s games with both teams\' odds now, if they win and if they lose', function () {
    ($this->run)(CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour());

    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Week')
        ->where('week.week', $this->firstWeek)
        ->has('week.games', 16)
        ->where('week.games', fn ($games) => collect($games)->every(fn ($g) => $g['week'] === $this->firstWeek
            && collect(['home', 'away'])->every(fn ($side) => $g[$side]['now'] !== null && $g[$side]['win'] !== null && $g[$side]['lose'] !== null)))
        ->has('week.games.0.home', fn (Assert $side) => $side
            ->hasAll(['name', 'abbreviation', 'slug', 'now', 'win', 'lose'])
            ->has('win', 3)
            ->etc()));
});

it('lists a team\'s games this week, its own games left and the biggest other games after this week', function () {
    ($this->run)(CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour());
    $team = SeasonTeam::whereRelation('team', 'slug', 'buffalo-bills')->firstOrFail();
    $own = Game::where('status', 'scheduled')->where(fn ($q) => $q->where('home_season_team_id', $team->id)->orWhere('away_season_team_id', $team->id))->count();

    $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Team')
        ->where('game_odds.week', $this->firstWeek)
        ->has('game_odds.rooting', 16)
        ->has('game_odds.schedule', $own)
        ->where('game_odds.rooting', function ($games) {
            $games = collect($games);
            $mattering = $games->takeWhile(fn ($g) => $g['swing']['matters']);
            $swings = $mattering->map(fn ($g) => abs($g['swing']['value']))->all();

            // Those that matter first, biggest first, each with a side to root for; then the rest.
            return $swings === collect($swings)->sortDesc()->values()->all()
                && $mattering->every(fn ($g) => $g['root_for'] !== null)
                && $games->slice($mattering->count())->every(fn ($g) => ! $g['swing']['matters'] && $g['root_for'] === null);
        })
        ->where('game_odds.others', fn ($games) => count($games) <= GameOdds::OTHER_GAMES
            && collect($games)->every(fn ($g) => ! $g['own'] && $g['week'] > $this->firstWeek && $g['swing']['matters'])));
});

it('takes the next week\'s games in once this week is down to its last two', function () {
    $week = Game::where('week', $this->firstWeek)->orderBy('start_at')->orderBy('sc_game_id')->get();
    foreach ($week->slice(0, 14) as $g) {
        $g->update(['status' => 'final', 'home_score' => 24, 'away_score' => 17]);
    }
    ($this->run)(CarbonImmutable::parse($week[13]->start_at)->addHours(4));

    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('week.week', $this->firstWeek + 1)
        ->has('week.games', 18));
});

it('says how much each game moves a team, beyond the noise, from its odds by result', function () {
    ($this->run)(CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour());
    $snapshot = CurrentSnapshot::find($this->season->id)->snapshot;
    $window = Game::where('week', $this->firstWeek)->orderBy('start_at')->orderBy('sc_game_id')->get();
    $own = $window->first();
    $team = $own->awayTeam; // away, to pin the sign of its own game
    $others = $window->reject(fn (Game $g): bool => in_array($team->id, [$g->home_season_team_id, $g->away_season_team_id], true))->values();
    GameConditional::where('season_team_id', $team->id)->delete();
    // Every row of a game has its sims; the team's row, when given, has its counts by result: [if home wins, if away wins].
    $set = function (Game $g, int $sims, ?array $counts) use ($snapshot, $team): void {
        GameConditional::where('game_id', $g->id)->update(['sims_home' => $sims, 'sims_away' => $sims, 'sims_tie' => 0]);
        if ($counts === null) {
            return;
        }
        $row = ['snapshot_id' => $snapshot->id, 'game_id' => $g->id, 'season_team_id' => $team->id, 'sims_home' => $sims, 'sims_away' => $sims, 'sims_tie' => 0];
        foreach (GameConditional::TARGETS as $target) {
            [$home, $away] = $counts[$target] ?? [0, 0];
            $row += ["{$target}_home" => $home, "{$target}_away" => $away, "{$target}_tie" => 0];
        }
        GameConditional::create($row);
    };
    $set($own, 50000, ['playoffs' => [10000, 40000]]);              // its own game: 80% if it wins, 20% if it loses
    $set($others[0], 50000, ['playoffs' => [30000, 27500]]);        // 5 points, tight: root for the home team
    $set($others[1], 50000, ['playoffs' => [25250, 25000]]);        // half a point: under the floor
    $set($others[2], 300, ['playoffs' => [159, 150]]);              // 3 points from 300 sims each: inside the noise
    $set($others[3], 100, ['playoffs' => [60, 30]]);                // too few sims to say
    $set($others[4], 100, null);                                    // too few sims, the team reaching nothing either way
    $set($others[5], 1000, ['playoffs' => [530, 500], 'division' => [20, 0]]); // a noisy 3 points, a clear 2 at division

    $odds = app(GameOdds::class)->forTeam($this->season, $snapshot, $team);
    $rooting = collect($odds['rooting'])->keyBy('id');

    // Those that matter first, biggest first.
    expect(collect($odds['rooting'])->take(4)->pluck('id')->all())->toBe([$own->id, $others[0]->id, $others[5]->id, $others[1]->id])
        ->and(collect($odds['rooting'])->where('swing.matters', true))->toHaveCount(3);
    expect($rooting[$own->id]['swing']['value'])->toEqualWithDelta(-0.6, 1e-9)
        ->and($rooting[$own->id]['root_for']['slug'])->toBe($team->team->slug)
        ->and($rooting[$others[0]->id]['swing'])->toMatchArray(['target' => 'playoffs', 'matters' => true])
        ->and($rooting[$others[0]->id]['swing']['value'])->toEqualWithDelta(0.05, 1e-9)
        ->and($rooting[$others[0]->id]['root_for']['slug'])->toBe($others[0]->homeTeam->team->slug)
        ->and($rooting[$others[1]->id]['swing'])->toMatchArray(['matters' => false])
        ->and($rooting[$others[2]->id]['swing'])->toMatchArray(['matters' => false])
        ->and($rooting[$others[2]->id]['swing']['value'])->toEqualWithDelta(0.03, 1e-9)
        ->and($rooting[$others[3]->id])->toMatchArray(['swing' => null, 'root_for' => null, 'if_home' => null])
        ->and($rooting[$others[4]->id])->toMatchArray(['swing' => null, 'if_home' => null, 'if_away' => null])
        ->and($rooting[$others[5]->id]['swing'])->toMatchArray(['target' => 'division', 'matters' => true])
        ->and($rooting[$others[5]->id]['swing']['value'])->toEqualWithDelta(0.02, 1e-9);
    // A game where the team reaches nothing either way, with enough sims: 0% under each result, not mattering.
    expect($rooting[$others[6]->id]['if_home'])->toBe(['playoffs' => 0.0, 'division' => 0.0, 'top_seed' => 0.0])
        ->and($rooting[$others[6]->id]['swing'])->toMatchArray(['value' => 0.0, 'matters' => false]);

    // On its schedule, from its side: winning (the away team winning) is worth 60 points.
    $mine = collect($odds['schedule'])->firstWhere('id', $own->id);
    expect($mine['at_home'])->toBeFalse()
        ->and($mine['win']['playoffs'])->toEqualWithDelta(0.8, 1e-9)
        ->and($mine['lose']['playoffs'])->toEqualWithDelta(0.2, 1e-9)
        ->and($mine['swing']['value'])->toEqualWithDelta(0.6, 1e-9);
});

it('says the regular season is over once no game is left', function () {
    Game::where('status', 'scheduled')->update(['status' => 'final', 'home_score' => 24, 'away_score' => 17]);
    ($this->run)(CarbonImmutable::parse(Game::max('start_at'))->addHours(4));

    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page->where('week.week', null)->where('week.games', []));
    $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page->where('game_odds', null));
});

it('shows nothing by game result for a snapshot from before the counts', function () {
    ($this->run)(CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour());
    GameConditional::query()->delete();
    CurrentSnapshot::find($this->season->id)->snapshot->update(['engine_version' => '0.1.0']);

    $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page->where('week', null));
    $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page->where('game_odds', null));
});

describe('paired runs for this week\'s games', function () {
    beforeEach(function () {
        config(['snapshots.paired.sims' => 400]);
        ($this->run)(CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour());
        $this->snapshot = CurrentSnapshot::find($this->season->id)->snapshot;
    });

    it('are queued for a snapshot that becomes current, and force each of this week\'s games both ways', function () {
        Queue::assertPushed(ComputePairedOdds::class, fn (ComputePairedOdds $job): bool => $job->snapshotId === $this->snapshot->id);

        app(PairedOddsRunner::class)->run($this->snapshot);

        $week = Game::where('week', $this->firstWeek)->orderBy('id')->pluck('id')->all();
        expect(GamePairedOdds::distinct()->orderBy('game_id')->pluck('game_id')->all())->toBe($week)
            ->and(GamePairedOdds::where('sims', '!=', 400)->exists())->toBeFalse()
            ->and($this->snapshot->refresh()->diagnostics['paired'])->toMatchArray(['sims' => 400, 'games' => 16]);
        // Forced both ways, every row's disagreements cover its difference.
        foreach (GamePairedOdds::all() as $row) {
            foreach (GameConditional::TARGETS as $target) {
                expect($row->{"{$target}_discordant"})->toBeGreaterThanOrEqual(abs($row->{"{$target}_home"} - $row->{"{$target}_away"}));
            }
        }

        $this->get('/nfl/week')->assertOk()->assertInertia(fn (Assert $page) => $page
            ->where('week.games', fn ($games) => collect($games)->every(fn ($g) => $g['forced'])));
        $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page
            ->where('game_odds.rooting', fn ($games) => collect($games)->every(fn ($g) => $g['forced']))
            ->where('game_odds.schedule', fn ($games) => collect($games)->every(fn ($g) => $g['forced'] === ($g['week'] === $this->firstWeek))));
    });

    it('are skipped once the snapshot is no longer current', function () {
        fakeOdds(pHome: 0.62);
        ($this->run)(CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subMinutes(30));

        app(PairedOddsRunner::class)->run($this->snapshot);

        expect(GamePairedOdds::count())->toBe(0);
    });

    it('never show a team at 0 in games whose paired runs land while its page is being read', function () {
        $team = SeasonTeam::whereRelation('team', 'slug', 'buffalo-bills')->firstOrFail();
        $landed = false;
        DB::listen(function (QueryExecuted $query) use (&$landed): void {
            if (! $landed && str_contains($query->sql, 'game_paired_odds')) {
                $landed = true;
                app(PairedOddsRunner::class)->run($this->snapshot);
            }
        });

        $odds = app(GameOdds::class)->forTeam($this->season, $this->snapshot, $team);

        expect($landed)->toBeTrue()->and(GamePairedOdds::exists())->toBeTrue();
        // The batch landed after the read of which games are paired, so this read uses the counts throughout.
        $own = collect($odds['rooting'])->firstWhere('own', true);
        expect($own['forced'])->toBeFalse()
            ->and($own['if_home']['playoffs'] + $own['if_away']['playoffs'])->toBeGreaterThan(0.0);
    });

    it('are written once when two deliveries of the job overlap', function () {
        $real = app(EngineCli::class);
        $nested = false;
        $this->partialMock(EngineCli::class, function (MockInterface $engine) use ($real, &$nested): void {
            $engine->shouldReceive('paired')->andReturnUsing(function (...$args) use ($real, &$nested): array {
                if (! $nested) {
                    $nested = true; // the second delivery runs and writes while the first is still in the engine
                    app(PairedOddsRunner::class)->run($this->snapshot);
                }

                return $real->paired(...$args);
            });
        });

        app(PairedOddsRunner::class)->run($this->snapshot);

        expect($nested)->toBeTrue()
            ->and(GamePairedOdds::distinct()->count('game_id'))->toBe(16);
    });

    it('count a swing of exactly a point, either way, as a point', function () {
        app(PairedOddsRunner::class)->run($this->snapshot);
        [$first, $second] = Game::where('week', $this->firstWeek)->orderBy('start_at')->orderBy('sc_game_id')->take(2)->get();
        $team = SeasonTeam::whereNotIn('id', [$first->home_season_team_id, $first->away_season_team_id, $second->home_season_team_id, $second->away_season_team_id])->orderBy('id')->first();
        GamePairedOdds::where('season_team_id', $team->id)->whereIn('game_id', [$first->id, $second->id])->delete();
        GamePairedOdds::whereIn('game_id', [$first->id, $second->id])->update(['sims' => 20000]);
        foreach ([[$first, 5800, 5600], [$second, 5600, 5800]] as [$game, $home, $away]) {
            GamePairedOdds::create([
                'snapshot_id' => $this->snapshot->id, 'game_id' => $game->id, 'season_team_id' => $team->id, 'sims' => 20000,
                'playoffs_home' => $home, 'playoffs_away' => $away, 'playoffs_discordant' => 200,
                'division_home' => 0, 'division_away' => 0, 'division_discordant' => 0,
                'top_seed_home' => 0, 'top_seed_away' => 0, 'top_seed_discordant' => 0,
            ]);
        }

        $rooting = collect(app(GameOdds::class)->forTeam($this->season, $this->snapshot, $team)['rooting'])->keyBy('id');

        expect($rooting[$first->id]['swing'])->toMatchArray(['value' => 0.01, 'matters' => true])
            ->and($rooting[$second->id]['swing'])->toMatchArray(['value' => -0.01, 'matters' => true]);
    });

    it('measure a swing with the paired standard error, small enough to show a point', function () {
        app(PairedOddsRunner::class)->run($this->snapshot);
        $game = Game::where('week', $this->firstWeek)->orderBy('start_at')->orderBy('sc_game_id')->first();
        $team = SeasonTeam::whereNotIn('id', [$game->home_season_team_id, $game->away_season_team_id])->orderBy('id')->first();
        GamePairedOdds::where('game_id', $game->id)->update(['sims' => 1000]);
        GamePairedOdds::where('game_id', $game->id)->where('season_team_id', $team->id)->delete();
        // 1.2 points, the two runs disagreeing in 12 of 1,000 sims: about ±0.34, where counting would give ±2.2.
        GamePairedOdds::create([
            'snapshot_id' => $this->snapshot->id, 'game_id' => $game->id, 'season_team_id' => $team->id, 'sims' => 1000,
            'playoffs_home' => 512, 'playoffs_away' => 500, 'playoffs_discordant' => 12,
            'division_home' => 0, 'division_away' => 0, 'division_discordant' => 0,
            'top_seed_home' => 0, 'top_seed_away' => 0, 'top_seed_discordant' => 0,
        ]);

        $rooting = collect(app(GameOdds::class)->forTeam($this->season, $this->snapshot, $team)['rooting'])->keyBy('id');

        expect($rooting[$game->id]['forced'])->toBeTrue()
            ->and($rooting[$game->id]['swing'])->toMatchArray(['target' => 'playoffs', 'matters' => true])
            ->and($rooting[$game->id]['swing']['value'])->toEqualWithDelta(0.012, 1e-9)
            ->and($rooting[$game->id]['swing']['se'])->toEqualWithDelta(sqrt((0.012 - 0.012 ** 2) / 1000), 1e-9)
            ->and($rooting[$game->id]['if_home']['playoffs'])->toEqualWithDelta(0.512, 1e-9)
            ->and($rooting[$game->id]['root_for']['slug'])->toBe($game->homeTeam->team->slug);
    });
});
