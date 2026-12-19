<?php

// The claims that rest on the engine's solver (D73, D78), pending until the search alone has proved them, on the 2024
// season with the last week unplayed. Its week 17 needs no solver, so the tests mark some claims as resting on it.

use App\Jobs\ComputeClinch;
use App\Jobs\ComputeLongScenarios;
use App\Jobs\RefreshScenarios;
use App\Jobs\ReproveSolverClaims;
use App\Jobs\ReproveSolverClaimsLong;
use App\Models\ClinchContradiction;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\Game;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Services\Site\LeagueOdds;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\InputBuilder;
use App\Services\Snapshots\LongScenarioRunner;
use App\Services\Snapshots\ScenarioOutputs;
use App\Services\Snapshots\ScenarioRunner;
use App\Services\Snapshots\SnapshotException;
use App\Services\Snapshots\SnapshotRunner;
use App\Services\Snapshots\SolverReproof;
use Carbon\CarbonImmutable;
use Illuminate\Database\Events\QueryExecuted;
use Illuminate\Support\Arr;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Exceptions;
use Illuminate\Support\Facades\Log;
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
    $season = seedMirror2024(unplayed: 16);
    registerOddsFake();
    $this->asOf = CarbonImmutable::parse(Game::where('status', 'scheduled')->min('start_at'))->subHour();
    // The test queue runs the clinch and scenarios jobs at once.
    $this->run = fn (CarbonImmutable $at) => app(SnapshotRunner::class)->run($season, $at, 'manual', 'live', sims: 300, sync: false)->snapshot->refresh();
    $this->snapshot = ($this->run)($this->asOf);
    // An elimination, marked as resting on the solver.
    $this->status = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'status' => 'eliminated'])->orderBy('id')->firstOrFail();
    $this->status->update(['by_solver' => true]);
    // An elimination list whose first way is marked as resting on the solver: the list holds that way to be proved again.
    $this->list = ClinchScenario::where(['snapshot_id' => $this->snapshot->id, 'outcome' => ClinchScenario::ELIMINATE])
        ->whereJsonLength('alternatives', '>', 1)->orderBy('id')->firstOrFail();
    $this->resting = function (ClinchScenario $list): ClinchScenario {
        $ways = $list->alternatives;
        $list->update([
            'by_solver' => true,
            'ways_by_solver' => array_map(fn (int $way): bool => $way === 0, array_keys($ways)),
            'solver_kept' => [$ways[0]],
            'kept_reproof' => [null],
        ]);

        return $list;
    };
    ($this->resting)($this->list);
    // A whole completion, as a contradiction comes with one: a result for each game still to play, inside the
    // conditions of the claim it contradicts (as the engine has them, or as a list stores a way), and with
    // `$winner` (a team as the engine names it) winning each of its games.
    $this->completion = fn (array $conditions = [], ?string $winner = null): array => Game::where('status', 'scheduled')
        ->with('homeTeam.team', 'awayTeam.team')->orderBy('sc_game_id')->get()
        ->map(fn (Game $game): array => ['game' => "sc-{$game->sc_game_id}", 'result' => collect($conditions)
            ->first(fn (array $c): bool => ($c['game'] ?? null) === "sc-{$game->sc_game_id}" || ($c['game_id'] ?? null) === $game->id)['results'][0]
            ?? ($winner === 'nfl-'.strtolower($game->awayTeam->team->abbreviation) ? 'away' : 'home')])
        ->all();
    // A completion against Atlanta's elimination from the playoffs, after what it is about: every game still to play
    // is a home win, but New Orleans wins at Tampa Bay (sc-271), and with that Atlanta takes its division.
    $this->atlantaIn = fn (): array => [
        ['season_team_id' => SeasonTeam::whereRelation('team', 'abbreviation', 'ATL')->value('id'), 'target' => 'playoffs'],
        ($this->completion)([['game' => 'sc-271', 'results' => ['away']]]),
    ];
    // What the engine answers when the test answers for it: `$answers` per claim, in the order the claims are asked.
    $this->answering = fn (array ...$answers) => $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine
        ->shouldReceive('reprove')->once()->andReturnUsing(fn (array $input): array => [
            'schema' => 'reprove-output/1',
            'input_digest' => (new EngineCli)->inputDigest($input),
            'results' => array_map(fn (array $claim, array $answer): array => $answer
                + ($answer['answer'] === 'contradicted' ? ['results' => ($this->completion)($claim['conditions'] ?? [], $claim['question'] === 'controls_destiny' ? $claim['team'] : null)] : [])
                + ['searched' => true] + $claim, $input['claims'], $answers),
            'runtime_ms' => 5,
        ]));
});

it('counts a claim that rests on the solver only once the search has confirmed it', function () {
    $ways = $this->list->alternatives;
    // Pending: the team is alive, and the list has the ways a search proved and isn't complete.
    expect($this->status->shownStatus())->toBe('alive')
        ->and($this->list->shownAlternatives())->toBe(array_slice($ways, 1))
        ->and($this->list->complete)->toBeTrue()
        ->and($this->list->shownComplete())->toBeFalse();

    app(SolverReproof::class)->run($this->snapshot);

    // The status, and the one way the list holds to be proved again.
    expect($this->status->refresh()->reproof)->toBe('confirmed')
        ->and($this->status->shownStatus())->toBe('eliminated')
        ->and($this->list->refresh()->kept_reproof)->toBe(['confirmed'])
        ->and($this->list->reproof)->toBe('confirmed')
        // Every way now, the ones a search had proved still first.
        ->and($this->list->shownAlternatives())->toBe([...array_slice($ways, 1), $ways[0]])
        ->and($this->list->shownComplete())->toBeTrue()
        ->and($this->snapshot->refresh()->diagnostics['reproof'])->toMatchArray(['claims' => 2, 'confirmed' => 2, 'undecided' => 0, 'contradicted' => 0]);
});

it('asks about the kept ways, not the written ones, and each claim with its own question', function () {
    $alive = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'status' => 'alive', 'controls_destiny' => true])->orderBy('id')->firstOrFail();
    $alive->update(['destiny_by_solver' => true]);
    $clinched = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'status' => 'clinched'])->orderBy('id')->firstOrFail();
    $clinched->update(['by_solver' => true]);
    $team = fn (ClinchStatus|ClinchScenario $row): string => 'nfl-'.strtolower($row->seasonTeam->team->abbreviation);
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use ($alive, $clinched, $team): void {
        $engine->shouldReceive('reprove')->once()->withArgs(function (array $input) use ($alive, $clinched, $team): bool {
            $claims = collect($input['claims']);
            $kept = $claims->filter(fn (array $claim): bool => isset($claim['conditions']))->values();

            return $claims->contains(['team' => $team($this->status), 'target' => $this->status->target, 'question' => 'eliminated'])
                && $claims->contains(['team' => $team($clinched), 'target' => $clinched->target, 'question' => 'clinched'])
                && $claims->contains(['team' => $team($alive), 'target' => $alive->target, 'question' => 'controls_destiny'])
                // One kept way, of the one list that rests on the solver, whatever the number of its written ways.
                && $kept->count() === 1 && $claims->count() === 4
                && $kept[0]['team'] === $team($this->list) && $kept[0]['target'] === $this->list->target && $kept[0]['question'] === 'eliminated'
                && count($kept[0]['conditions']) === count($this->list->solver_kept[0])
                && collect($kept[0]['conditions'])->every(fn (array $c): bool => str_starts_with($c['game'], 'sc-') && $c['results'] !== []);
        })->andReturnUsing(fn (array $input): array => [
            'schema' => 'reprove-output/1',
            'input_digest' => (new EngineCli)->inputDigest($input),
            'results' => array_map(fn (array $claim): array => ['answer' => 'confirmed', 'searched' => true] + $claim, $input['claims']),
            'runtime_ms' => 5,
        ]);
    });

    app(SolverReproof::class)->run($this->snapshot);

    expect($alive->refresh()->destiny_reproof)->toBe('confirmed')->and($clinched->refresh()->reproof)->toBe('confirmed');
});

it('never shows a claim that a completion contradicts, keeps the completion, and stops handing the output on', function () {
    ($this->answering)(['answer' => 'contradicted'], ['answer' => 'contradicted']);
    // The completions the engine answers with: against the status, and against the list's way to prove, inside it.
    $against = ['status' => ($this->completion)(), 'way' => ($this->completion)($this->list->solver_kept[0])];
    Log::spy();
    $build = app(EngineCli::class)->standingsBuild();
    expect(ScenarioOutputs::file($this->snapshot, ScenarioOutputs::REGULAR, $build))->not->toBeNull()
        ->and($this->snapshot->season->scenario_carry_epoch)->toBe(0);

    app(SolverReproof::class)->run($this->snapshot);

    Log::shouldHaveReceived('error')->twice()->withArgs(fn (string $message, array $context): bool => str_contains($message, 'contradicts')
        && $context['snapshot_id'] === $this->snapshot->id && in_array($context['results'], $against, true));
    // The status stays as it shows while pending, for good. The list shows none of its ways: the engine contradicted
    // itself on it.
    expect($this->status->refresh()->reproof)->toBe('contradicted')
        ->and($this->status->shownStatus())->toBe('alive')
        ->and($this->status->contradiction)->toBe(['status' => $against['status']])
        ->and($this->list->refresh()->reproof)->toBe('contradicted')
        ->and($this->list->kept_reproof)->toBe(['contradicted'])
        ->and($this->list->contradiction)->toBe([['way' => 0, 'results' => $against['way']]])
        ->and($this->list->shownAlternatives())->toBe([])
        ->and($this->list->shownComplete())->toBeFalse()
        ->and($this->snapshot->refresh()->diagnostics['reproof'])->toMatchArray(['contradicted' => 2, 'undecided' => 0, 'confirmed' => 0])
        // Each contradicted claim has a row of its own, with its completion, and is in the snapshot's diagnostics.
        ->and(ClinchContradiction::where('snapshot_id', $this->snapshot->id)->orderBy('id')->get()
            ->map(fn (ClinchContradiction $kept): array => [$kept->season_team_id, $kept->target, $kept->question, $kept->conditions !== null, $kept->results])->all())
        ->toBe([
            [$this->status->season_team_id, $this->status->target, 'eliminated', false, $against['status']],
            [$this->list->season_team_id, $this->list->target, 'eliminated', true, $against['way']],
        ])
        ->and(array_map(fn (array $kept): array => [$kept['question'], isset($kept['conditions']), $kept['results']], $this->snapshot->diagnostics['reproof']['contradictions']))
        ->toBe([['eliminated', false, $against['status']], ['eliminated', true, $against['way']]])
        // A later run doesn't start from what the engine wrote for this snapshot.
        ->and(ScenarioOutputs::file($this->snapshot, ScenarioOutputs::REGULAR, $build))->toBeNull()
        ->and($this->snapshot->season->refresh()->scenario_carry_epoch)->toBe(1);
});

it('hands on no output kept for the season once a claim is contradicted, whichever snapshot the claim was copied to', function () {
    Queue::fake();
    $build = app(EngineCli::class)->standingsBuild();
    // Only the odds move, twice: each snapshot copies the lists of the one before, and the output stays the first's.
    fakeOdds(pHome: 0.60);
    $copy = ($this->run)($this->asOf->addMinutes(20));
    fakeOdds(pHome: 0.62);
    $second = ($this->run)($this->asOf->addMinutes(40));
    $next = fn (Snapshot $from): array => app(ScenarioRunner::class)->earlier($from, InputBuilder::stored($from), $build);
    expect($second->diagnostics['scenarios']['copied_from'])->toBe($copy->id)
        ->and(array_column($next($second), 'id'))->toBe(["{$this->snapshot->id}:scenarios"]);
    ($this->answering)(['answer' => 'confirmed'], ['answer' => 'contradicted']);

    app(SolverReproof::class)->run($second);

    $contradicted = ClinchScenario::where(['snapshot_id' => $second->id, 'by_solver' => true])->sole();
    expect($contradicted->reproof)->toBe('contradicted')
        ->and($next($second))->toBe([])
        ->and(ScenarioOutputs::file($this->snapshot->refresh(), ScenarioOutputs::REGULAR, $build))->toBeNull();

    // What a run keeps from here on is handed on again: its ways that rest on the solver wait for their own search.
    // The lists are new rows, and the claim that was contradicted stays with the snapshot, with its completion.
    app(ScenarioRunner::class)->refresh($second);
    expect(array_column($next($second->refresh()), 'id'))->toBe(["{$second->id}:scenarios"])
        ->and(ClinchScenario::whereKey($contradicted->id)->exists())->toBeFalse()
        ->and($second->diagnostics['reproof']['contradicted'])->toBe(1)
        ->and($second->diagnostics['reproof']['contradictions'][0]['results'])->toBe(($this->completion)($contradicted->solver_kept[0]))
        ->and(ClinchContradiction::where('snapshot_id', $second->id)->sole()->results)->toBe(($this->completion)($contradicted->solver_kept[0]));
});

it('keeps every contradicted claim with its completion, and the first twenty in the diagnostics of the snapshot', function () {
    $this->list->update(['solver_kept' => array_fill(0, 21, $this->list->alternatives[0]), 'kept_reproof' => array_fill(0, 21, null)]);
    ($this->answering)(['answer' => 'confirmed'], ...array_fill(0, 21, ['answer' => 'contradicted']));

    app(SolverReproof::class)->run($this->snapshot);

    expect($this->snapshot->refresh()->diagnostics['reproof']['contradicted'])->toBe(21)
        ->and($this->snapshot->diagnostics['reproof']['contradictions'])->toHaveCount(20)
        ->and(ClinchContradiction::where('snapshot_id', $this->snapshot->id)->count())->toBe(21);
});

it('uses no reply of the search that does not answer its claim', function (Closure $replies, string $why) {
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('reprove')->once()->andReturnUsing(fn (array $input): array => [
        'schema' => 'reprove-output/1',
        'input_digest' => (new EngineCli)->inputDigest($input),
        'results' => $replies(array_map(fn (array $claim): array => ['answer' => 'confirmed', 'searched' => true] + $claim, $input['claims'])),
        'runtime_ms' => 5,
    ]));

    expect(fn () => app(SolverReproof::class)->run($this->snapshot))->toThrow(SnapshotException::class, $why);

    // Neither claim has an answer: the status and the list are as pending as before.
    expect($this->status->refresh()->reproof)->toBeNull()
        ->and($this->status->shownStatus())->toBe('alive')
        ->and($this->list->refresh()->kept_reproof)->toBe([null])
        ->and($this->list->shownComplete())->toBeFalse()
        ->and($this->snapshot->refresh()->diagnostics)->not->toHaveKey('reproof');
})->with([
    'the replies in another order' => [fn (array $replies): array => array_reverse($replies), "doesn't answer its claim"],
    'a reply to a claim of another team' => [fn (array $replies): array => [['team' => 'nfl-zzz'] + $replies[0], $replies[1]], "doesn't answer its claim"],
    'a reply to the way with other results' => [fn (array $replies): array => [$replies[0], ['conditions' => [['results' => ['tie']] + $replies[1]['conditions'][0]]] + $replies[1]], "doesn't answer its claim"],
    'a contradiction without its completion' => [fn (array $replies): array => [['answer' => 'contradicted'] + $replies[0], $replies[1]], "doesn't answer its claim"],
    'a contradiction with one game of its completion' => [fn (array $replies): array => [['answer' => 'contradicted', 'results' => [['game' => 'sc-'.Game::where('status', 'scheduled')->min('sc_game_id'), 'result' => 'home']]] + $replies[0], $replies[1]], "doesn't answer its claim"],
    'a contradiction of the way from outside it' => [fn (array $replies): array => [$replies[0], ['answer' => 'contradicted', 'results' => array_map(
        fn (array $game): array => ['result' => array_values(array_diff(['home', 'away', 'tie'], collect($replies[1]['conditions'])->firstWhere('game', $game['game'])['results'] ?? []))[0] ?? $game['result']] + $game,
        Game::where('status', 'scheduled')->orderBy('sc_game_id')->get()->map(fn (Game $game): array => ['game' => "sc-{$game->sc_game_id}", 'result' => 'home'])->all(),
    )] + $replies[1]], "doesn't answer its claim"],
    'a confirmation of a claim that had no search' => [fn (array $replies): array => [['searched' => false] + $replies[0], $replies[1]], "doesn't answer its claim"],
    'a confirmation that does not say whether the claim had its search' => [fn (array $replies): array => [array_diff_key($replies[0], ['searched' => true]), $replies[1]], "doesn't answer its claim"],
    'a confirmation with a completion against the claim' => [fn (array $replies): array => [$replies[0] + ['results' => Game::where('status', 'scheduled')->orderBy('sc_game_id')->get()
        ->map(fn (Game $game): array => ['game' => "sc-{$game->sc_game_id}", 'result' => 'home'])->all()], $replies[1]], "doesn't answer its claim"],
    'a confirmation with a fault of the search' => [fn (array $replies): array => [$replies[0] + ['fault' => 'the search has game sc-1 outside the claim\'s conditions'], $replies[1]], "doesn't answer its claim"],
    'a reply too few' => [fn (array $replies): array => [$replies[0]], '1 replies to 2 claims'],
]);

it('uses no answer of a search that ran on another input', function () {
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('reprove')->once()->andReturnUsing(fn (array $input): array => [
        'schema' => 'reprove-output/1',
        'input_digest' => str_repeat('0', 64),
        'results' => array_map(fn (array $claim): array => ['answer' => 'confirmed', 'searched' => true] + $claim, $input['claims']),
        'runtime_ms' => 5,
    ]));

    expect(fn () => app(SolverReproof::class)->run($this->snapshot))->toThrow(SnapshotException::class, "answers another input than the snapshot's");

    expect($this->status->refresh()->reproof)->toBeNull()
        ->and($this->status->shownStatus())->toBe('alive')
        ->and($this->list->refresh()->kept_reproof)->toBe([null]);
});

it('writes a list once, however many of its kept ways were searched', function () {
    $ways = $this->list->alternatives;
    $this->list->update(['solver_kept' => [$ways[0], $ways[1]], 'kept_reproof' => [null, null]]);
    ($this->answering)(['answer' => 'confirmed'], ['answer' => 'confirmed'], ['answer' => 'undecided']);
    $writes = 0;
    DB::listen(function (QueryExecuted $query) use (&$writes): void {
        $writes += preg_match('/^update\s+["`]clinch_scenarios["`]/i', $query->sql);
    });

    app(SolverReproof::class)->run($this->snapshot);

    expect($writes)->toBe(1)
        ->and($this->list->refresh()->kept_reproof)->toBe(['confirmed', 'undecided'])
        ->and($this->list->reproof)->toBe('undecided');
});

it('reads the lists to search without having the database sort them, and asks about them in the order they were written', function () {
    // A row holds its kept ways. On production a list with 392 of them was larger than MySQL's sort buffer, and the
    // query that sorted the lists failed every run of the job ("Out of sort memory").
    $later = ($this->resting)(ClinchScenario::where(['snapshot_id' => $this->snapshot->id, 'outcome' => ClinchScenario::ELIMINATE])
        ->where('id', '>', $this->list->id)->whereJsonLength('alternatives', '>', 0)->orderBy('id')->firstOrFail());
    $this->status->update(['by_solver' => false]);
    $team = fn (ClinchScenario $list): string => 'nfl-'.strtolower($list->seasonTeam->team->abbreviation);
    $asked = [];
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$asked): void {
        $engine->shouldReceive('reprove')->once()->andReturnUsing(function (array $input) use (&$asked): array {
            $asked = array_map(fn (array $claim): array => [$claim['team'], $claim['target']], $input['claims']);

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => array_map(fn (array $claim): array => ['answer' => 'confirmed', 'searched' => true] + $claim, $input['claims']),
                'runtime_ms' => 5,
            ];
        });
    });
    $sorted = 0;
    DB::listen(function (QueryExecuted $query) use (&$sorted): void {
        $sorted += preg_match('/^select\b.*\bfrom\s+["`]clinch_scenarios["`].*\border by\b/is', $query->sql);
    });

    app(SolverReproof::class)->run($this->snapshot);

    expect($sorted)->toBe(0)
        ->and($asked)->toBe([[$team($this->list), $this->list->target], [$team($later), $later->target]]);
});

it('takes no list as proved while one of its ways to prove has no outcome, also when the row has none on record', function () {
    $ways = $this->list->alternatives;
    // Two ways to prove, and no record of their outcomes: the search confirms the first and has no time for the second.
    $this->list->update(['solver_kept' => [$ways[0], $ways[1]], 'kept_reproof' => null]);
    ($this->answering)(['answer' => 'confirmed'], ['answer' => 'confirmed'], ['answer' => 'undecided', 'searched' => false]);

    app(SolverReproof::class)->run($this->snapshot);

    expect($this->list->refresh()->kept_reproof)->toBe(['confirmed', null])
        ->and($this->list->reproof)->toBeNull()
        ->and($this->list->shownComplete())->toBeFalse();
});

it('leaves a claim pending that the search does not settle, and searches again one that the run had no time for', function () {
    Queue::fake([ReproveSolverClaims::class]);
    // The run's time was up before the kept way had its search.
    ($this->answering)(['answer' => 'confirmed'], ['answer' => 'undecided', 'searched' => false]);
    app(SolverReproof::class)->run($this->snapshot);

    expect($this->list->refresh()->kept_reproof)->toBe([null])
        ->and($this->list->reproof)->toBeNull()
        ->and($this->snapshot->refresh()->diagnostics['reproof'])->toMatchArray(['claims' => 1, 'confirmed' => 1, 'undecided' => 0]);
    SolverReproof::queueIfNeeded($this->snapshot);
    Queue::assertPushed(ReproveSolverClaims::class, 1);

    // The next run asks about that way alone, and the search doesn't settle it: the list stays as it shows.
    ($this->answering)(['answer' => 'undecided']);
    app(SolverReproof::class)->run($this->snapshot);

    expect($this->list->refresh()->kept_reproof)->toBe(['undecided'])
        ->and($this->list->reproof)->toBe('undecided')
        ->and($this->list->shownAlternatives())->toBe(array_slice($this->list->alternatives, 1))
        ->and($this->list->shownComplete())->toBeFalse()
        ->and($this->snapshot->refresh()->diagnostics['reproof'])->toMatchArray(['claims' => 2, 'confirmed' => 1, 'undecided' => 1]);
    SolverReproof::queueIfNeeded($this->snapshot);
    Queue::assertPushed(ReproveSolverClaims::class, 1);
});

it('shows that a team controls its destiny once the search has confirmed it, and that it does not once a completion contradicts it', function (string $answer, ?bool $shown) {
    $alive = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'status' => 'alive', 'controls_destiny' => true])->orderBy('id')->firstOrFail();
    $alive->update(['destiny_by_solver' => true]);
    expect($alive->shownStatus())->toBe('alive')->and($alive->shownControlsDestiny())->toBeNull();
    // Against "controls its destiny" stands a completion in which the team wins out and still misses.
    $completion = ($this->completion)([], 'nfl-'.strtolower($alive->seasonTeam->team->abbreviation));
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('reprove')->once()->andReturnUsing(fn (array $input): array => [
        'schema' => 'reprove-output/1',
        'input_digest' => (new EngineCli)->inputDigest($input),
        'results' => array_map(fn (array $claim): array => ($claim['question'] === 'controls_destiny'
            ? ['answer' => $answer] + ($answer === 'contradicted' ? ['results' => $completion] : [])
            : ['answer' => 'confirmed']) + ['searched' => true] + $claim, $input['claims']),
        'runtime_ms' => 5,
    ]));

    app(SolverReproof::class)->run($this->snapshot);

    expect($alive->refresh()->destiny_reproof)->toBe($answer)
        ->and($alive->shownControlsDestiny())->toBe($shown)
        ->and($alive->contradiction)->toBe($answer === 'contradicted' ? ['destiny' => $completion] : null);
})->with([
    'confirmed' => ['confirmed', true],
    'contradicted' => ['contradicted', false],
    'undecided' => ['undecided', null],
]);

it('takes no completion in which the team loses as proof that it does not control its destiny', function () {
    $alive = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'status' => 'alive', 'controls_destiny' => true])->orderBy('id')->firstOrFail();
    $alive->update(['destiny_by_solver' => true]);
    $own = Game::where('status', 'scheduled')
        ->where(fn ($games) => $games->where('home_season_team_id', $alive->season_team_id)->orWhere('away_season_team_id', $alive->season_team_id))
        ->get()->keyBy(fn (Game $game): string => "sc-{$game->sc_game_id}");
    $losing = array_map(fn (array $game): array => isset($own[$game['game']])
        ? ['game' => $game['game'], 'result' => $own[$game['game']]->home_season_team_id === $alive->season_team_id ? 'away' : 'home']
        : $game, ($this->completion)());
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('reprove')->once()->andReturnUsing(fn (array $input): array => [
        'schema' => 'reprove-output/1',
        'input_digest' => (new EngineCli)->inputDigest($input),
        'results' => array_map(fn (array $claim): array => ($claim['question'] === 'controls_destiny' ? ['answer' => 'contradicted', 'results' => $losing] : ['answer' => 'confirmed'])
            + ['searched' => true] + $claim, $input['claims']),
        'runtime_ms' => 5,
    ]));

    expect($own)->not->toBeEmpty()
        ->and(fn () => app(SolverReproof::class)->run($this->snapshot))->toThrow(SnapshotException::class, "doesn't answer its claim");
    expect($alive->refresh()->destiny_reproof)->toBeNull()->and($alive->shownControlsDestiny())->toBeNull();
});

it('searches the clinches for a completion in which the team misses (D78)', function () {
    // Searched as eliminations, these would be contradicted: the team reaches what it clinched.
    $status = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'status' => 'clinched'])->orderBy('id')->firstOrFail();
    $list = ClinchScenario::where(['snapshot_id' => $this->snapshot->id, 'outcome' => ClinchScenario::CLINCH])
        ->whereJsonLength('alternatives', '>', 0)->orderBy('id')->firstOrFail();
    $status->update(['by_solver' => true]);
    ($this->resting)($list);

    app(SolverReproof::class)->run($this->snapshot);

    expect($status->refresh()->reproof)->toBe('confirmed')
        ->and($list->refresh()->reproof)->toBe('confirmed')
        ->and($this->snapshot->refresh()->diagnostics['reproof']['contradicted'])->toBe(0);
});

it('never takes a list as proved that rests on the solver and names no way to prove again', function () {
    $this->list->update(['solver_kept' => [], 'kept_reproof' => []]);

    app(SolverReproof::class)->run($this->snapshot);

    expect($this->list->refresh()->reproof)->toBe('undecided')
        ->and($this->list->shownAlternatives())->toBe(array_slice($this->list->alternatives, 1))
        ->and($this->list->shownComplete())->toBeFalse();
});

it('queues the search until each claim has been searched, copied ones included', function () {
    Queue::fake([ReproveSolverClaims::class]);
    SolverReproof::queueIfNeeded($this->snapshot);
    Queue::assertPushed(ReproveSolverClaims::class, fn (ReproveSolverClaims $job): bool => $job->snapshotId === $this->snapshot->id);

    // Only the odds move: the next snapshot copies the statuses and lists, still pending, so it queues too.
    fakeOdds(pHome: 0.60);
    $copy = ($this->run)($this->asOf->addMinutes(20));
    expect($copy->diagnostics['clinch']['copied_from'])->toBe($this->snapshot->id)
        ->and(ClinchStatus::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole()->shownStatus())->toBe('alive')
        ->and(ClinchScenario::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole()->shownComplete())->toBeFalse();
    Queue::fake([ReproveSolverClaims::class]);
    SolverReproof::queueIfNeeded($copy);
    Queue::assertPushed(ReproveSolverClaims::class, fn (ReproveSolverClaims $job): bool => $job->snapshotId === $copy->id);

    // Once searched, neither queues again, and a later copy keeps what was found.
    app(SolverReproof::class)->run($this->snapshot);
    app(SolverReproof::class)->run($copy);
    fakeOdds(pHome: 0.62);
    $later = ($this->run)($this->asOf->addMinutes(40));
    Queue::fake([ReproveSolverClaims::class]);
    foreach ([$this->snapshot, $copy, $later] as $snapshot) {
        SolverReproof::queueIfNeeded($snapshot);
    }
    Queue::assertNotPushed(ReproveSolverClaims::class);
    expect(ClinchStatus::where(['snapshot_id' => $later->id, 'by_solver' => true])->sole()->shownStatus())->toBe('eliminated')
        ->and(ClinchScenario::where(['snapshot_id' => $later->id, 'by_solver' => true])->sole()->shownComplete())->toBeTrue();
});

it('queues the statuses from the clinch job, though the scenarios failed', function () {
    $this->snapshot->update(['scenarios_status' => Snapshot::SCENARIOS_FAILED]);
    $this->list->delete();
    Queue::fake([ReproveSolverClaims::class]);

    (new ComputeClinch($this->snapshot->id))->handle(app(ClinchRunner::class));

    Queue::assertPushed(ReproveSolverClaims::class, fn (ReproveSolverClaims $job): bool => $job->snapshotId === $this->snapshot->id);
});

// The long search (`snapshots.reproof.long`): one more search, much longer, of each claim the search left undecided.

it('searches a claim the search left undecided once more at length, and counts it once that has confirmed it', function () {
    // As the search leaves them when it doesn't settle them in its time.
    $this->status->update(['reproof' => 'undecided']);
    $this->list->update(['kept_reproof' => ['undecided'], 'reproof' => 'undecided']);
    expect($this->status->shownStatus())->toBe('alive')->and($this->list->shownComplete())->toBeFalse();

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    expect($this->status->refresh()->reproof)->toBe('confirmed')
        ->and($this->status->shownStatus())->toBe('eliminated')
        ->and($this->list->refresh()->kept_reproof)->toBe(['confirmed'])
        ->and($this->list->reproof)->toBe('confirmed')
        ->and($this->list->shownComplete())->toBeTrue()
        // Counted apart from the search's own.
        ->and($this->snapshot->refresh()->diagnostics['reproof']['long'])->toMatchArray(['claims' => 2, 'confirmed' => 2, 'undecided' => 0, 'contradicted' => 0])
        ->and($this->snapshot->diagnostics['reproof'])->not->toHaveKey('claims');
});

it('asks the long search one claim at a time, keeps each answer as it comes, and leaves one it does not settle pending for good', function () {
    $ways = $this->list->alternatives;
    $this->status->update(['reproof' => 'undecided']);
    // Two ways to prove, which are the list's first two ways as written.
    $this->list->update([
        'ways_by_solver' => array_map(fn (int $way): bool => $way < 2, array_keys($ways)),
        'solver_kept' => [$ways[0], $ways[1]], 'kept_reproof' => ['undecided', 'undecided'], 'reproof' => 'undecided',
    ]);
    $asked = [];
    // A plain closure: an arrow function would take `$asked` by value.
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$asked): void {
        $engine->shouldReceive('reproveLong')->times(3)->andReturnUsing(function (array $input, int $searchMs) use (&$asked): array {
            // What the rows had when this claim was asked: the answers before it are kept already.
            $asked[] = [count($input['claims']), $searchMs, $this->status->refresh()->reproof, $this->list->refresh()->kept_reproof];
            $claim = $input['claims'][0];

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                // The status and the first way are confirmed; the second way isn't settled.
                'results' => [['answer' => count($asked) < 3 ? 'confirmed' : 'undecided', 'searched' => true] + $claim],
                'runtime_ms' => 7,
            ];
        });
    });
    config(['snapshots.reproof.long.search_ms' => 5000]);

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    expect($asked)->toBe([
        [1, 5000, 'undecided', ['undecided', 'undecided']],
        [1, 5000, 'confirmed', ['undecided', 'undecided']],
        [1, 5000, 'confirmed', ['confirmed', 'undecided']],
    ])
        ->and($this->list->refresh()->kept_reproof)->toBe(['confirmed', 'undecided_long'])
        ->and($this->list->reproof)->toBe('undecided_long')
        // The way the long search confirmed is shown with the ways a search had proved; the list isn't complete.
        ->and($this->list->shownAlternatives())->toBe([...array_slice($ways, 2), $ways[0]])
        ->and($this->list->shownComplete())->toBeFalse()
        ->and($this->snapshot->refresh()->diagnostics['reproof']['long'])->toBe(['claims' => 3, 'confirmed' => 2, 'undecided' => 1, 'contradicted' => 0, 'runtime_ms' => 21]);

    // Neither search takes the way up again.
    Queue::fake([ReproveSolverClaims::class, ReproveSolverClaimsLong::class]);
    SolverReproof::queueIfNeeded($this->snapshot);
    SolverReproof::queueLongIfWanted($this->snapshot);
    app(SolverReproof::class)->runLong($this->snapshot->season_id);
    Queue::assertNothingPushed();
});

it('queues the long search after the search and from snapshot:clinch, for the season of a current snapshot with an undecided claim', function () {
    Queue::fake([ReproveSolverClaimsLong::class]);
    ($this->answering)(['answer' => 'confirmed'], ['answer' => 'undecided']);

    (new ReproveSolverClaims($this->snapshot->id))->handle(app(SolverReproof::class));

    expect($this->list->refresh()->reproof)->toBe('undecided');
    Queue::assertPushedOn('scenarios-long', ReproveSolverClaimsLong::class, fn (ReproveSolverClaimsLong $job): bool => $job->seasonId === $this->snapshot->season_id);

    Queue::fake([ReproveSolverClaimsLong::class]); // as if the dispatch were lost
    $this->artisan('snapshot:clinch')->assertSuccessful();
    Queue::assertPushed(ReproveSolverClaimsLong::class, fn (ReproveSolverClaimsLong $job): bool => $job->seasonId === $this->snapshot->season_id);

    // Not for a snapshot that is no longer the current one: the long search is of the current one's claims.
    Queue::fake([ReproveSolverClaimsLong::class]);
    fakeOdds(pHome: 0.60);
    ($this->run)($this->asOf->addMinutes(20));
    Queue::fake([ReproveSolverClaimsLong::class]);
    SolverReproof::queueLongIfWanted($this->snapshot);
    Queue::assertNotPushed(ReproveSolverClaimsLong::class);
});

it('holds the long search back', function (string $while) {
    Queue::fake([ReproveSolverClaimsLong::class, ComputeLongScenarios::class, RefreshScenarios::class]);
    $this->list->update(['kept_reproof' => ['undecided'], 'reproof' => 'undecided']);
    $current = $this->snapshot;
    match ($while) {
        'turned off' => config(['snapshots.reproof.long.enabled' => false]),
        'a long scenarios run of the season is queued' => $this->snapshot->update(['long_scenarios_status' => Snapshot::LONG_SCENARIOS_PENDING]),
        // The run is done, and the job that computes the lists again from it is still to come.
        'the lists are about to be computed again from a long scenarios run' => (function (): void {
            config(['snapshots.scenarios.long.total_ms' => 120000, 'snapshots.scenarios.long.check_seconds' => 1]);
            $this->snapshot->update(['long_scenarios_status' => Snapshot::LONG_SCENARIOS_PENDING]);
            app(LongScenarioRunner::class)->run($this->snapshot);
            expect($this->snapshot->refresh()->long_scenarios_status)->toBe(Snapshot::LONG_SCENARIOS_DONE);
            Queue::assertPushed(RefreshScenarios::class);
        })(),
        // All but the time of one more search, less a millisecond, so a search could run past the time there is. It
        // was spent on the snapshot these lists were copied from: the copy has the same claims.
        'the claims on these results have had their time' => (function () use (&$current): void {
            $this->snapshot->update(['diagnostics' => array_replace_recursive($this->snapshot->diagnostics, ['reproof' => ['long' => ['runtime_ms' => config('snapshots.reproof.long.total_ms') - config('snapshots.reproof.long.search_ms') + 1]]])]);
            fakeOdds(pHome: 0.60);
            $current = ($this->run)($this->asOf->addMinutes(20));
            expect($current->diagnostics['scenarios']['copied_from'])->toBe($this->snapshot->id);
        })(),
    };
    $list = ClinchScenario::where(['snapshot_id' => $current->id, 'by_solver' => true])->sole();
    expect($list->reproof)->toBe('undecided');
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldNotReceive('reproveLong'));

    SolverReproof::queueLongIfWanted($current);
    app(SolverReproof::class)->runLong($current->season_id);

    Queue::assertNotPushed(ReproveSolverClaimsLong::class);
    expect($list->refresh()->kept_reproof)->toBe(['undecided']);
})->with([
    'turned off',
    'a long scenarios run of the season is queued',
    'the lists are about to be computed again from a long scenarios run',
    'the claims on these results have had their time',
]);

it('gives the answer to a copy that became current while the long search ran, and goes on with the copy', function (string $claim) {
    Queue::fake([ReproveSolverClaimsLong::class]);
    $ways = $this->list->alternatives;
    if ($claim === 'a status') {
        $this->status->update(['reproof' => 'undecided']);
        $this->list->update(['by_solver' => false]);
    } else {
        $this->status->update(['by_solver' => false]);
        $this->list->update(['solver_kept' => [$ways[0], $ways[1]], 'kept_reproof' => ['undecided', 'undecided'], 'reproof' => 'undecided']);
    }
    $copy = null;
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$copy, $claim): void {
        $engine->shouldReceive('reproveLong')->times($claim === 'a status' ? 1 : 2)->andReturnUsing(function (array $input) use (&$copy): array {
            // While the first search runs, only the odds move: the next snapshot copies the claims, still undecided.
            if ($copy === null) {
                fakeOdds(pHome: 0.60);
                $copy = ($this->run)($this->asOf->addMinutes(20));
            }

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => [['answer' => 'confirmed', 'searched' => true] + $input['claims'][0]],
                'runtime_ms' => 5,
            ];
        });
    });

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    // The copy has the answer of the search it was made during, with no search of its own for it.
    if ($claim === 'a status') {
        expect($this->status->refresh()->reproof)->toBe('confirmed')
            ->and(ClinchStatus::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole()->shownStatus())->toBe('eliminated')
            ->and($copy->refresh()->diagnostics)->not->toHaveKey('reproof');

        return;
    }
    // And the search of the list's other way was the copy's: the first snapshot is no longer shown.
    expect($this->list->refresh()->kept_reproof)->toBe(['confirmed', 'undecided'])
        ->and(ClinchScenario::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole()->kept_reproof)->toBe(['confirmed', 'confirmed'])
        ->and($copy->refresh()->diagnostics['reproof']['long'])->toMatchArray(['claims' => 1, 'confirmed' => 1]);
})->with(['a status', 'a way of a list']);

it('keeps a contradiction of a claim whatever the claim has by then, and no other answer for a claim answered meanwhile', function (string $meanwhile, string $answer, string $kept) {
    $this->status->update(['reproof' => 'undecided']);
    $this->list->update(['by_solver' => false]);
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('reproveLong')->once()
        ->andReturnUsing(function (array $input) use ($meanwhile, $answer): array {
            // Another run answers the claim while this one searches it.
            $this->status->update(['reproof' => $meanwhile]);

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => [['answer' => $answer, 'searched' => true] + ($answer === 'contradicted' ? ['results' => ($this->completion)()] : []) + $input['claims'][0]],
                'runtime_ms' => 5,
            ];
        }));

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    expect($this->status->refresh()->reproof)->toBe($kept)
        ->and($this->status->shownStatus())->toBe($kept === 'confirmed' ? 'eliminated' : 'alive');
})->with([
    // A completion that breaks the claim: the confirmation doesn't stand beside it.
    'a contradiction of a claim confirmed meanwhile' => ['confirmed', 'contradicted', 'contradicted'],
    'a confirmation of a claim contradicted meanwhile' => ['contradicted', 'confirmed', 'contradicted'],
    'no answer to a claim confirmed meanwhile' => ['confirmed', 'undecided', 'confirmed'],
]);

it('searches at length a way left undecided in a list that has a contradicted way', function () {
    $ways = $this->list->alternatives;
    $this->status->update(['by_solver' => false]);
    // The list's own outcome is its worst way's.
    $this->list->update(['solver_kept' => [$ways[0], $ways[1]], 'kept_reproof' => ['contradicted', 'undecided'], 'reproof' => 'contradicted']);
    Queue::fake([ReproveSolverClaimsLong::class]);
    SolverReproof::queueLongIfWanted($this->snapshot);
    Queue::assertPushed(ReproveSolverClaimsLong::class);

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    expect($this->list->refresh()->kept_reproof)->toBe(['contradicted', 'confirmed'])
        ->and($this->list->reproof)->toBe('contradicted')
        ->and($this->list->shownComplete())->toBeFalse();
});

it('counts the time of a search that failed, and goes on with the other claims', function () {
    Exceptions::fake();
    $ways = $this->list->alternatives;
    // Three claims: the status, then the list's two ways to prove.
    $this->status->update(['reproof' => 'undecided']);
    $this->list->update(['solver_kept' => [$ways[0], $ways[1]], 'kept_reproof' => ['undecided', 'undecided'], 'reproof' => 'undecided']);
    $calls = 0;
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$calls): void {
        // A claim whose search failed isn't searched again in the run.
        $engine->shouldReceive('reproveLong')->times(3)->andReturnUsing(function (array $input) use (&$calls): array {
            if (++$calls === 1) {
                throw new SnapshotException('Engine reprove failed');
            }

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => [['answer' => 'confirmed', 'searched' => true] + $input['claims'][0]],
                'runtime_ms' => 5,
            ];
        });
    });

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    Exceptions::assertReported(fn (SnapshotException $e): bool => $e->getMessage() === 'Engine reprove failed');
    expect($this->status->refresh()->reproof)->toBe('undecided')
        ->and($this->list->refresh()->kept_reproof)->toBe(['confirmed', 'confirmed'])
        ->and($this->snapshot->refresh()->diagnostics['reproof']['long'])->toMatchArray(['claims' => 2, 'confirmed' => 2, 'failed' => 1])
        ->and($this->snapshot->diagnostics['reproof']['long']['runtime_ms'])->toBeGreaterThanOrEqual(10);
});

it('ends the run at a second failure, and takes the claims whose search failed last in the next runs, the one that failed longest ago first, also on a copy', function () {
    Exceptions::fake();
    $ways = $this->list->alternatives;
    // Three claims: the status, then the list's two ways to prove.
    $this->status->update(['reproof' => 'undecided']);
    $this->list->update(['solver_kept' => [$ways[0], $ways[1]], 'kept_reproof' => ['undecided', 'undecided'], 'reproof' => 'undecided']);
    $asked = [];
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$asked): void {
        $engine->shouldReceive('reproveLong')->times(7)->andReturnUsing(function (array $input) use (&$asked): array {
            $asked[] = $input['claims'][0];
            // Every search fails, but for the second one of the claim that is asked third (the list's second way).
            if (count($asked) < 3 || count(array_keys($asked, $asked[2], true)) !== 2 || $input['claims'][0] !== $asked[2]) {
                throw new SnapshotException('Engine reprove failed (search '.count($asked).')');
            }

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => [['answer' => 'confirmed', 'searched' => true] + $input['claims'][0]],
                'runtime_ms' => 5,
            ];
        });
    });
    $run = fn () => app(SolverReproof::class)->runLong($this->snapshot->season_id);

    // The status and the first way fail: the run ends before the second way.
    expect($run)->toThrow(SnapshotException::class, 'Engine reprove failed (search 2)');
    expect($this->list->refresh()->kept_reproof)->toBe(['undecided', 'undecided'])
        ->and($this->snapshot->refresh()->diagnostics['reproof']['long'])->toMatchArray(['claims' => 0, 'failed' => 2]);

    // Only the odds move: the next runs are of a copy, which has the same claims, and the order goes on from there.
    Queue::fake([ReproveSolverClaimsLong::class]);
    fakeOdds(pHome: 0.60);
    $copy = ($this->run)($this->asOf->addMinutes(20));
    // The next run starts with the way that has not failed, which fails too, and ends at the status.
    expect($run)->toThrow(SnapshotException::class, 'Engine reprove failed (search 4)');
    // The one after takes them as they failed: the first way, then the second way again, which has its search.
    expect($run)->toThrow(SnapshotException::class, 'Engine reprove failed (search 7)');

    expect($asked[2])->toHaveKey('conditions')
        ->and($asked[2])->not->toBe($asked[1])
        ->and(array_slice($asked, 3))->toBe([$asked[0], $asked[1], $asked[2], $asked[0]])
        ->and(ClinchScenario::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole()->kept_reproof)->toBe(['undecided', 'confirmed'])
        ->and($copy->refresh()->diagnostics['reproof']['long'])->toMatchArray(['claims' => 1, 'confirmed' => 1, 'failed' => 4]);
});

it('gives what the search found to a copy that became current while it searched', function () {
    Queue::fake([ReproveSolverClaims::class, ReproveSolverClaimsLong::class]);
    $copy = null;
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$copy): void {
        $engine->shouldReceive('reprove')->once()->andReturnUsing(function (array $input) use (&$copy): array {
            // Only the odds move while the claims are searched: the next snapshot copies them, unsearched.
            fakeOdds(pHome: 0.60);
            $copy = ($this->run)($this->asOf->addMinutes(20));

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                // The status is confirmed; against the list's way to prove there is a completion.
                'results' => array_map(fn (array $claim): array => (isset($claim['conditions'])
                    ? ['answer' => 'contradicted', 'results' => ($this->completion)($claim['conditions'])]
                    : ['answer' => 'confirmed']) + ['searched' => true] + $claim, $input['claims']),
                'runtime_ms' => 5,
            ];
        });
    });

    app(SolverReproof::class)->run($this->snapshot);

    // The page shows the copy by now: it has the confirmation, and the completion with all that follows from it.
    $status = ClinchStatus::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole();
    $list = ClinchScenario::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole();
    expect($status->reproof)->toBe('confirmed')
        ->and($status->shownStatus())->toBe('eliminated')
        ->and($list->kept_reproof)->toBe(['contradicted'])
        ->and($list->shownAlternatives())->toBe([])
        ->and(ClinchContradiction::where('snapshot_id', $copy->id)->count())->toBe(1);
    // And nothing is left for a search of the copy's own.
    Queue::fake([ReproveSolverClaims::class]);
    SolverReproof::queueIfNeeded($copy);
    Queue::assertNotPushed(ReproveSolverClaims::class);
});

it('gives a copy the status as a completion against a way of the team\'s list left it, though the copy has other lists', function () {
    Queue::fake([ReproveSolverClaims::class, ReproveSolverClaimsLong::class]);
    $this->status->update(['by_solver' => false]);
    // The list's team is said to be out already, on the solver's word: the status is searched with the list's way.
    $out = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'season_team_id' => $this->list->season_team_id, 'target' => $this->list->target])->sole();
    $out->update(['status' => 'eliminated', 'controls_destiny' => null, 'by_solver' => true]);
    $copy = null;
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$copy): void {
        $engine->shouldReceive('reprove')->once()->andReturnUsing(function (array $input) use (&$copy): array {
            // While the claims are searched, a snapshot with the same standings and other lists becomes current
            // (a game moved to another week, say): it copies the status, unsearched.
            fakeOdds(pHome: 0.60);
            $copy = ($this->run)($this->asOf->addMinutes(20));
            $copy->update(['scenarios_sha256' => str_repeat('0', 64)]);

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                // The search confirms that the team is out, and finds a completion against the way: in it the team is in.
                'results' => array_map(fn (array $claim): array => (isset($claim['conditions'])
                    ? ['answer' => 'contradicted', 'results' => ($this->completion)($claim['conditions'])]
                    : ['answer' => 'confirmed']) + ['searched' => true] + $claim, $input['claims']),
                'runtime_ms' => 5,
            ];
        });
    });

    app(SolverReproof::class)->run($this->snapshot);

    // The completion withdrew the confirmation, and the copy gets the status as that left it.
    $copied = ClinchStatus::where(['snapshot_id' => $copy->id, 'season_team_id' => $out->season_team_id, 'target' => $out->target])->sole();
    expect($out->refresh()->reproof)->toBe('contradicted')
        ->and($copied->reproof)->toBe('contradicted')
        ->and($copied->shownStatus())->toBe('alive');
});

it('holds a completion against a way of a team\'s list against the team\'s status too', function () {
    // The list says when its team is out this week; here the team is said to be out already, on a search's word.
    $this->status->update(['by_solver' => false]);
    $out = ClinchStatus::where(['snapshot_id' => $this->snapshot->id, 'season_team_id' => $this->list->season_team_id, 'target' => $this->list->target])->sole();
    $out->update(['status' => 'eliminated', 'controls_destiny' => null]);
    expect($out->shownStatus())->toBe('eliminated');
    // A search finds a completion against the way: in it the team reaches the target.
    ($this->answering)(['answer' => 'contradicted']);

    app(SolverReproof::class)->run($this->snapshot);

    expect($out->refresh()->reproof)->toBe('contradicted')
        ->and($out->shownStatus())->toBe('alive')
        ->and($out->contradiction)->toBe(['status' => ($this->completion)($this->list->solver_kept[0])]);
});

it('holds a completion that was on record before the statuses were computed against the status', function () {
    // A completion against Atlanta's elimination is on record for the snapshot before its statuses are: found for
    // another snapshot with these results and carried here, while this one's clinch job had not run.
    [$about, $completion] = ($this->atlantaIn)();
    $about += ['snapshot_id' => $this->snapshot->id];
    ClinchStatus::where('snapshot_id', $this->snapshot->id)->delete();
    $this->snapshot->update(['clinch_status' => Snapshot::CLINCH_PENDING]);
    ClinchContradiction::create($about + ['question' => 'eliminated', 'results' => $completion]);
    // The engine says that Atlanta is out.
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('clinch')->once()->andReturnUsing(function (array $input): array {
        $clinch = (new EngineCli)->clinch($input);
        $clinch['statuses'] = array_map(fn (array $c): array => [$c['team'], $c['target']] === ['nfl-atl', 'playoffs']
            ? ['status' => 'eliminated', 'controls_destiny' => null] + $c
            : $c, $clinch['statuses']);

        return $clinch;
    }));

    app(ClinchRunner::class)->run($this->snapshot);

    // In the completion Atlanta is in the playoffs, so the status doesn't stand.
    $out = ClinchStatus::where($about)->sole();
    expect($this->snapshot->refresh()->clinch_status)->toBe(Snapshot::CLINCH_DONE)
        ->and($out->status)->toBe('eliminated')
        ->and($out->reproof)->toBe('contradicted')
        ->and($out->shownStatus())->toBe('alive')
        ->and($out->contradiction)->toBe(['status' => $completion]);
});

it('holds a completion on record against a status that the clinch job copies from a snapshot without it', function () {
    Queue::fake([ReproveSolverClaims::class, ReproveSolverClaimsLong::class]);
    // Atlanta is said to be out of the playoffs, on a search's word.
    [$about, $completion] = ($this->atlantaIn)();
    ClinchStatus::where(['snapshot_id' => $this->snapshot->id] + $about)->sole()->update(['status' => 'eliminated', 'controls_destiny' => null]);
    // The next snapshot has the same results and still waits for its clinch job. A completion against the
    // elimination, found for yet another snapshot with these results, is carried to it meanwhile.
    fakeOdds(pHome: 0.60);
    $later = ($this->run)($this->asOf->addMinutes(20));
    ClinchStatus::where('snapshot_id', $later->id)->delete();
    $later->update(['clinch_status' => Snapshot::CLINCH_PENDING]);
    ClinchContradiction::create(['snapshot_id' => $later->id, 'question' => 'eliminated', 'results' => $completion] + $about);

    app(ClinchRunner::class)->run($later);

    // The status comes from the first snapshot, which has no such completion; here it doesn't stand.
    $copied = ClinchStatus::where(['snapshot_id' => $later->id] + $about)->sole();
    expect($later->refresh()->diagnostics['clinch']['copied_from'])->toBe($this->snapshot->id)
        ->and($copied->status)->toBe('eliminated')
        ->and($copied->reproof)->toBe('contradicted')
        ->and($copied->shownStatus())->toBe('alive')
        ->and($copied->contradiction)->toBe(['status' => $completion])
        ->and(ClinchStatus::where(['snapshot_id' => $this->snapshot->id] + $about)->sole()->shownStatus())->toBe('eliminated');
});

it('holds a completion that a snapshot copies with its lists against the status it copies', function () {
    Queue::fake([ReproveSolverClaims::class, ReproveSolverClaimsLong::class]);
    // A snapshot with a completion on record against Atlanta's elimination, whose status still says that Atlanta is
    // out: as one has them that took its statuses from one snapshot and its lists from another.
    [$about, $completion] = ($this->atlantaIn)();
    ClinchStatus::where(['snapshot_id' => $this->snapshot->id] + $about)->sole()->update(['status' => 'eliminated', 'controls_destiny' => null]);
    ClinchContradiction::create(['snapshot_id' => $this->snapshot->id, 'question' => 'eliminated', 'results' => $completion] + $about);

    // Only the odds move: the next snapshot copies the statuses, and the completion with the lists.
    fakeOdds(pHome: 0.60);
    $copy = ($this->run)($this->asOf->addMinutes(20));

    $copied = ClinchStatus::where(['snapshot_id' => $copy->id] + $about)->sole();
    expect($copy->diagnostics['scenarios']['copied_from'])->toBe($this->snapshot->id)
        ->and(ClinchContradiction::where('snapshot_id', $copy->id)->count())->toBe(1)
        ->and($copied->reproof)->toBe('contradicted')
        ->and($copied->shownStatus())->toBe('alive')
        ->and($copied->contradiction)->toBe(['status' => $completion]);
});

it('shows none of a list once a search has found a completion against one of its ways, also when the list was computed again or copied', function () {
    [$first, $second] = Game::where('status', 'scheduled')->orderBy('sc_game_id')->take(2)->get()->all();
    $way = fn (Game $game, array $results, string $result): array => [['game_id' => $game->id, 'results' => $results, 'season_team_id' => $game->home_season_team_id, 'result' => $result]];
    // Two ways a search proved when the list was worked out, then three that rest on the solver.
    $ways = [$way($second, ['home', 'tie'], 'win_or_tie'), $way($first, ['tie'], 'tie'), $way($first, ['home'], 'win'), $way($second, ['home'], 'win'), $way($first, ['away'], 'loss')];
    $this->status->update(['by_solver' => false]);
    $this->list->update([
        'alternatives' => $ways, 'ways_by_solver' => [false, false, true, true, true], 'ways_total' => 5, 'ways_proven' => 2,
        // A search has confirmed the first and the third of the ways to prove; the second is still to be searched.
        'solver_kept' => array_slice($ways, 2), 'kept_reproof' => ['confirmed', null, 'confirmed'], 'kept_written' => [true, true, true],
    ]);
    $page = fn (Snapshot $snapshot): array => Arr::only(collect(app(LeagueOdds::class)->scenarios($snapshot->season, $snapshot->refresh(), $this->list->seasonTeam)['lists'])
        ->first(fn (array $list): bool => $list['target'] === $this->list->target && $list['outcome'] === 'eliminate'), ['alternatives', 'more', 'complete']);
    expect($this->list->shownAlternatives())->toBe([$ways[0], $ways[1], $ways[2], $ways[4]])
        ->and($page($this->snapshot)['alternatives'])->toHaveCount(4);
    // The search finds a completion against "the second game: home": in it every game is a home win. It lies inside
    // "the first game: home", which a search had confirmed, and "the second game: home or tie", which one had proved.
    ($this->answering)(['answer' => 'contradicted']);

    app(SolverReproof::class)->run($this->snapshot);

    // The engine contradicted itself on this list: none of its ways is shown.
    expect($this->list->refresh()->kept_reproof)->toBe(['confirmed', 'contradicted', 'confirmed'])
        ->and($this->list->shownAlternatives())->toBe([])
        ->and($this->list->moreWays())->toBe(0)
        ->and($this->list->shownComplete())->toBeFalse()
        ->and($page($this->snapshot))->toEqual(['alternatives' => [], 'more' => 0, 'complete' => false]);

    // The list computed again, as after a long scenarios run: a new row, with nothing of what the search found. The
    // snapshot still has the completion, and the page shows none of the list.
    $again = $this->list->replicate()->fill(['kept_reproof' => [null, null, null], 'reproof' => null, 'contradiction' => null]);
    $this->list->delete();
    $again->save();
    expect($again->shownAlternatives())->toBe([$ways[0], $ways[1]])
        ->and($page($this->snapshot))->toEqual(['alternatives' => [], 'more' => 0, 'complete' => false]);

    // Nor does the page of a snapshot that copies the list.
    Queue::fake([ReproveSolverClaims::class, ReproveSolverClaimsLong::class]);
    fakeOdds(pHome: 0.60);
    $copy = ($this->run)($this->asOf->addMinutes(20));
    expect($copy->diagnostics['scenarios']['copied_from'])->toBe($this->snapshot->id)
        ->and($page($copy))->toEqual(['alternatives' => [], 'more' => 0, 'complete' => false]);
});

it('gives a contradiction to the copy that became current, though the list it was searched for was computed again meanwhile', function () {
    Queue::fake([ReproveSolverClaimsLong::class]);
    $this->status->update(['by_solver' => false]);
    $this->list->update(['kept_reproof' => ['undecided'], 'reproof' => 'undecided']);
    $copy = null;
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$copy): void {
        $engine->shouldReceive('reproveLong')->once()->andReturnUsing(function (array $input) use (&$copy): array {
            // Only the odds move: the next snapshot copies the list, and a search of its own confirms the way there.
            // Then the first snapshot's list is computed again, as after a long scenarios run.
            fakeOdds(pHome: 0.60);
            $copy = ($this->run)($this->asOf->addMinutes(20));
            ClinchScenario::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole()->update(['kept_reproof' => ['confirmed'], 'reproof' => 'confirmed']);
            $this->list->delete();

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => [['answer' => 'contradicted', 'searched' => true, 'results' => ($this->completion)($input['claims'][0]['conditions'])] + $input['claims'][0]],
                'runtime_ms' => 5,
            ];
        });
    });

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    // The completion is the copy's too, whatever the copy had for the way: its list shows nothing.
    $copied = ClinchScenario::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole();
    expect($copied->kept_reproof)->toBe(['contradicted'])
        ->and($copied->reproof)->toBe('contradicted')
        ->and($copied->shownAlternatives())->toBe([])
        ->and($copied->shownComplete())->toBeFalse()
        ->and(ClinchContradiction::where('snapshot_id', $this->snapshot->id)->count())->toBe(1)
        ->and(ClinchContradiction::where('snapshot_id', $copy->id)->sole()->results)->toBe($copied->contradiction[0]['results']);
});

it('gives the copy what stands for a claim, not an answer that the claim\'s own snapshot refused', function () {
    Queue::fake([ReproveSolverClaimsLong::class]);
    $this->status->update(['reproof' => 'undecided']);
    $this->list->update(['by_solver' => false]);
    $copy = null;
    $this->partialMock(EngineCli::class, function (MockInterface $engine) use (&$copy): void {
        $engine->shouldReceive('reproveLong')->once()->andReturnUsing(function (array $input) use (&$copy): array {
            // Only the odds move: the next snapshot copies the status, undecided. Then another run finds a completion
            // against the claim, while this search is about to confirm it.
            fakeOdds(pHome: 0.60);
            $copy = ($this->run)($this->asOf->addMinutes(20));
            $this->status->update(['reproof' => 'contradicted', 'contradiction' => ['status' => ($this->completion)()]]);

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => [['answer' => 'confirmed', 'searched' => true] + $input['claims'][0]],
                'runtime_ms' => 5,
            ];
        });
    });

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    // The claim stays contradicted where it was searched, and that is what the copy gets, with the completion.
    $copied = ClinchStatus::where(['snapshot_id' => $copy->id, 'by_solver' => true])->sole();
    expect($this->status->refresh()->reproof)->toBe('contradicted')
        ->and($copied->reproof)->toBe('contradicted')
        ->and($copied->shownStatus())->toBe('alive')
        ->and($copied->contradiction)->toBe(['status' => ($this->completion)()]);
});

it('ends the long search after the claim it is on once a deploy has told the queue workers to restart', function () {
    $ways = $this->list->alternatives;
    $this->status->update(['by_solver' => false]);
    $this->list->update(['solver_kept' => [$ways[0], $ways[1]], 'kept_reproof' => ['undecided', 'undecided'], 'reproof' => 'undecided']);
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('reproveLong')->once()
        ->andReturnUsing(function (array $input): array {
            $this->artisan('queue:restart')->run();

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => [['answer' => 'confirmed', 'searched' => true] + $input['claims'][0]],
                'runtime_ms' => 5,
            ];
        }));

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    // The answer it had is kept; the other way waits for the next run, in the new release.
    expect($this->list->refresh()->kept_reproof)->toBe(['confirmed', 'undecided']);
});

it('keeps no answer of the long search for a list that was computed again while it searched', function () {
    $this->status->update(['by_solver' => false]);
    $this->list->update(['kept_reproof' => ['undecided'], 'reproof' => 'undecided']);
    $this->partialMock(EngineCli::class, fn (MockInterface $engine) => $engine->shouldReceive('reproveLong')->once()
        ->andReturnUsing(function (array $input): array {
            // As the refresh after a long scenarios run does: the list is a new row, pending again.
            $this->again = $this->list->replicate()->fill(['kept_reproof' => [null], 'reproof' => null]);
            $this->list->delete();
            $this->again->save();

            return [
                'schema' => 'reprove-output/1',
                'input_digest' => (new EngineCli)->inputDigest($input),
                'results' => [['answer' => 'confirmed', 'searched' => true] + $input['claims'][0]],
                'runtime_ms' => 5,
            ];
        }));

    app(SolverReproof::class)->runLong($this->snapshot->season_id);

    expect($this->again->refresh()->kept_reproof)->toBe([null])
        ->and($this->again->reproof)->toBeNull()
        ->and($this->again->shownComplete())->toBeFalse();
});
