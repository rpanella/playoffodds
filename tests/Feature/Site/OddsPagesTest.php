<?php

// The odds pages on a real snapshot: the 2024 season with week 17 (16 games) left, run through the engine.

use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\Season;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Services\Site\LeagueOdds;
use App\Services\Snapshots\SnapshotRunner;
use Carbon\CarbonImmutable;
use Illuminate\Support\Facades\Process;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;
use Inertia\Testing\AssertableInertia as Assert;

require_once __DIR__.'/../Snapshots/helpers.php';

beforeEach(function () {
    if (! is_file(base_path('packages/cli/dist/simulate.mjs')) || ! is_file(config()->string('snapshots.engine.standings'))) {
        Process::path(base_path())->run(['node', 'packages/cli/build.mjs'])->throw();
    }
    config(['services.sportscrunch.url' => 'https://sportscrunch.test', 'services.sportscrunch.token' => 'test-token', 'inertia.ssr.enabled' => false]);
    Storage::fake('local');
    $this->season = seedMirror2024(unplayed: 16);
    registerOddsFake();
    $this->asOf = CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour();
    app(SnapshotRunner::class)->run($this->season, $this->asOf, 'manual', 'live', sims: 300, sync: false);
});

it('shows the league table grouped by conference and division', function () {
    $this->get('/nfl')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Index')
        ->where('league.code', 'nfl')
        ->where('meta.season', 2024)
        ->where('meta.sims', 300)
        ->has('conferences', 2)
        ->has('conferences.0.divisions', 4)
        ->has('conferences.0.divisions.0.teams', 4)
        ->has('conferences.0.divisions.0.teams.0', fn (Assert $t) => $t
            ->hasAll(['slug', 'name', 'record', 'seed_now', 'wins', 'p_playoffs', 'p_division', 'p_top_seed', 'p_super_bowl', 'p_champion', 'change_1d', 'change_7d', 'clinch'])
            ->has('clinch', 3)
            ->etc()));
});

it('shows each seed and missing the playoffs, summing to one per team', function () {
    $this->get('/nfl/seeds')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Seeds')
        ->has('conferences', 2)
        ->has('conferences.0.teams', 16)
        ->where('conferences.0.teams', fn ($teams) => collect($teams)->every(
            fn ($t) => abs(array_sum($t['p_seed']) + $t['p_miss'] - 1) < 1e-6 && count($t['p_seed']) === 7,
        )));
});

it('shows a team page with the answer sentence, history and schedule', function () {
    $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Team')
        ->where('team.slug', 'buffalo-bills')
        ->where('answer', fn (string $a) => (bool) preg_match('/^The Bills (have a [<>]?\d+(\.\d)?% chance to make the playoffs|have clinched a playoff spot|have been eliminated)/', $a))
        ->has('history', 1)
        ->where('history.0.origin', 'live')
        ->has('games.remaining', 1)
        ->has('games.results', 16)
        ->where('games.remaining.0.p_win', fn ($p) => $p > 0 && $p < 1));
});

it('shows the last clinch statuses while the current snapshot\'s are queued', function () {
    $first = CurrentSnapshot::find($this->season->id)->snapshot;
    $before = ClinchStatus::where('snapshot_id', $first->id)->get()->groupBy('season_team_id');
    expect($before->flatten()->contains('controls_destiny', true))->toBeTrue();

    Queue::fake();
    $current = app(SnapshotRunner::class)->run($this->season, playNextGame(), 'manual', 'live', sims: 300, sync: false)->snapshot;
    expect($current->clinch_status)->toBe(Snapshot::CLINCH_PENDING);

    $rows = app(LeagueOdds::class)->rows($this->season, $current);
    expect($rows)->toHaveCount(32);
    foreach ($rows as $r) {
        expect(collect($r['clinch'])->map(fn (array $c): string => $c['status'])->sortKeys()->all())
            ->toBe($before[$r['id']]->pluck('status', 'target')->sortKeys()->all());
        // A result has come in since, so "controls its own destiny" may no longer hold.
        expect(collect($r['clinch'])->pluck('controls_destiny')->filter(fn ($v): bool => $v !== null))->toBeEmpty();
    }
    $this->get('/methodology')->assertOk()->assertInertia(fn (Assert $page) => $page->where('current.0.clinch_method', 'exact-tiebreaks@2'));
});

it('shows no earlier clinch claims after a corrected score until the search finishes', function () {
    Queue::fake();
    $game = Game::where('status', 'final')->orderByDesc('start_at')->first();
    $game->update(['home_score' => $game->away_score, 'away_score' => $game->home_score]);
    $current = app(SnapshotRunner::class)->run($this->season, $this->asOf->addMinutes(20), 'manual', 'live', sims: 300, sync: false)->snapshot;

    expect(collect(app(LeagueOdds::class)->rows($this->season, $current))->every(fn (array $r): bool => $r['clinch'] === []))->toBeTrue();
    $this->get('/nfl')->assertOk()->assertInertia(fn (Assert $page) => $page->has('conferences.0.divisions.0.teams.0.clinch', 0));
});

it('shows no clinch statuses before the first clinch search finishes', function () {
    $snapshot = CurrentSnapshot::find($this->season->id)->snapshot;
    ClinchStatus::query()->delete();
    $snapshot->update(['clinch_status' => Snapshot::CLINCH_PENDING]);

    $this->get('/nfl')->assertOk()->assertInertia(fn (Assert $page) => $page->has('conferences.0.divisions.0.teams.0.clinch', 0));
    $this->get('/nfl/buffalo-bills')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('answer', fn (string $a) => str_starts_with($a, 'The Bills have a ')));
});

it('shows the clinching scenarios on the team page and for the league', function () {
    $this->get('/nfl/denver-broncos')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Team')
        ->where('scenarios.week', 17)
        ->where('scenarios.carried', [])
        ->where('scenarios.lists.0', fn ($list) => $list['outcome'] === 'clinch' && $list['target'] === 'playoffs'
            && $list['heading'] === 'clinch a playoff spot' && $list['complete'] === true
            && $list['alternatives'] === [
                [['text' => 'DEN win or tie', 'game' => 'KC at DEN', 'carried' => false]],
                [['text' => 'CIN loss or tie', 'game' => 'CIN at PIT', 'carried' => false], ['text' => 'MIA loss or tie', 'game' => 'MIA at NYJ', 'carried' => false]],
            ])
        ->where('scenarios.lists', fn ($lists) => collect($lists)->every(fn ($l) => $l['team']['slug'] === 'denver-broncos')));

    $this->get('/nfl/scenarios')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Scenarios')
        ->where('scenarios.week', 17)
        ->where('scenarios.lists', fn ($lists) => collect($lists)->contains(fn ($l) => $l['team']['slug'] === 'baltimore-ravens'
            && $l['heading'] === 'clinch the AFC North' && $l['alternatives'][1][0]['text'] === 'PIT loss or tie')
            && collect($lists)->contains(fn ($l) => $l['heading'] === 'are eliminated from playoff contention')
            && collect($lists)->every(fn ($l) => $l['alternatives'] !== [])));
});

it('says when a list could not be worked out in time, and leaves out what cannot happen this week', function () {
    $broncos = SeasonTeam::whereRelation('team', 'slug', 'denver-broncos')->value('id');
    ClinchScenario::where(['season_team_id' => $broncos, 'target' => 'division', 'outcome' => 'eliminate'])->delete();
    ClinchScenario::where(['season_team_id' => $broncos, 'target' => 'playoffs', 'outcome' => 'eliminate'])->update(['complete' => false, 'alternatives' => [], 'ways_total' => 0, 'ways_proven' => 0]);
    ClinchScenario::where(['season_team_id' => $broncos, 'target' => 'playoffs', 'outcome' => 'clinch'])->update(['alternatives' => [], 'ways_total' => 0, 'ways_proven' => 0]);

    $this->get('/nfl/denver-broncos')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('scenarios.lists', fn ($lists) => collect($lists)->where('target', 'playoffs')->values()->all() === [[
            'team' => ['name' => 'Denver Broncos', 'short_name' => 'Broncos', 'abbreviation' => 'DEN', 'slug' => 'denver-broncos', 'conference' => 'AFC'],
            'target' => 'playoffs', 'outcome' => 'eliminate', 'heading' => 'are eliminated from playoff contention', 'can' => 'be eliminated from playoff contention',
            'complete' => false, 'more' => 0, 'alternatives' => [],
        ]]));
});

it('shows nothing of a claim that rests on the solver until the search has confirmed it, and never one it contradicted', function (?string $reproof, bool $shown) {
    $broncos = SeasonTeam::whereRelation('team', 'slug', 'denver-broncos')->value('id');
    // Denver's second way into the playoffs rests on the solver, and the list holds it to be proved again.
    $list = ClinchScenario::where(['season_team_id' => $broncos, 'target' => 'playoffs', 'outcome' => 'clinch'])->sole();
    $list->update(['by_solver' => true, 'ways_by_solver' => [false, true], 'solver_kept' => [$list->alternatives[1]], 'kept_reproof' => [$reproof], 'reproof' => $reproof]);
    // A team is out of the playoffs by the solver's word, and Denver controls its destiny by the solver's word.
    $out = ClinchStatus::where(['target' => 'playoffs', 'status' => 'eliminated'])->with('seasonTeam.team')->orderBy('id')->firstOrFail();
    $out->update(['by_solver' => true, 'reproof' => $reproof]);
    $destiny = ClinchStatus::where(['season_team_id' => $broncos, 'target' => 'playoffs'])->sole();
    expect($destiny->controls_destiny)->toBeTrue();
    $destiny->update(['destiny_by_solver' => true, 'destiny_reproof' => $reproof]);

    $this->get('/nfl/denver-broncos')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('scenarios.lists.0', fn ($list) => $list['outcome'] === 'clinch' && $list['target'] === 'playoffs'
            && $list['complete'] === $shown
            // A list with a contradicted way shows none of its ways: the engine contradicted itself on it.
            && array_map(fn ($way) => $way[0]['text'], $list['alternatives']) === match (true) {
                $shown => ['DEN win or tie', 'CIN loss or tie'],
                $reproof === 'contradicted' => [],
                default => ['DEN win or tie'],
            }));
    $clinch = collect(app(LeagueOdds::class)->rows($this->season, CurrentSnapshot::find($this->season->id)->snapshot))->keyBy('id');
    expect($clinch[$out->season_team_id]['clinch']['playoffs']['status'])->toBe($shown ? 'eliminated' : 'alive')
        // A contradicted "controls its destiny" is a "does not"; a pending one is left unsaid.
        ->and($clinch[$broncos]['clinch']['playoffs']['controls_destiny'])->toBe(match ($reproof) {
            'confirmed' => true,
            'contradicted' => false,
            default => null,
        });
    $this->get("/nfl/{$out->seasonTeam->team->slug}")->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('team.clinch.playoffs.status', $shown ? 'eliminated' : 'alive'));
})->with([
    'not searched yet' => [null, false],
    'undecided' => ['undecided', false],
    'undecided after the long search' => ['undecided_long', false],
    'contradicted' => ['contradicted', false],
    'confirmed' => ['confirmed', true],
]);

it('shows no more ways of a list than a page shows and counts the rest, also for a list that was stored whole', function () {
    config(['snapshots.scenarios.ways' => 1]);
    $broncos = SeasonTeam::whereRelation('team', 'slug', 'denver-broncos')->value('id');
    // Denver clinches in two ways. One row as it is written now, with its counts; one as it was before, without.
    $rows = ClinchScenario::where(['season_team_id' => $broncos, 'target' => 'playoffs']);
    expect((clone $rows)->where('outcome', 'clinch')->sole()->alternatives)->toHaveCount(2)
        ->and((clone $rows)->where('outcome', 'eliminate')->sole()->alternatives)->toHaveCount(2);
    (clone $rows)->where('outcome', 'eliminate')->update(['ways_total' => null, 'ways_proven' => null]);

    $this->get('/nfl/denver-broncos')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('scenarios.ways', 1)
        ->where('scenarios.lists', fn ($lists) => collect($lists)->where('target', 'playoffs')
            ->map(fn (array $list): array => [$list['outcome'], count($list['alternatives']), $list['more'], $list['complete']])->values()->all()
            === [['clinch', 1, 1, true], ['eliminate', 1, 1, true]]));

    // A list stored whole whose first way rests on the solver shows its proved way, before the proof and after.
    $whole = (clone $rows)->where('outcome', 'eliminate')->sole();
    $whole->update(['by_solver' => true, 'ways_by_solver' => [true, false], 'solver_kept' => [$whole->alternatives[0]], 'kept_reproof' => [null]]);
    expect($whole->shownAlternatives())->toBe([$whole->alternatives[1]])->and($whole->moreWays())->toBe(0);
    $whole->update(['kept_reproof' => ['confirmed'], 'reproof' => 'confirmed']);
    expect($whole->shownAlternatives())->toBe([$whole->alternatives[1]])->and($whole->moreWays())->toBe(1);

    // A row stored whole that holds a way twice shows and counts it once.
    [$solver, $proved] = $whole->alternatives;
    $whole->update(['alternatives' => [$solver, $solver, $proved], 'ways_by_solver' => [true, true, false]]);
    expect($whole->shownAlternatives())->toBe([$proved])->and($whole->moreWays())->toBe(1);
});

it('leaves out the lists for a target the team has settled since they were worked out', function () {
    // The lists were worked out while the clinch rested on the solver, and so counted as open. Now it is confirmed.
    $broncos = SeasonTeam::whereRelation('team', 'slug', 'denver-broncos')->value('id');
    ClinchStatus::where(['season_team_id' => $broncos, 'target' => 'playoffs'])->sole()
        ->update(['status' => 'clinched', 'controls_destiny' => null, 'by_solver' => true, 'reproof' => 'confirmed']);

    $this->get('/nfl/scenarios')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('scenarios.lists', fn ($lists) => collect($lists)->isNotEmpty()
            && collect($lists)->doesntContain(fn ($l) => $l['team']['slug'] === 'denver-broncos' && $l['target'] === 'playoffs')));
});

it('names the games of the week before carried into the scenarios', function () {
    // As a run with week 16's last two games still to play stores them (ScenarioRunner).
    $carried = Game::where('week', 16)->orderByDesc('start_at')->orderByDesc('sc_game_id')->limit(2)->get()->sortBy([['start_at', 'asc'], ['sc_game_id', 'asc']])->values();
    $snapshot = Snapshot::where('id', CurrentSnapshot::value('snapshot_id'))->sole();
    $snapshot->update(['diagnostics' => array_replace_recursive($snapshot->diagnostics, ['scenarios' => ['carried' => $carried->modelKeys()]])]);
    $label = fn (Game $g): string => SeasonTeam::with('team')->find($g->away_season_team_id)->team->abbreviation.' at '.SeasonTeam::with('team')->find($g->home_season_team_id)->team->abbreviation;

    // A condition on a carried game is flagged, since its teams also play this week.
    $game = $carried[0];
    $home = SeasonTeam::with('team')->find($game->home_season_team_id);
    ClinchScenario::where(['snapshot_id' => $snapshot->id, 'season_team_id' => SeasonTeam::whereRelation('team', 'slug', 'denver-broncos')->value('id'), 'target' => 'playoffs', 'outcome' => 'clinch'])
        ->update(['alternatives' => [[['game_id' => $game->id, 'results' => ['home'], 'season_team_id' => $home->id, 'result' => 'win']]]]);

    $this->get('/nfl/scenarios')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('scenarios.week', 17)
        ->where('scenarios.carried', $carried->map(fn (Game $g): array => ['week' => 16, 'game' => $label($g)])->values()->all()));
    $this->get('/nfl/denver-broncos')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->where('scenarios.lists.0.alternatives', [[['text' => $home->team->abbreviation.' win', 'game' => $label($game), 'carried' => true]]]));
});

it('shows no scenarios while the ones for the latest results are being worked out', function () {
    Snapshot::query()->update(['scenarios_status' => Snapshot::SCENARIOS_PENDING]);

    $this->get('/nfl/denver-broncos')->assertOk()->assertInertia(fn (Assert $page) => $page->where('scenarios', null));
    $this->get('/nfl/scenarios')->assertOk()->assertInertia(fn (Assert $page) => $page->where('scenarios', null));
});

it('answers 404 for an unknown team or league', function () {
    $this->get('/nfl/not-a-team')->assertNotFound();
    $this->get('/xfl')->assertNotFound();
});

it('lists the current run on the methodology page and every page in the sitemap', function () {
    $this->get('/methodology')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('Methodology')
        ->where('current.0.sims', 300)
        ->where('current.0.rules_id', 'nfl@2020')
        ->where('current.0.clinch_method', 'exact-tiebreaks@2')
        // How often a simulated tie needed a draw, from the run's own count.
        ->where('current.0.tiebreak_draws.count', Snapshot::firstOrFail()->diagnostics['tiebreak_draws']['count'])
        ->has('current.0.tiebreak_draws.by_reason'));

    $xml = $this->get('/sitemap.xml')->assertOk()->assertHeader('Content-Type', 'application/xml')->getContent();
    expect(substr_count($xml, '<loc>'))->toBe(2 + 5 + 32)->and($xml)->toContain('/nfl/buffalo-bills')->and($xml)->toContain('/nfl/scenarios')->and($xml)->toContain('/nfl/week')->and($xml)->toContain('/nfl/standings');
});

it('shows the standings by division, with each team\'s records and points as the snapshot has them', function () {
    $snapshot = Snapshot::firstOrFail();
    $bills = SeasonTeam::whereHas('team', fn ($q) => $q->where('slug', 'buffalo-bills'))->firstOrFail();
    $stored = $snapshot->standings()->where('season_team_id', $bills->id)->firstOrFail();

    $this->get('/nfl/standings')->assertOk()->assertInertia(fn (Assert $page) => $page
        ->component('League/Standings')
        ->has('conferences', 2)
        ->has('conferences.0.divisions', 4)
        ->where('conferences', fn ($conferences) => collect($conferences)->flatMap(fn ($c) => $c['divisions'])->flatMap(fn ($d) => $d['teams'])
            ->firstWhere('slug', 'buffalo-bills')['standing'] == [
                'win_pct' => $stored->win_pct,
                'conference_rank' => $stored->conference_rank,
                'division_record' => $stored->extras['division_record'],
                'conference_record' => $stored->extras['conference_record'],
                'points_for' => $stored->extras['points_for'],
                'points_against' => $stored->extras['points_against'],
            ]));
});

it('flags stale odds a day after the last run, or hours after a result it has not counted', function () {
    $odds = app(LeagueOdds::class);
    $season = Season::with('league')->find($this->season->id);
    $snapshot = CurrentSnapshot::find($season->id)->snapshot;

    expect($odds->isStale($season, $snapshot, $this->asOf->addHours(2)))->toBeFalse()
        ->and($odds->isStale($season, $snapshot, $this->asOf->addHours(27)))->toBeTrue();

    // A game goes final in the mirror; 8 hours after its kickoff the run still hasn't counted it.
    $game = Game::where('status', 'scheduled')->orderBy('start_at')->first();
    $game->update(['status' => 'final', 'home_score' => 20, 'away_score' => 10]);
    $kickoff = CarbonImmutable::parse($game->start_at);
    expect($odds->isStale($season, $snapshot, $kickoff->addHours(3)))->toBeFalse()
        ->and($odds->isStale($season, $snapshot, $kickoff->addHours(8)))->toBeTrue();
});
