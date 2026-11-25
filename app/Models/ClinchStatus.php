<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Attributes\Fillable;
use Illuminate\Database\Eloquent\Attributes\Table;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;

/**
 * Clinched, eliminated or alive for one team and target in a snapshot, from the standings engine's
 * search under the real tiebreakers (features/14). Never inferred from a probability.
 *
 * @property int $id
 * @property string $snapshot_id
 * @property int $season_team_id
 * @property string $target playoffs, division or top_seed.
 * @property string $status clinched, eliminated or alive.
 * @property bool|null $controls_destiny Alive teams only; null once clinched or eliminated.
 * @property bool $timed_out
 * @property bool $by_solver An elimination proved by the integer program, not the exact search (D73).
 * @property string|null $reproof What searching it again without the solver found: confirmed, undecided or contradicted.
 * @property string $method_version
 * @property array<string, mixed>|null $details
 */
#[Table(timestamps: false)]
#[Fillable(['snapshot_id', 'season_team_id', 'target', 'status', 'controls_destiny', 'timed_out', 'by_solver', 'reproof', 'method_version', 'details'])]
class ClinchStatus extends Model
{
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
            'details' => 'array',
        ];
    }
}
