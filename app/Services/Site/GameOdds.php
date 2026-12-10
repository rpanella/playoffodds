<?php

namespace App\Services\Site;

use App\Models\Game;
use App\Models\GameConditional;
use App\Models\GamePairedOdds;
use App\Models\Season;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Models\Team;
use App\Models\TeamOdds;
use Illuminate\Database\Eloquent\Collection;

/**
 * Odds by the result of each game still to play (features/13), from the current snapshot: this week's games with each
 * team's odds if it wins or loses, a team's rooting guide for the week and what each of its games is worth.
 *
 * This week's games come from the paired runs once written (each game forced both ways on the same sims, D88), the
 * rest from the run's counts (the worlds where the game went each way, D87). A swing (odds if the home team wins minus
 * if the away team wins) carries sampling noise either way: one under a point, or within two standard errors, is
 * reported as not mattering; with too few sims for a result there's no swing at all (null), which is not the same.
 */
class GameOdds
{
    /** A swing smaller than this (a probability) doesn't matter, however precise. */
    public const MIN_SWING = 0.01;

    /** Results with fewer sims than this give no odds: too noisy to show. */
    public const MIN_SIMS = 200;

    /** How many other games a team's page lists as the biggest left, after this week. */
    public const OTHER_GAMES = 5;

    /** The first engine version whose runs count odds by game result: from it, no counts means no games left. */
    public const COUNTS_SINCE_ENGINE = '0.2.0';

    /** As in the scenarios (D63): once the earliest week has this many games left or fewer, the next week joins it. */
    public const CARRY_GAMES = 2;

    /**
     * This week's games, by kickoff, each with both teams' odds now, if they win and if they lose, and the other teams
     * the game matters most to. No games once the regular season is over; null when the snapshot's run didn't count.
     *
     * @return array{week: int|null, games: list<array<string, mixed>>}|null
     */
    public function week(Season $season, Snapshot $snapshot): ?array
    {
        $window = $this->window($this->countedGames($snapshot));
        if ($window === null) {
            return self::counted($snapshot) ? ['week' => null, 'games' => []] : null;
        }
        $ids = $window['games']->modelKeys();
        $counts = GameConditional::where('snapshot_id', $snapshot->id)->whereIn('game_id', $ids)->with('seasonTeam.team')->get()->groupBy('game_id');
        $paired = GamePairedOdds::where('snapshot_id', $snapshot->id)->whereIn('game_id', $ids)->with('seasonTeam.team')->get()->groupBy('game_id');
        $now = TeamOdds::where('snapshot_id', $snapshot->id)->get()->keyBy('season_team_id');
        $tz = $season->league->timezone;

        $games = $window['games']->map(function (Game $g) use ($counts, $paired, $now, $tz): array {
            $rows = $paired[$g->id] ?? $counts[$g->id];
            $byTeam = $rows->keyBy('season_team_id');
            $estimate = fn (int $seasonTeamId): array => self::estimate($byTeam[$seasonTeamId] ?? null, $rows->first());
            $side = function (int $seasonTeamId, Team $team, bool $home) use ($estimate, $now): array {
                $e = $estimate($seasonTeamId);
                $o = $now[$seasonTeamId] ?? null;

                return self::team($team) + [
                    'now' => $o === null ? null : ['playoffs' => $o->p_playoffs, 'division' => $o->p_division, 'top_seed' => $o->p_top_seed],
                    'win' => $home ? $e['if_home'] : $e['if_away'],
                    'lose' => $home ? $e['if_away'] : $e['if_home'],
                ];
            };
            $others = $byTeam->except([$g->home_season_team_id, $g->away_season_team_id])
                ->map(fn (GameConditional|GamePairedOdds $row): array => ['row' => $row, 'swing' => self::estimate($row, $row)['swing']])
                ->filter(fn (array $x): bool => $x['swing'] !== null && $x['swing']['matters'])
                ->sortByDesc(fn (array $x): float => abs($x['swing']['value']))
                ->take(3)
                ->map(fn (array $x): array => self::team($x['row']->seasonTeam->team) + ['swing' => $x['swing'], 'root_for' => self::rootFor($g, $x['swing'])]);

            return self::gameInfo($g, $tz) + [
                'forced' => isset($paired[$g->id]),
                'home' => $side($g->home_season_team_id, $g->homeTeam->team, true),
                'away' => $side($g->away_season_team_id, $g->awayTeam->team, false),
                'others' => array_values($others->all()),
            ];
        });

        return ['week' => $window['week'], 'games' => array_values($games->all())];
    }

    /**
     * A team's games by what they're worth to it: this week's games (its own and everyone else's), those that matter
     * first, biggest first, the rest after them by kickoff; its own games left, each with its odds if it wins or loses;
     * and the other games after this week that matter most to it. Null when there's nothing to show.
     *
     * @return array{week: int|null, rooting: list<array<string, mixed>>, schedule: list<array<string, mixed>>, others: list<array<string, mixed>>}|null
     */
    public function forTeam(Season $season, Snapshot $snapshot, SeasonTeam $team): ?array
    {
        $games = $this->countedGames($snapshot);
        $window = $this->window($games);
        if ($window === null) {
            return null;
        }
        $tz = $season->league->timezone;
        $mine = GameConditional::where('snapshot_id', $snapshot->id)->where('season_team_id', $team->id)->get()->keyBy('game_id');
        // Each game's sims by result (counted) or per forced result (paired), the same on all its rows: for a game
        // where the team has none (0 everywhere).
        $sims = GameConditional::where('snapshot_id', $snapshot->id)
            ->select('game_id')
            ->selectRaw('max(sims_home) as sims_home, max(sims_away) as sims_away, max(sims_tie) as sims_tie')
            ->groupBy('game_id')
            ->get()
            ->keyBy('game_id');
        $pairedSims = GamePairedOdds::where('snapshot_id', $snapshot->id)
            ->select('game_id')
            ->selectRaw('max(sims) as sims')
            ->groupBy('game_id')
            ->get()
            ->keyBy('game_id');
        // Read after which games are paired: a batch is written in one transaction, so a game seen paired above has all
        // its rows here. Read before, a batch landing between the two would show the team at 0 in those games.
        $minePaired = GamePairedOdds::where('snapshot_id', $snapshot->id)->where('season_team_id', $team->id)->get()->keyBy('game_id');
        $estimateOf = fn (Game $g): array => isset($pairedSims[$g->id])
            ? self::estimate($minePaired[$g->id] ?? null, $pairedSims[$g->id])
            : self::estimate($mine[$g->id] ?? null, $sims[$g->id]);
        $isOwn = fn (Game $g): bool => in_array($team->id, [$g->home_season_team_id, $g->away_season_team_id], true);
        $byGame = function (Game $g) use ($tz, $estimateOf, $isOwn): array {
            $e = $estimateOf($g);

            return self::gameInfo($g, $tz) + $e + ['root_for' => $e['swing'] === null ? null : self::rootFor($g, $e['swing']), 'own' => $isOwn($g)];
        };
        $matters = fn (array $x): bool => $x['swing'] !== null && $x['swing']['matters'];

        $windowIds = $window['games']->modelKeys();
        $rooting = $games->filter(fn (Game $g): bool => in_array($g->id, $windowIds, true))->map($byGame)
            ->sortBy(fn (array $x): array => $matters($x) ? [0, -abs($x['swing']['value'])] : [1, 0]);

        $schedule = $games->filter($isOwn)->map(function (Game $g) use ($team, $estimateOf, $tz): array {
            $home = $g->home_season_team_id === $team->id;
            $e = $estimateOf($g);
            $swing = $e['swing'];

            return self::gameInfo($g, $tz) + [
                'opponent' => self::team($home ? $g->awayTeam->team : $g->homeTeam->team),
                'at_home' => $home,
                'p_win' => $g->p_home === null ? null : ($home ? $g->p_home : 1 - $g->p_home),
                'win' => $home ? $e['if_home'] : $e['if_away'],
                'lose' => $home ? $e['if_away'] : $e['if_home'],
                // The swing from the team's side: what winning is worth over losing.
                'swing' => $swing === null ? null : ['value' => $home ? $swing['value'] : -$swing['value']] + $swing,
                'forced' => $e['forced'],
            ];
        });

        $others = $games->reject(fn (Game $g): bool => $isOwn($g) || in_array($g->id, $windowIds, true))->map($byGame)
            ->filter($matters)
            ->sortByDesc(fn (array $x): float => abs($x['swing']['value']))
            ->take(self::OTHER_GAMES);

        return [
            'week' => $window['week'],
            'rooting' => array_values($rooting->all()),
            'schedule' => array_values($schedule->all()),
            'others' => array_values($others->all()),
        ];
    }

    /**
     * This week's games among those the snapshot counted, by kickoff: the games its paired runs force (D88).
     *
     * @return Collection<int, Game>
     */
    public function thisWeek(Snapshot $snapshot): Collection
    {
        return $this->window($this->countedGames($snapshot))['games'] ?? new Collection;
    }

    /**
     * The games the snapshot counted (those still to play at its `as_of`), by kickoff.
     *
     * @return Collection<int, Game>
     */
    private function countedGames(Snapshot $snapshot): Collection
    {
        return Game::whereIn('id', GameConditional::select('game_id')->where('snapshot_id', $snapshot->id))
            ->with('homeTeam.team', 'awayTeam.team')
            ->orderBy('start_at')
            ->orderBy('sc_game_id')
            ->get();
    }

    /** Whether the snapshot's run counted odds by game result, so that no counts means no games left. */
    private static function counted(Snapshot $snapshot): bool
    {
        return $snapshot->engine_version !== null && version_compare($snapshot->engine_version, self::COUNTS_SINCE_ENGINE, '>=');
    }

    /**
     * This week's games of those counted: the earliest week's, with the next week's once the earliest is down to its
     * last games, as the scenarios take them. Null when there are none.
     *
     * @param  Collection<int, Game>  $games
     * @return array{week: int|null, games: Collection<int, Game>}|null
     */
    private function window(Collection $games): ?array
    {
        if ($games->isEmpty()) {
            return null;
        }
        $weeks = $games->pluck('week')->filter()->unique()->sort()->values();
        $first = $weeks->first();
        $next = $weeks->count() > 1 && $games->where('week', $first)->count() <= self::CARRY_GAMES ? $weeks[1] : null;

        return [
            'week' => $next ?? $first,
            'games' => $games->filter(fn (Game $g): bool => $g->week === $first || ($next !== null && $g->week === $next))->values(),
        ];
    }

    /**
     * The week of this week's games by the same rule as `window`, from the weeks of the games still to play (one per
     * game): the earliest, or the next once the earliest is down to its last games. Null when none is left.
     *
     * @param  list<int|null>  $weeks
     */
    public static function windowWeek(array $weeks): ?int
    {
        $counts = array_count_values(array_filter($weeks, fn (?int $w): bool => $w !== null));
        if ($counts === []) {
            return null;
        }
        ksort($counts);
        $order = array_keys($counts);

        return count($order) > 1 && $counts[$order[0]] <= self::CARRY_GAMES ? $order[1] : $order[0];
    }

    /**
     * What a game says about one team, from its row (counted or paired), or, when the team has none (it reaches no
     * target either way, so the engine left it out), from zeros over the game's sims, read off `$sims` (any row of the
     * game). Its odds if the home or the away team wins (null with too few sims), the swing, and whether the result
     * was forced (paired) or counted.
     *
     * @return array{if_home: array<string, float>|null, if_away: array<string, float>|null, swing: array{target: string, value: float, se: float, matters: bool}|null, forced: bool}
     */
    private static function estimate(GameConditional|GamePairedOdds|null $row, GameConditional|GamePairedOdds $sims): array
    {
        if ($sims instanceof GamePairedOdds) {
            return self::paired($row instanceof GamePairedOdds ? $row : null, $sims->sims);
        }

        return self::countedEstimate($row instanceof GameConditional ? $row : null, $sims);
    }

    /** @return array{if_home: array<string, float>|null, if_away: array<string, float>|null, swing: array{target: string, value: float, se: float, matters: bool}|null, forced: bool} */
    private static function countedEstimate(?GameConditional $c, GameConditional $sims): array
    {
        [$simsHome, $simsAway] = [$sims->sims_home, $sims->sims_away];
        $count = fn (string $target, string $result): int => $c === null ? 0 : $c->{"{$target}_{$result}"};
        $odds = function (string $result, int $n) use ($count): ?array {
            if ($n < self::MIN_SIMS) {
                return null;
            }
            $odds = [];
            foreach (GameConditional::TARGETS as $target) {
                $odds[$target] = fdiv($count($target, $result), $n);
            }

            return $odds;
        };
        $swing = null;
        if ($simsHome >= self::MIN_SIMS && $simsAway >= self::MIN_SIMS) {
            $swings = [];
            foreach (GameConditional::TARGETS as $target) {
                $home = fdiv($count($target, 'home'), $simsHome);
                $away = fdiv($count($target, 'away'), $simsAway);
                $swings[] = self::swingOf($target, $home - $away, sqrt($home * (1 - $home) / $simsHome + $away * (1 - $away) / $simsAway));
            }
            $swing = self::largest($swings);
        }

        return ['if_home' => $odds('home', $simsHome), 'if_away' => $odds('away', $simsAway), 'swing' => $swing, 'forced' => false];
    }

    /**
     * From paired runs: the odds with each side's win forced, and the swing with the standard error of a paired
     * difference, from the sims where the two forced runs disagree.
     *
     * @return array{if_home: array<string, float>|null, if_away: array<string, float>|null, swing: array{target: string, value: float, se: float, matters: bool}|null, forced: bool}
     */
    private static function paired(?GamePairedOdds $p, int $sims): array
    {
        if ($sims < self::MIN_SIMS) {
            return ['if_home' => null, 'if_away' => null, 'swing' => null, 'forced' => true];
        }
        $count = fn (string $target, string $what): int => $p === null ? 0 : $p->{"{$target}_{$what}"};
        $ifHome = [];
        $ifAway = [];
        $swings = [];
        foreach (GameConditional::TARGETS as $target) {
            $ifHome[$target] = fdiv($count($target, 'home'), $sims);
            $ifAway[$target] = fdiv($count($target, 'away'), $sims);
            // From the whole counts, so a swing of exactly a point is one.
            $value = fdiv($count($target, 'home') - $count($target, 'away'), $sims);
            $variance = max(0.0, fdiv($count($target, 'discordant'), $sims) - $value * $value);
            $swings[] = self::swingOf($target, $value, sqrt($variance / $sims));
        }

        return ['if_home' => $ifHome, 'if_away' => $ifAway, 'swing' => self::largest($swings), 'forced' => true];
    }

    /** @return array{target: string, value: float, se: float, matters: bool} */
    private static function swingOf(string $target, float $value, float $se): array
    {
        return ['target' => $target, 'value' => $value, 'se' => $se, 'matters' => abs($value) >= self::MIN_SWING && abs($value) > 2 * $se];
    }

    /**
     * The swing for the target the game moves most beyond the noise, or, when it moves none beyond it, most.
     *
     * @param  list<array{target: string, value: float, se: float, matters: bool}>  $swings
     * @return array{target: string, value: float, se: float, matters: bool}
     */
    private static function largest(array $swings): array
    {
        usort($swings, fn (array $a, array $b): int => [$b['matters'], abs($b['value'])] <=> [$a['matters'], abs($a['value'])]);

        return $swings[0];
    }

    /**
     * The side whose win helps, when the game matters.
     *
     * @param  array<string, mixed>  $swing
     * @return array<string, string>|null
     */
    private static function rootFor(Game $g, array $swing): ?array
    {
        if (! $swing['matters']) {
            return null;
        }

        return self::team($swing['value'] > 0 ? $g->homeTeam->team : $g->awayTeam->team);
    }

    /** @return array<string, mixed> */
    private static function gameInfo(Game $g, string $tz): array
    {
        return [
            'id' => $g->id,
            'week' => $g->week,
            'date' => $g->start_at->setTimezone($tz)->toDateString(),
            'kickoff' => $g->status === 'scheduled-tbd' ? null : $g->start_at->setTimezone($tz)->format('D g:i A'),
            'home_team' => self::team($g->homeTeam->team),
            'away_team' => self::team($g->awayTeam->team),
            'neutral' => $g->neutral,
        ];
    }

    /** @return array{name: string, abbreviation: string, slug: string} */
    private static function team(Team $team): array
    {
        return ['name' => $team->name, 'abbreviation' => $team->abbreviation, 'slug' => $team->slug];
    }
}
