<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Attributes\Fillable;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Support\Carbon;

/**
 * A claim of a snapshot that rested on the engine's solver and that a search contradicted (`SolverReproof`), with the
 * completion that breaks it: a fault of the engine, kept whole for whoever looks into it. One row for each, kept
 * apart from the claim's own row, which is replaced when the snapshot's lists are computed again.
 *
 * @property int $id
 * @property string $snapshot_id
 * @property int $season_team_id
 * @property string $target playoffs, division or top_seed.
 * @property string $question clinched, eliminated or controls_destiny.
 * @property list<array{game: string, results: list<string>}>|null $conditions The way the claim is about, as the engine was asked; null for a status.
 * @property list<array{game: string, result: string}> $results The completion: every game that was still to play, with its result.
 * @property Carbon|null $created_at
 */
#[Fillable(['snapshot_id', 'season_team_id', 'target', 'question', 'conditions', 'results'])]
class ClinchContradiction extends Model
{
    public const UPDATED_AT = null;

    /** @return BelongsTo<Snapshot, $this> */
    public function snapshot(): BelongsTo
    {
        return $this->belongsTo(Snapshot::class);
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
            'conditions' => 'array',
            'results' => 'array',
        ];
    }
}
