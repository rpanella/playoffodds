<?php

namespace App\Services\Site;

use App\Models\Game;
use App\Models\GameConditional;
use App\Models\Season;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Models\Team;
use App\Models\TeamOdds;
use Illuminate\Database\Eloquent\Collection;

/**
 * Odds by the result of each game still to play (features/13), from the current snapshot's counts: this week's games
 * with each team's odds if it wins or loses, a team's rooting guide for the week and what each of its games is worth.
 *
 * A swing (odds if the home team wins minus odds if the away team wins) comes from two sets of sims, so it carries
 * their sampling noise. One under a point, or within two standard errors, is reported as not mattering; with too few
 * sims for either result there's no swing at all (null), which is not the same as one that doesn't matter.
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
    private const CARRY_GAMES = 2;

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
        $counts = GameConditional::where('snapshot_id', $snapshot->id)->whereIn('game_id', $window['games']->modelKeys())
            ->with('seasonTeam.team')->get()->groupBy('game_id');
        $now = TeamOdds::where('snapshot_id', $snapshot->id)->get()->keyBy('season_team_id');
        $tz = $season->league->timezone;

        $games = $window['games']->map(function (Game $g) use ($counts, $now, $tz): array {
            $rows = $counts[$g->id];
            $byTeam = $rows->keyBy('season_team_id');
            $side = function (int $seasonTeamId, Team $team, bool $home) use ($byTeam, $rows, $now): array {
                $c = self::row($byTeam[$seasonTeamId] ?? null, $rows->first());
                $o = $now[$seasonTeamId] ?? null;

                return self::team($team) + [
                    'now' => $o === null ? null : ['playoffs' => $o->p_playoffs, 'division' => $o->p_division, 'top_seed' => $o->p_top_seed],
                    'win' => self::odds($c, $home ? 'home' : 'away'),
                    'lose' => self::odds($c, $home ? 'away' : 'home'),
                ];
            };
            $others = $byTeam->except([$g->home_season_team_id, $g->away_season_team_id])
                ->map(fn (GameConditional $c): array => ['row' => $c, 'swing' => self::swing($c)])
                ->filter(fn (array $x): bool => $x['swing'] !== null && $x['swing']['matters'])
                ->sortByDesc(fn (array $x): float => abs($x['swing']['value']))
                ->take(3)
                ->map(fn (array $x): array => self::team($x['row']->seasonTeam->team) + ['swing' => $x['swing'], 'root_for' => self::rootFor($g, $x['swing'])]);

            return self::gameInfo($g, $tz) + [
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
        // Each game's sims by result, the same on all its rows: for a game where the team has none (0 everywhere).
        $sims = GameConditional::where('snapshot_id', $snapshot->id)
            ->select('game_id')
            ->selectRaw('max(sims_home) as sims_home, max(sims_away) as sims_away, max(sims_tie) as sims_tie')
            ->groupBy('game_id')
            ->get()
            ->keyBy('game_id');
        $rowOf = fn (Game $g): GameConditional => self::row($mine[$g->id] ?? null, $sims[$g->id]);
        $isOwn = fn (Game $g): bool => in_array($team->id, [$g->home_season_team_id, $g->away_season_team_id], true);
        $byGame = fn (Game $g): array => self::gameInfo($g, $tz) + self::effect($g, $rowOf($g)) + ['own' => $isOwn($g)];
        $matters = fn (array $x): bool => $x['swing'] !== null && $x['swing']['matters'];

        $windowIds = $window['games']->modelKeys();
        $rooting = $games->filter(fn (Game $g): bool => in_array($g->id, $windowIds, true))->map($byGame)
            ->sortBy(fn (array $x): array => $matters($x) ? [0, -abs($x['swing']['value'])] : [1, 0]);

        $schedule = $games->filter($isOwn)->map(function (Game $g) use ($team, $rowOf, $tz): array {
            $home = $g->home_season_team_id === $team->id;
            $c = $rowOf($g);
            $swing = self::swing($c);

            return self::gameInfo($g, $tz) + [
                'opponent' => self::team($home ? $g->awayTeam->team : $g->homeTeam->team),
                'at_home' => $home,
                'p_win' => $g->p_home === null ? null : ($home ? $g->p_home : 1 - $g->p_home),
                'win' => self::odds($c, $home ? 'home' : 'away'),
                'lose' => self::odds($c, $home ? 'away' : 'home'),
                // The swing from the team's side: what winning is worth over losing.
                'swing' => $swing === null ? null : ['value' => $home ? $swing['value'] : -$swing['value']] + $swing,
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

    /** A team's counts for a game: its row, or none reached (the engine leaves such teams out) over the game's sims. */
    private static function row(?GameConditional $c, GameConditional $sims): GameConditional
    {
        if ($c !== null) {
            return $c;
        }
        $row = ['sims_home' => $sims->sims_home, 'sims_away' => $sims->sims_away, 'sims_tie' => $sims->sims_tie];
        foreach (GameConditional::TARGETS as $target) {
            $row += ["{$target}_home" => 0, "{$target}_away" => 0, "{$target}_tie" => 0];
        }

        return new GameConditional($row);
    }

    /**
     * A team's odds if the game has `$result`, or null with too few sims to say.
     *
     * @return array{playoffs: float, division: float, top_seed: float}|null
     */
    private static function odds(GameConditional $c, string $result): ?array
    {
        $sims = $c->{"sims_{$result}"};
        if ($sims < self::MIN_SIMS) {
            return null;
        }
        $odds = [];
        foreach (GameConditional::TARGETS as $target) {
            $odds[$target] = fdiv($c->{"{$target}_{$result}"}, $sims);
        }

        return $odds;
    }

    /**
     * How much the game moves the team's odds (if the home team wins minus if the away team wins), for the target it
     * moves most beyond the noise, or, when it moves none beyond it, the target it moves most. Null when either result
     * has too few sims to say.
     *
     * @return array{target: string, value: float, se: float, matters: bool}|null
     */
    private static function swing(GameConditional $c): ?array
    {
        $simsHome = $c->sims_home;
        $simsAway = $c->sims_away;
        if ($simsHome < self::MIN_SIMS || $simsAway < self::MIN_SIMS) {
            return null;
        }
        $swings = [];
        foreach (GameConditional::TARGETS as $target) {
            $home = fdiv($c->{"{$target}_home"}, $simsHome);
            $away = fdiv($c->{"{$target}_away"}, $simsAway);
            $value = $home - $away;
            $se = sqrt($home * (1 - $home) / $simsHome + $away * (1 - $away) / $simsAway);
            $swings[] = ['target' => $target, 'value' => $value, 'se' => $se, 'matters' => abs($value) >= self::MIN_SWING && abs($value) > 2 * $se];
        }
        usort($swings, fn (array $a, array $b): int => [$b['matters'], abs($b['value'])] <=> [$a['matters'], abs($a['value'])]);

        return $swings[0];
    }

    /**
     * What a game means for one team: its odds under each side winning, the swing, and whom to root for.
     *
     * @return array{if_home: array<string, float>|null, if_away: array<string, float>|null, swing: array<string, mixed>|null, root_for: array<string, string>|null}
     */
    private static function effect(Game $g, GameConditional $c): array
    {
        $swing = self::swing($c);

        return [
            'if_home' => self::odds($c, 'home'),
            'if_away' => self::odds($c, 'away'),
            'swing' => $swing,
            'root_for' => $swing === null ? null : self::rootFor($g, $swing),
        ];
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
