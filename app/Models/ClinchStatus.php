<?php

namespace App\Models;

use App\Services\Snapshots\SolverReproof;
use Illuminate\Database\Eloquent\Attributes\Fillable;
use Illuminate\Database\Eloquent\Attributes\Table;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;

/**
 * Clinched, eliminated or alive for one team and target in a snapshot, from the standings engine's
 * search under the real tiebreakers (features/14). Never inferred from a probability.
 *
 * A claim that rests on the solver is pending until a search has proved it (`SolverReproof`): pages and the
 * scenarios run read `shownStatus` and `shownControlsDestiny`, never the columns themselves.
 *
 * @property int $id
 * @property string $snapshot_id
 * @property int $season_team_id
 * @property string $target playoffs, division or top_seed.
 * @property string $status clinched, eliminated or alive.
 * @property bool|null $controls_destiny Alive teams only; null once clinched or eliminated.
 * @property bool $timed_out
 * @property bool $by_solver The clinch or elimination rests on the solver: no search has proved it (D73).
 * @property string|null $reproof What searching it again without the solver found: confirmed, undecided (the long search takes it up), undecided_long or contradicted.
 * @property bool $destiny_by_solver "Controls its own destiny" rests on the solver.
 * @property string|null $destiny_reproof What searching that again found, as `reproof`.
 * @property array<string, list<array{game: string, result: string}>>|null $contradiction The completion that contradicts a claim, under `status` or `destiny`: every game that was open, with its result.
 * @property string $method_version
 * @property array<string, mixed>|null $details
 */
#[Table(timestamps: false)]
#[Fillable(['snapshot_id', 'season_team_id', 'target', 'status', 'controls_destiny', 'timed_out', 'by_solver', 'reproof', 'destiny_by_solver', 'destiny_reproof', 'contradiction', 'method_version', 'details'])]
class ClinchStatus extends Model
{
    public const ALIVE = 'alive';

    /**
     * The status to show and to act on: a clinch or an elimination that rests on the solver counts once a search
     * has confirmed it. Until then the team is alive; and so it is when a search found a completion against the
     * clinch or the elimination, whatever proved it.
     */
    public function shownStatus(): string
    {
        $pending = $this->by_solver && $this->reproof !== SolverReproof::CONFIRMED;

        return $pending || $this->reproof === SolverReproof::CONTRADICTED ? self::ALIVE : $this->status;
    }

    /**
     * Whether the team controls its own destiny, to show: a yes that rests on the solver is shown once a search has
     * confirmed it, is a no when a search contradicted it, and is left unsaid until then. Null for a team that isn't
     * alive, and for one whose clinch or elimination is still pending.
     */
    public function shownControlsDestiny(): ?bool
    {
        if ($this->status !== self::ALIVE || $this->controls_destiny !== true || ! $this->destiny_by_solver) {
            return $this->status === self::ALIVE ? $this->controls_destiny : null;
        }

        return match ($this->destiny_reproof) {
            SolverReproof::CONFIRMED => true,
            SolverReproof::CONTRADICTED => false,
            default => null,
        };
    }

    /** @return BelongsTo<SeasonTeam, $this> */
    public function seasonTeam(): BelongsTo
    {
        return $this->belongsTo(SeasonTeam::class);
    }

    /**
     * @return array<string, string>
     */
    protected function casts(): array
    {
        return [
            'controls_destiny' => 'boolean',
            'timed_out' => 'boolean',
            'by_solver' => 'boolean',
            'destiny_by_solver' => 'boolean',
            'contradiction' => 'array',
            'details' => 'array',
        ];
    }
}
