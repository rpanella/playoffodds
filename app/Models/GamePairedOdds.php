<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Attributes\Fillable;
use Illuminate\Database\Eloquent\Attributes\Table;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;

/**
 * One team's odds with one of this week's games forced each way (features/13 §2): the snapshot's input run `sims`
 * times with the home win forced and again on the same draws with the away win forced. Per target: the sims the team
 * reached it in with the home win, with the away win, and in exactly one of the two, which gives the swing's standard
 * error: sqrt((discordant / sims − swing²) / sims). Kept like `GameConditional`; a team at 0 both ways has no row.
 *
 * @property int $id
 * @property string $snapshot_id
 * @property int $game_id
 * @property int $season_team_id
 * @property int $sims
 * @property int $playoffs_home
 * @property int $playoffs_away
 * @property int $playoffs_discordant
 * @property int $division_home
 * @property int $division_away
 * @property int $division_discordant
 * @property int $top_seed_home
 * @property int $top_seed_away
 * @property int $top_seed_discordant
 */
#[Table(name: 'game_paired_odds', timestamps: false)]
#[Fillable([
    'snapshot_id', 'game_id', 'season_team_id', 'sims', 'playoffs_home', 'playoffs_away', 'playoffs_discordant',
    'division_home', 'division_away', 'division_discordant', 'top_seed_home', 'top_seed_away', 'top_seed_discordant',
])]
class GamePairedOdds extends Model
{
    /** @return BelongsTo<Game, $this> */
    public function game(): BelongsTo
    {
        return $this->belongsTo(Game::class);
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
        $casts = ['sims' => 'integer'];
        foreach (GameConditional::TARGETS as $target) {
            foreach (['home', 'away', 'discordant'] as $count) {
                $casts["{$target}_{$count}"] = 'integer';
            }
        }

        return $casts;
    }
}
