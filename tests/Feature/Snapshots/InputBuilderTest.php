<?php

use App\Models\Game;
use App\Services\Snapshots\InputBuilder;
use App\Services\Snapshots\SnapshotException;
use App\Services\SportsCrunch\SportsCrunchClient;
use Carbon\CarbonImmutable;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;

require_once __DIR__.'/helpers.php';

beforeEach(function () {
    config(['services.sportscrunch.url' => 'https://sportscrunch.test', 'services.sportscrunch.token' => 'test-token']);
    $this->season = seedMirror2024(unplayed: 16);
    registerOddsFake();
    // Just before the first unplayed game.
    $this->asOf = CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour();
});

it('builds teams, results, remaining games and the matchup matrix as the engine expects', function () {
    $input = app(InputBuilder::class)->build($this->season, $this->asOf, 'seed-1', 500);

    expect($input)->toMatchArray(['schema' => 'sim-input/1', 'league' => 'nfl', 'season' => 2024, 'current_week' => 17])
        ->and($input['params'])->toBe(['sims' => 500, 'seed' => 'seed-1', 'tie_rate' => 0.00373, 'drift' => 'nfl-line-drift@v2'])
        ->and($input['teams'])->toHaveCount(32)
        ->and($input['teams'][0])->toBe(['id' => 'nfl-ari', 'name' => 'Arizona Cardinals', 'conference' => 'NFC', 'division' => 'NFC West']);

    $byStatus = collect($input['games'])->groupBy('status');
    expect($byStatus['final'])->toHaveCount(256)->and($byStatus['scheduled'])->toHaveCount(16);
    expect($byStatus['final'][0])->toHaveKeys(['home_score', 'away_score'])->not->toHaveKey('p_home');
    $scheduled = $byStatus['scheduled'][0];
    expect($scheduled)->toMatchArray(['week' => 17, 'p_home' => 0.57])
        ->and($scheduled['p_source'])->toBe((int) substr($scheduled['id'], 3) % 2 === 1 ? 'projected' : 'market');

    // Matrix rows follow SportsCrunch's team order, labeled with engine IDs.
    expect($input['matchups'])->toMatchArray(['source' => 'sportscrunch', 'model' => 'test'])
        ->and($input['matchups']['teams'][0])->toBe('nfl-buf')
        ->and($input['matchups']['home'][0][1])->toBe(0.56)
        ->and($input['matchups']['home'][0][0])->toBeNull();
});

it('treats a game that is final now but started after as_of as unplayed', function () {
    $later = CarbonImmutable::parse(Game::where('status', 'final')->max('start_at'))->subDays(3);

    $input = app(InputBuilder::class)->build($this->season, $later, 'seed', 500);

    $unplayed = collect($input['games'])->where('status', 'scheduled');
    expect($unplayed->count())->toBeGreaterThan(16)
        ->and($unplayed->every(fn (array $g): bool => CarbonImmutable::parse($g['start'])->gte($later)))->toBeTrue();
});

it('gives a game that kicked off without a result yet its odds from just before kickoff', function () {
    $game = Game::where('status', 'scheduled')->orderBy('start_at')->orderBy('sc_game_id')->first();
    $game->update(['status' => 'live']);
    $kickoff = CarbonImmutable::parse($game->start_at);

    $input = app(InputBuilder::class)->build($this->season, $kickoff->addHour(), 'seed', 500);

    expect(collect($input['games'])->firstWhere('id', "sc-{$game->sc_game_id}"))
        ->toMatchArray(['status' => 'scheduled', 'p_home' => 0.57]);
    Http::assertSent(fn (Request $r): bool => str_contains($r->url(), 'historical-odds?at='.urlencode(SportsCrunchClient::instant($kickoff->subSecond()))));
});

it('asks for each kickoff\'s odds once, keeping every game\'s own and the odds at as_of for games yet to start', function () {
    $scheduled = Game::where('status', 'scheduled')->orderBy('start_at')->orderBy('sc_game_id')->get();
    $first = $scheduled->first();
    $second = $scheduled->first(fn (Game $g): bool => $g->start_at->gt($first->start_at));
    $later = $scheduled->first(fn (Game $g): bool => $g->start_at->gt($second->start_at));
    $first->update(['status' => 'live']);
    $second->update(['status' => 'live']);
    $asOf = CarbonImmutable::parse($second->start_at)->addHour();
    // The odds SportsCrunch gives depend on the instant asked: before the first kickoff, before the second, at as_of.
    fakeOdds(fn (int $id, CarbonImmutable $at): float => match (true) {
        $at->lt($first->start_at) => 0.61,
        $at->lt($second->start_at) => 0.62,
        default => 0.63,
    });

    $games = collect(app(InputBuilder::class)->build($this->season, $asOf, 'seed', 500)['games'])->keyBy('id');

    expect($games["sc-{$first->sc_game_id}"]['p_home'])->toBe(0.61)
        ->and($games["sc-{$second->sc_game_id}"]['p_home'])->toBe(0.62)
        ->and($games["sc-{$later->sc_game_id}"]['p_home'])->toBe(0.63);
    $kickoffs = $scheduled->filter(fn (Game $g): bool => $g->start_at->lte($asOf))->map(fn (Game $g): string => SportsCrunchClient::instant($g->start_at))->unique();
    Http::assertSentCount(2 + $kickoffs->count()); // odds and matrix at as_of, then one call a kickoff
});

it('fails when SportsCrunch has no odds for an unplayed game', function () {
    Game::where('status', 'scheduled')->first()->update(['sc_game_id' => 999999]);

    expect(fn () => app(InputBuilder::class)->build($this->season, $this->asOf, 'seed', 500))
        ->toThrow(SnapshotException::class, 'no odds for game 999999');
});

it('hashes content without as_of, the seed or the probabilities', function () {
    $builder = app(InputBuilder::class);
    $a = $builder->build($this->season, $this->asOf, 'seed-a', 500);
    fakeOdds(pHome: 0.58, matrix: 0.57);
    $b = $builder->build($this->season, $this->asOf->addMinute(), 'seed-b', 500);

    expect(InputBuilder::contentHash($a))->toBe(InputBuilder::contentHash($b))
        ->and(InputBuilder::maxProbabilityChange($a, $b))->toEqualWithDelta(0.01, 1e-9);

    // A result changes the content.
    Game::where('status', 'scheduled')->first()->update(['status' => 'final', 'home_score' => 20, 'away_score' => 17]);
    $c = $builder->build($this->season, $this->asOf->addDays(30), 'seed-c', 500);
    expect(InputBuilder::contentHash($c))->not->toBe(InputBuilder::contentHash($a));
});

describe('what standings and clinch statuses depend on', function () {
    beforeEach(function () {
        $this->input = app(InputBuilder::class)->build($this->season, $this->asOf, 'seed-a', 500);
        // Edits one game of the input: the first final one, or the first scheduled one.
        $this->edit = function (string $status, callable $change): array {
            $input = $this->input;
            $k = collect($input['games'])->search(fn (array $g): bool => $g['status'] === $status);
            $input['games'][$k] = $change($input['games'][$k]);

            return $input;
        };
    });

    it('hashes alignment, schedule, results and the standings build, and nothing else', function () {
        $hash = fn (array $input, string $build = 'build-1'): string => InputBuilder::standingsHash($input, $build);
        $base = $hash($this->input);

        fakeOdds(pHome: 0.6, matrix: 0.6);
        $later = app(InputBuilder::class)->build($this->season, $this->asOf->addMinutes(30), 'seed-b', 900);
        // Rescheduled games (the builder already decided which games count as played) in another order.
        $moved = $this->input;
        $moved['games'] = array_map(fn (array $g): array => ['week' => 99, 'neutral' => true]
            + ($g['status'] === 'scheduled' ? ['start' => '2030-01-01T00:00:00Z'] : []) + $g, array_reverse($moved['games']));
        $moved['teams'] = array_map(fn (array $t): array => ['name' => 'Renamed'] + $t, $moved['teams']);
        expect($hash($later))->toBe($base)->and($hash($moved))->toBe($base);

        $aligned = $this->input;
        $aligned['teams'][0]['division'] = 'NFC East';
        $changed = [
            'build' => $hash($this->input, 'build-2'),
            'alignment' => $hash($aligned),
            'score' => $hash(($this->edit)('final', fn (array $g): array => ['home_score' => $g['home_score'] + 1] + $g)),
            'participants' => $hash(($this->edit)('scheduled', fn (array $g): array => ['away' => $g['home'], 'home' => $g['away']] + $g)),
            'played' => $hash(($this->edit)('scheduled', fn (array $g): array => ['status' => 'final', 'home_score' => 20, 'away_score' => 17] + $g)),
            'canceled' => $hash(($this->edit)('scheduled', fn (array $g): array => ['status' => 'canceled'] + $g)),
        ];
        foreach ($changed as $what => $h) {
            expect($h)->not->toBe($base, $what);
        }
    });

    it('hashes the scenarios on the standings and the week of each game still to play', function () {
        $hash = fn (array $input, string $build = 'build-1'): string => InputBuilder::scenariosHash($input, $build);
        $base = $hash($this->input);

        fakeOdds(pHome: 0.6, matrix: 0.6);
        $later = app(InputBuilder::class)->build($this->season, $this->asOf->addMinutes(30), 'seed-b', 900);
        $reordered = $this->input;
        $reordered['games'] = array_reverse($reordered['games']);
        expect($hash($later))->toBe($base)
            ->and($hash($reordered))->toBe($base)
            ->and($hash(($this->edit)('final', fn (array $g): array => ['week' => 99] + $g)))->toBe($base); // a played game's week

        $changed = [
            'week' => $hash(($this->edit)('scheduled', fn (array $g): array => ['week' => $g['week'] + 1] + $g)),
            'build' => $hash($this->input, 'build-2'),
            'score' => $hash(($this->edit)('final', fn (array $g): array => ['home_score' => $g['home_score'] + 1] + $g)),
        ];
        foreach ($changed as $what => $h) {
            expect($h)->not->toBe($base, $what);
        }
    });

    it('tells new results from corrections and schedule changes', function () {
        $played = ($this->edit)('scheduled', fn (array $g): array => ['status' => 'final', 'home_score' => 20, 'away_score' => 17] + $g);
        $reordered = $played;
        $reordered['games'] = array_reverse($reordered['games']);
        $reordered['teams'] = array_reverse($reordered['teams']);
        expect(InputBuilder::extendsResults($this->input, $this->input))->toBeTrue()
            ->and(InputBuilder::extendsResults($this->input, $played))->toBeTrue()
            ->and(InputBuilder::extendsResults($this->input, $reordered))->toBeTrue()
            ->and(InputBuilder::extendsResults($played, $this->input))->toBeFalse();
        $canceled = ($this->edit)('scheduled', fn (array $g): array => ['status' => 'canceled'] + $g);

        $aligned = $this->input;
        $aligned['teams'][0]['division'] = 'NFC East';
        $dropped = $this->input;
        array_pop($dropped['games']);
        $added = $this->input;
        $added['games'][] = ['id' => 'sc-999999'] + collect($this->input['games'])->firstWhere('status', 'scheduled');
        $renamed = $this->input;
        $renamed['teams'][0]['id'] = 'nfl-xyz';
        $breaks = [
            'reinstated game' => [$canceled, ($this->edit)('scheduled', fn (array $g): array => $g)],
            'added game' => $added,
            'other season' => ['season' => 2025] + $this->input,
            'other team' => $renamed,
            'corrected score' => ($this->edit)('final', fn (array $g): array => ['home_score' => $g['away_score'], 'away_score' => $g['home_score']] + $g),
            'canceled game' => ($this->edit)('scheduled', fn (array $g): array => ['status' => 'canceled'] + $g),
            'other opponent' => ($this->edit)('scheduled', fn (array $g): array => ['away' => $g['home'], 'home' => $g['away']] + $g),
            'removed game' => $dropped,
            'realigned' => $aligned,
        ];
        foreach ($breaks as $what => $later) {
            [$from, $to] = is_array($later) && array_is_list($later) ? $later : [$this->input, $later];
            expect(InputBuilder::extendsResults($from, $to))->toBeFalse($what);
        }
    });
});
