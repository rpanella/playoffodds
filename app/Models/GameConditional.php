<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Attributes\Fillable;
use Illuminate\Database\Eloquent\Attributes\Table;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;

/**
 * One team's odds by the result of one game still to play, as counts from a snapshot's run (features/13 §2): of the
 * sims with each result, how many the team made the playoffs, won its division and took the top seed in. Counted in
 * the run's worlds, not with the result forced. Written for a snapshot that becomes current, and kept only while it is
 * one of the season's latest published snapshots; a team that reached no target under any result of the game has no
 * row. Every row of a game in a snapshot has the same `sims_*`.
 *
 * @property int $id
 * @property string $snapshot_id
 * @property int $game_id
 * @property int $season_team_id
 * @property int $sims_home
 * @property int $sims_away
 * @property int $sims_tie
 * @property int $playoffs_home
 * @property int $playoffs_away
 * @property int $playoffs_tie
 * @property int $division_home
 * @property int $division_away
 * @property int $division_tie
 * @property int $top_seed_home
 * @property int $top_seed_away
 * @property int $top_seed_tie
 */
#[Table(name: 'game_conditionals', timestamps: false)]
#[Fillable([
    'snapshot_id', 'game_id', 'season_team_id', 'sims_home', 'sims_away', 'sims_tie', 'playoffs_home', 'playoffs_away',
    'playoffs_tie', 'division_home', 'division_away', 'division_tie', 'top_seed_home', 'top_seed_away', 'top_seed_tie',
])]
class GameConditional extends Model
{
    /** The targets counted, as the columns' prefixes. */
    public const TARGETS = ['playoffs', 'division', 'top_seed'];

    /** How many of the season's latest published snapshots keep their rows, so a page mid-switch still finds them. */
    public const KEEP_SNAPSHOTS = 3;

    /**
     * Deletes a season's odds by game result, counted and paired, for snapshots no longer among its latest published
     * ones (those with no games left among them, so a finished season's go too). `$current` always keeps its own: it
     * may share its as_of with earlier ones. IDs are ULIDs, so they break ties in the order the runs started.
     */
    public static function prune(Snapshot $current): void
    {
        $keep = Snapshot::where('season_id', $current->season_id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->orderByDesc('as_of')
            ->orderByDesc('id')
            ->limit(self::KEEP_SNAPSHOTS)
            ->pluck('id')
            ->push($current->id);
        $season = Snapshot::where('season_id', $current->season_id)->select('id');
        self::whereIn('snapshot_id', $season)->whereNotIn('snapshot_id', $keep)->delete();
        GamePairedOdds::whereIn('snapshot_id', $season)->whereNotIn('snapshot_id', $keep)->delete();
    }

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
        $casts = [];
        foreach (['sims', ...self::TARGETS] as $count) {
            foreach (['home', 'away', 'tie'] as $result) {
                $casts["{$count}_{$result}"] = 'integer';
            }
        }

        return $casts;
    }
}
