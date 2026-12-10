<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Attributes\Fillable;
use Illuminate\Database\Eloquent\Attributes\Table;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;

/**
 * When a team clinches (features/14 §9, D89): of a run's `run_sims` sims (the snapshot's first ones, replayed), those in
 * which the team first had the target after `week`'s games: clinched a playoff spot, its division or the top seed, or
 * been eliminated from the playoffs. Only weeks with sims have a row, and none for a target already decided. Kept for
 * the season's two latest runs.
 *
 * @property int $id
 * @property string $snapshot_id
 * @property int $season_team_id
 * @property string $target
 * @property int $week
 * @property int $sims
 * @property int $run_sims
 */
#[Table(name: 'clinch_week_odds', timestamps: false)]
#[Fillable(['snapshot_id', 'season_team_id', 'target', 'week', 'sims', 'run_sims'])]
class ClinchWeekOdds extends Model
{
    public const TARGETS = ['playoffs', 'division', 'top_seed', 'eliminated'];

    public const KEEP_RUNS = 2;

    /**
     * Deletes the season's runs older than its latest few (by the snapshots' `as_of`). Only runs older than the oldest
     * one kept go, as this sees them, so a run another job writes meanwhile is never deleted with them. Read first:
     * MySQL can't delete from a table a subquery of the same statement reads.
     */
    public static function prune(int $seasonId): void
    {
        $oldestKept = Snapshot::where('season_id', $seasonId)
            ->whereIn('id', self::select('snapshot_id'))
            ->orderByDesc('as_of')
            ->orderByDesc('id')
            ->offset(self::KEEP_RUNS - 1)
            ->first();
        if ($oldestKept === null) {
            return;
        }
        $older = Snapshot::where('season_id', $seasonId)
            ->where(fn (Builder $q) => $q->where('as_of', '<', $oldestKept->as_of)
                ->orWhere(fn (Builder $q) => $q->where('as_of', $oldestKept->as_of)->where('id', '<', $oldestKept->id)))
            ->select('id');
        self::whereIn('snapshot_id', $older)->delete();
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
        return ['week' => 'integer', 'sims' => 'integer', 'run_sims' => 'integer'];
    }
}
