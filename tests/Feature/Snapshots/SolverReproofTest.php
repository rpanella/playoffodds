<?php

// The claims that rest on the engine's solver (D73, D78), pending until the search alone has proved them, on the 2024
// season with the last week unplayed. Its week 17 needs no solver, so the tests mark some claims as resting on it.

use App\Jobs\ComputeClinch;
use App\Jobs\ReproveSolverClaims;
use App\Models\ClinchContradiction;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\Game;
use App\Models\Snapshot;
use App\Services\Snapshots\ClinchRunner;
use App\Services\Snapshots\EngineCli;
use App\Services\Snapshots\InputBuilder;
use App\Services\Snapshots\ScenarioOutputs;
use App\Services\Snapshots\ScenarioRunner;
use App\Services\Snapshots\SnapshotException;
use App\Services\Snapshots\SnapshotRunner;
use App\Services\Snapshots\SolverReproof;
use Carbon\CarbonImmutable;
use Illuminate\Database\Events\QueryExecuted;
use Illuminate\Support\Facades\DB;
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
    // The status stays as it shows while pending, for good; so does the list, without the way.
    expect($this->status->refresh()->reproof)->toBe('contradicted')
        ->and($this->status->shownStatus())->toBe('alive')
        ->and($this->status->contradiction)->toBe(['status' => $against['status']])
        ->and($this->list->refresh()->reproof)->toBe('contradicted')
        ->and($this->list->kept_reproof)->toBe(['contradicted'])
        ->and($this->list->contradiction)->toBe([['way' => 0, 'results' => $against['way']]])
        ->and($this->list->shownAlternatives())->toBe(array_slice($this->list->alternatives, 1))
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
