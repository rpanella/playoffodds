<?php

namespace App\Models;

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
 * @property int $id
 * @property string $snapshot_id
 * @property int $season_team_id
 * @property string $target playoffs, division or top_seed.
 * @property string $outcome clinch or eliminate.
 * @property int $week
 * @property bool $complete Every way is listed (an empty list: it can't happen this week).
 * @property bool $by_solver Some way rests on the integer program, not the exact search (D73).
 * @property string|null $reproof What searching its ways again without the solver found: confirmed, undecided or contradicted.
 * @property list<list<array{game_id: int, results: list<string>, season_team_id: int, result: string}>> $alternatives
 * @property string $method_version
 */
#[Table(timestamps: false)]
#[Fillable(['snapshot_id', 'season_team_id', 'target', 'outcome', 'week', 'complete', 'by_solver', 'reproof', 'alternatives', 'method_version'])]
class ClinchScenario extends Model
{
    public const CLINCH = 'clinch';

    public const ELIMINATE = 'eliminate';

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
            'complete' => 'boolean',
            'by_solver' => 'boolean',
            'alternatives' => 'array',
        ];
    }
}
