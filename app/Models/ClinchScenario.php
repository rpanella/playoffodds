<?php

namespace App\Models;

use App\Services\Snapshots\SolverReproof;
use Illuminate\Database\Eloquent\Attributes\Fillable;
use Illuminate\Database\Eloquent\Attributes\Table;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;

/**
 * This week's scenarios for one team, target and outcome in a snapshot (features/14 §5): every way this week's
 * results clinch the target (or eliminate the team from it) whatever happens afterwards, from the standings engine.
 * Each alternative is a set of conditions that together decide it: per game, the `results` that meet it (home,
 * away or tie), and the same condition worded from `season_team_id`'s side as `result` (win, loss, tie, win_or_tie,
 * loss_or_tie or win_or_loss).
 *
 * A way that rests on the solver is pending until a search has proved it (`SolverReproof`): pages read
 * `shownAlternatives`, `shownComplete` and `moreWays`, never the columns themselves.
 *
 * A list can have thousands of ways. The row holds the first of them (`snapshots.scenarios.ways`), the ways a search
 * proved before those that rest on the solver, and counts the rest. A row from before that holds all of its ways and
 * no counts; it is shown by the same rule.
 *
 * @property int $id
 * @property string $snapshot_id
 * @property int $season_team_id
 * @property string $target playoffs, division or top_seed.
 * @property string $outcome clinch or eliminate.
 * @property int $week
 * @property bool $complete Every way is listed (an empty list: it can't happen this week).
 * @property bool $by_solver Some way rests on the solver, not on a search (D73).
 * @property string|null $reproof What searching its kept ways again without the solver found, once each has been searched: confirmed, undecided or contradicted (the worst of them).
 * @property list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>> $alternatives
 * @property int|null $ways_total How many ways the engine listed; `alternatives` holds the first of them.
 * @property int|null $ways_proven How many of those a search proved (the others rest on the solver).
 * @property list<bool>|null $ways_by_solver Per alternative, whether it rests on the solver.
 * @property list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>|null $solver_kept The ways the list holds that rest on the solver, which the search proves again.
 * @property list<string|null>|null $kept_reproof Per kept way, what the search found; null until it has been searched.
 * @property list<array{way: int, results: list<array{game: string, result: string}>}>|null $contradiction The completions that contradict kept ways: every game that was open, with its result.
 * @property string $method_version
 */
#[Table(timestamps: false)]
#[Fillable(['snapshot_id', 'season_team_id', 'target', 'outcome', 'week', 'complete', 'by_solver', 'reproof', 'alternatives', 'ways_total', 'ways_proven', 'ways_by_solver', 'solver_kept', 'kept_reproof', 'contradiction', 'method_version'])]
class ClinchScenario extends Model
{
    public const CLINCH = 'clinch';

    public const ELIMINATE = 'eliminate';

    /** @return BelongsTo<SeasonTeam, $this> */
    public function seasonTeam(): BelongsTo
    {
        return $this->belongsTo(SeasonTeam::class);
    }

    /** Whether every way of the list is proved: none rests on the solver, or a search has confirmed each one that does. */
    public function proven(): bool
    {
        return ! $this->by_solver || $this->reproof === SolverReproof::CONFIRMED;
    }

    /**
     * The ways to show: those the row holds once the list is proved, and until then those of them that don't rest on
     * the solver; never more than a page shows (`snapshots.scenarios.ways`).
     *
     * @return list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>
     */
    public function shownAlternatives(): array
    {
        return array_slice($this->showable(), 0, max(1, config()->integer('snapshots.scenarios.ways')));
    }

    /**
     * How many ways the list has beside the ones shown, counting only what may be shown: all of them once the list
     * is proved, and until then those a search proved. A row without counts holds every way it has.
     */
    public function moreWays(): int
    {
        $known = $this->proven() ? $this->ways_total : $this->ways_proven;

        return max(0, ($known ?? count($this->showable())) - count($this->shownAlternatives()));
    }

    /**
     * The ways the row holds that may be shown, as many as there are, those a search proved before those that rest
     * on the solver: the order a row is written in, so that the ways shown first are the same before and after the
     * list is proved, also for a row that was stored whole.
     *
     * @return list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>
     */
    private function showable(): array
    {
        $bySolver = $this->ways_by_solver ?? [];
        if (! $this->proven()) {
            return array_values(array_filter($this->alternatives, fn (int $way): bool => ($bySolver[$way] ?? true) === false, ARRAY_FILTER_USE_KEY));
        }
        $ways = array_keys($this->alternatives);
        usort($ways, fn (int $a, int $b): int => [$bySolver[$a] ?? false, $a] <=> [$bySolver[$b] ?? false, $b]);

        return array_map(fn (int $way): array => $this->alternatives[$way], $ways);
    }

    /** Whether to show the list as complete: it is, and none of its ways is pending. */
    public function shownComplete(): bool
    {
        return $this->complete && $this->proven();
    }

    /**
     * @return array<string, string>
     */
    protected function casts(): array
    {
        return [
            'complete' => 'boolean',
            'by_solver' => 'boolean',
            'alternatives' => 'array',
            'ways_total' => 'integer',
            'ways_proven' => 'integer',
            'ways_by_solver' => 'array',
            'solver_kept' => 'array',
            'kept_reproof' => 'array',
            'contradiction' => 'array',
        ];
    }
}
