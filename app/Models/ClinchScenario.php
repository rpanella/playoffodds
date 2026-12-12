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
 * A way that rests on the solver is pending until a search has proved it (`SolverReproof`): the search goes through
 * the list's kept ways, and a way is proved once the kept way with its conditions is confirmed, or once every kept way
 * is. A list with a completion on record against one of its ways shows none of them (`disproved`). Pages read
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
 * @property string|null $reproof What searching its kept ways again without the solver found, once each has been searched: confirmed, undecided_long, undecided or contradicted (the worst of them, in that order).
 * @property list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>> $alternatives
 * @property int|null $ways_total How many ways the engine listed; `alternatives` holds the first of them.
 * @property int|null $ways_proven How many of those a search proved (the others rest on the solver).
 * @property list<bool>|null $ways_by_solver Per alternative, whether it rests on the solver.
 * @property list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>|null $solver_kept The ways the list holds that rest on the solver, which the search proves again.
 * @property list<string|null>|null $kept_reproof Per kept way, what the search found; null until it has been searched.
 * @property list<bool>|null $kept_written Per kept way, whether it is one of the list's ways as written; null for a row from before it was kept.
 * @property list<array{way: int, results: list<array{game: string, result: string}>}>|null $contradiction The completions that contradict kept ways: every game that was open, with its result.
 * @property string $method_version
 */
#[Table(timestamps: false)]
#[Fillable(['snapshot_id', 'season_team_id', 'target', 'outcome', 'week', 'complete', 'by_solver', 'reproof', 'alternatives', 'ways_total', 'ways_proven', 'ways_by_solver', 'solver_kept', 'kept_reproof', 'kept_written', 'contradiction', 'method_version'])]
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
     * Whether a search found a completion against one of the list's ways. That is a fault of the engine, and the
     * completion breaks every way it lies inside, whatever a search said of that way: the list shows none of its
     * ways, and counts none. (A snapshot's page asks the same of the snapshot's `ClinchContradiction` rows, which
     * stay when the list is computed again.)
     */
    public function disproved(): bool
    {
        return ($this->contradiction ?? []) !== [] || in_array(SolverReproof::CONTRADICTED, $this->kept_reproof ?? [], true);
    }

    /**
     * The ways to show: those the row holds once the list is proved, and until then those of them that don't rest on
     * the solver, and the ways a search has confirmed on their own; never more than a page shows
     * (`snapshots.scenarios.ways`).
     *
     * @return list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>
     */
    public function shownAlternatives(): array
    {
        return array_slice($this->showable()['ways'], 0, max(1, config()->integer('snapshots.scenarios.ways')));
    }

    /**
     * How many ways the list has beside the ones shown, counting only what may be shown: all of them once the list
     * is proved, and until then those a search proved, when the list was worked out or since. A row without counts
     * holds every way it has.
     */
    public function moreWays(): int
    {
        $showable = $this->showable();
        if ($this->disproved()) {
            return 0;
        }
        $known = $this->proven() ? $this->ways_total : ($this->ways_proven === null ? null : $this->ways_proven + $showable['confirmed']);
        $shown = min(count($showable['ways']), max(1, config()->integer('snapshots.scenarios.ways')));

        return max(0, ($known ?? count($showable['ways'])) - $shown);
    }

    /**
     * A way as a value: the games it names, each with the results that meet it, whatever the order of either. Two
     * ways with the same value are one way.
     *
     * @param  list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>  $way
     */
    public static function wayKey(array $way): string
    {
        $byGame = [];
        foreach ($way as $condition) {
            $results = $condition['results'];
            sort($results);
            $byGame[$condition['game_id']] = $results;
        }
        ksort($byGame);

        return json_encode($byGame, JSON_THROW_ON_ERROR);
    }

    /**
     * The ways that may be shown (`ways`), as many as there are and each once, those a search proved when the list
     * was worked out before those that rest on the solver: the order a row is written in, so that the ways shown
     * first are the same before and after the list is proved, also for a row that was stored whole.
     *
     * Until the list is proved, a way that rests on the solver may be shown once a search has confirmed the kept way
     * with the same conditions: that search proved this way, whatever becomes of the others. Those the row holds come
     * first; the others are read from the kept ways, which are stored as the list's ways are. `confirmed` is how many
     * of the list's ways were proved so.
     *
     * A list that is disproved shows none.
     *
     * @return array{ways: list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>, confirmed: int}
     */
    private function showable(): array
    {
        if ($this->disproved()) {
            return ['ways' => [], 'confirmed' => 0];
        }
        $alternatives = $this->alternatives;
        $proven = $this->proven();
        $bySolver = $this->ways_by_solver ?? [];
        // A way without a flag counts as resting on the solver while the list isn't proved.
        $rests = fn (int $way): bool => $bySolver[$way] ?? ! $proven;
        $order = array_keys($alternatives);
        usort($order, fn (int $a, int $b): int => [$rests($a), $a] <=> [$rests($b), $b]);

        $written = $this->kept_written;
        $confirmed = $proven ? [] : $this->confirmedKept($written);
        $ways = [];
        $shown = []; // by value: a way is shown once
        $held = 0; // the confirmed ways among those the row holds
        foreach ($order as $way) {
            $key = self::wayKey($alternatives[$way]);
            if (isset($shown[$key]) || (! $proven && $rests($way) && ! isset($confirmed[$key]))) {
                continue;
            }
            $shown[$key] = true;
            $ways[] = $alternatives[$way];
            $held += $rests($way) ? 1 : 0;
        }
        // A row from before `kept_written` can't tell which of its other kept ways are ways of the list.
        foreach ($written === null ? [] : $confirmed as $key => $way) {
            if (! isset($shown[$key])) {
                $ways[] = $way;
            }
        }

        return ['ways' => $ways, 'confirmed' => $proven ? 0 : ($written === null ? $held : count($confirmed))];
    }

    /**
     * The kept ways a search has confirmed that are ways of the list as written, by their value (`wayKey`): each is a
     * way of the list proved on its own. For a row from before `kept_written`, every confirmed kept way.
     *
     * @param  list<bool>|null  $written
     * @return array<string, list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>>
     */
    private function confirmedKept(?array $written): array
    {
        $kept = $this->solver_kept ?? [];
        $outcomes = $this->kept_reproof ?? [];
        $keys = array_map(self::wayKey(...), $kept);
        // By value, so that a kept way given twice is one way, confirmed if either is.
        $writtenKeys = [];
        foreach ($written ?? [] as $k => $isWritten) {
            if ($isWritten && isset($keys[$k])) {
                $writtenKeys[$keys[$k]] = true;
            }
        }
        $confirmed = [];
        foreach ($kept as $k => $way) {
            if (($outcomes[$k] ?? null) === SolverReproof::CONFIRMED && ($written === null || isset($writtenKeys[$keys[$k]]))) {
                $confirmed[$keys[$k]] ??= $way;
            }
        }

        return $confirmed;
    }

    /** Whether to show the list as complete: it is, none of its ways is pending, and no completion stands against it. */
    public function shownComplete(): bool
    {
        return $this->complete && $this->proven() && ! $this->disproved();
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
            'kept_written' => 'array',
            'contradiction' => 'array',
        ];
    }
}
