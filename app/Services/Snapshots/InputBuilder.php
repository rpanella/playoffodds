<?php

namespace App\Services\Snapshots;

use App\Models\Game;
use App\Models\Season;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Services\SportsCrunch\SportsCrunchClient;
use Carbon\CarbonImmutable;
use Closure;
use ErrorException;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Facades\Storage;

/**
 * Builds the engine's `sim-input/1` document (01 §2) for a season at `as_of` (02 §3 step 3): teams and
 * alignment and the schedule from the mirror, plus SportsCrunch's game probabilities and matchup odds
 * fetched at that same instant.
 */
class InputBuilder
{
    /** SportsCrunch statuses that mean a result, when the game started before `as_of`. */
    private const FINAL_STATUSES = ['final', 'forfeit'];

    public function __construct(private readonly SportsCrunchClient $client) {}

    /**
     * @return array<string, mixed>
     */
    public function build(Season $season, CarbonImmutable $asOf, string $seed, int $sims): array
    {
        $league = $season->league;
        $engine = config("leagues.{$league->code}.engine");
        if (! is_array($engine)) {
            throw new SnapshotException("No engine parameters for league {$league->code} in config/leagues.php");
        }

        $seasonTeams = $season->seasonTeams()->with('team')->get()
            ->sortBy(fn (SeasonTeam $st): string => $st->team->abbreviation)->values();
        $teamIds = [];
        $teamIdsBySc = [];
        $teams = [];
        foreach ($seasonTeams as $st) {
            $id = self::engineTeamId($league->code, $st->team->abbreviation);
            $teamIds[$st->id] = $id;
            $teamIdsBySc[$st->team->sc_team_id] = $id;
            $teams[] = ['id' => $id, 'name' => $st->team->name, 'conference' => $st->conference, 'division' => $st->division];
        }

        // Postseason games wait for postseason resume (M4); the engine simulates the bracket itself.
        $games = $season->games()->where('season_type', 'regular')->orderBy('start_at')->orderBy('sc_game_id')->get();
        $odds = [];
        foreach ($this->client->historicalOdds($season->sc_season_id, $asOf) as $row) {
            $odds[$row['id']] = $row;
        }
        $odds += $this->kickoffOdds($season, $games, $asOf, $odds);

        $rows = [];
        foreach ($games as $g) {
            $rows[] = $this->gameRow($g, $asOf, $teamIds, $odds);
        }
        $unplayedWeeks = array_column(array_filter($rows, fn (array $r): bool => $r['status'] === 'scheduled'), 'week');
        $currentWeek = $unplayedWeeks === [] ? (int) $games->max('week') + 1 : min($unplayedWeeks);

        return [
            'schema' => 'sim-input/1',
            'league' => $league->code,
            'season' => $season->year,
            'as_of' => SportsCrunchClient::instant($asOf),
            'current_week' => $currentWeek,
            'teams' => $teams,
            'games' => $rows,
            'matchups' => $this->matchups($season, $asOf, $teamIdsBySc, count($teams)),
            'postseason' => ['state' => 'not_started'],
            'params' => ['sims' => $sims, 'seed' => $seed, 'tie_rate' => $engine['tie_rate'], 'drift' => $engine['drift']],
        ];
    }

    /** The engine's team ID, e.g. "nfl-buf". */
    public static function engineTeamId(string $league, string $abbreviation): string
    {
        return $league.'-'.strtolower($abbreviation);
    }

    /**
     * Maps the engine's team IDs in an output back to the season's teams.
     *
     * @return Closure(string): int
     */
    public static function seasonTeamIdResolver(Season $season): Closure
    {
        $ids = [];
        foreach ($season->seasonTeams()->with('team')->get() as $st) {
            $ids[self::engineTeamId($season->league->code, $st->team->abbreviation)] = $st->id;
        }

        return fn (string $teamId): int => $ids[$teamId]
            ?? throw new SnapshotException("Engine output names team {$teamId}, which isn't in the season");
    }

    /**
     * A snapshot's stored input, or null if the file is gone or isn't the input it recorded (`input_sha256`).
     *
     * @return array<string, mixed>|null
     */
    public static function stored(Snapshot $snapshot): ?array
    {
        $disk = Storage::disk(config()->string('snapshots.disk'));
        if ($snapshot->input_path === null || ! $disk->exists($snapshot->input_path)) {
            return null;
        }
        try {
            $json = gzdecode((string) $disk->get($snapshot->input_path));
        } catch (ErrorException) {
            return null; // truncated or not gzip: the warning Laravel turns into an exception
        }
        if ($json === false || hash('sha256', $json) !== $snapshot->input_sha256) {
            return null;
        }
        $input = json_decode($json, true);

        return is_array($input) ? $input : null;
    }

    /**
     * Whether `$later` only adds results to `$earlier`: the same league, alignment and games, every earlier result
     * unchanged and every newly decided game played, not canceled. Then everything clinched or eliminated in
     * `$earlier` still is (a clinch holds for every way the open games end, and `$later` is one of them). A corrected
     * score, a schedule change or a cancellation breaks that, so the earlier claims prove nothing.
     *
     * @param  array<string, mixed>  $earlier
     * @param  array<string, mixed>  $later
     */
    public static function extendsResults(array $earlier, array $later): bool
    {
        $teams = function (array $input): array {
            $alignment = [];
            foreach ($input['teams'] as $t) {
                $alignment[$t['id']] = [$t['conference'], $t['division']];
            }
            ksort($alignment);

            return $alignment;
        };
        if ($earlier['league'] !== $later['league'] || $earlier['season'] !== $later['season'] || $teams($earlier) !== $teams($later)) {
            return false;
        }
        $laterGames = array_column($later['games'], null, 'id');
        if (count($laterGames) !== count($earlier['games'])) {
            return false;
        }
        foreach ($earlier['games'] as $g) {
            $l = $laterGames[$g['id']] ?? null;
            if ($l === null || [$l['home'], $l['away'], $l['season_type']] !== [$g['home'], $g['away'], $g['season_type']]) {
                return false;
            }
            $same = $l['status'] === $g['status'] && ($g['status'] !== 'final' || [$l['home_score'], $l['away_score']] === [$g['home_score'], $g['away_score']]);
            if (! $same && ! ($g['status'] === 'scheduled' && $l['status'] === 'final')) {
                return false;
            }
        }

        return true;
    }

    /**
     * The input without `as_of`, the seed and the probabilities: results, schedule, alignment, which
     * games have market lines, and parameters. SportsCrunch's projections drift a little with every
     * passing second, so probabilities are compared separately with a tolerance (`maxProbabilityChange`).
     *
     * @param  array<string, mixed>  $input
     */
    public static function contentHash(array $input): string
    {
        unset($input['as_of'], $input['params']['seed']);
        $input['games'] = array_map(function (array $g): array {
            unset($g['p_home']);

            return $g;
        }, $input['games']);
        $input['matchups'] = array_diff_key($input['matchups'], array_flip(['as_of', 'game_time', 'home', 'neutral']));

        return hash('sha256', self::json($input));
    }

    /**
     * The largest change in any game or matchup probability between two inputs with the same content
     * hash (so the same games are unplayed and the matrices list the teams in the same order).
     *
     * @param  array<string, mixed>  $a
     * @param  array<string, mixed>  $b
     */
    public static function maxProbabilityChange(array $a, array $b): float
    {
        $max = 0.0;
        $pa = array_column($a['games'], 'p_home', 'id');
        foreach (array_column($b['games'], 'p_home', 'id') as $id => $p) {
            $max = max($max, abs($p - ($pa[$id] ?? INF)));
        }
        foreach (['home', 'neutral'] as $grid) {
            foreach ($b['matchups'][$grid] as $i => $row) {
                foreach ($row as $j => $p) {
                    if ($p !== null) {
                        $max = max($max, abs($p - ($a['matchups'][$grid][$i][$j] ?? INF)));
                    }
                }
            }
        }

        return $max;
    }

    /**
     * Hash of the input's final games and scores. Compared with `mirrorResultsHash` to tell whether a
     * result has come in (or been corrected) since a snapshot.
     *
     * @param  array<string, mixed>  $input
     */
    public static function resultsHash(array $input): string
    {
        $finals = array_filter($input['games'], fn (array $g): bool => $g['status'] === 'final');

        return self::hashResults(array_map(fn (array $g): string => "{$g['id']}:{$g['home_score']}-{$g['away_score']}", $finals));
    }

    /**
     * Everything the standings tool reads (league, alignment, schedule and results, not `as_of`, dates or
     * probabilities) with the tool's build. Snapshots with equal hashes get the same standings and clinch
     * statuses, so a run whose odds moved but whose results didn't copies them (02 §3 step 6).
     *
     * @param  array<string, mixed>  $input
     */
    public static function standingsHash(array $input, string $standingsBuild): string
    {
        $games = array_map(
            fn (array $g): array => array_intersect_key($g, array_flip(['id', 'season_type', 'home', 'away', 'status', 'home_score', 'away_score'])),
            $input['games'],
        );
        usort($games, fn (array $a, array $b): int => strcmp($a['id'], $b['id']));

        return hash('sha256', self::json([
            'league' => $input['league'],
            'season' => $input['season'],
            'teams' => array_map(fn (array $t): array => array_intersect_key($t, array_flip(['id', 'conference', 'division'])), $input['teams']),
            'games' => $games,
            'build' => $standingsBuild,
        ]));
    }

    /**
     * The standings hash's inputs plus the week of every game still to play, with the standings tool's build: what
     * the clinching scenarios depend on (features/14 §5), since they're about the earliest week with a game to play.
     * Snapshots with equal hashes have the same scenarios, so a run copies them.
     *
     * @param  array<string, mixed>  $input
     */
    public static function scenariosHash(array $input, string $standingsBuild): string
    {
        $weeks = [];
        foreach ($input['games'] as $g) {
            if ($g['status'] === 'scheduled') {
                $weeks[$g['id']] = $g['week'] ?? null;
            }
        }
        ksort($weeks);

        return hash('sha256', self::standingsHash($input, $standingsBuild).self::json($weeks));
    }

    /**
     * The engine's team ID for each of the season's teams, by season team.
     *
     * @return array<int, string>
     */
    public static function engineTeamIds(Season $season): array
    {
        $ids = [];
        foreach ($season->seasonTeams()->with('team')->get() as $st) {
            $ids[$st->id] = self::engineTeamId($season->league->code, $st->team->abbreviation);
        }

        return $ids;
    }

    /** The same hash from the mirror, for the games an input built at `$asOf` would count as final. */
    public static function mirrorResultsHash(Season $season, CarbonImmutable $asOf): string
    {
        $finals = $season->games()
            ->where('season_type', 'regular')
            ->whereIn('status', self::FINAL_STATUSES)
            ->where('start_at', '<', $asOf)
            ->get(['sc_game_id', 'home_score', 'away_score']);

        return self::hashResults($finals->map(fn (Game $g): string => "sc-{$g->sc_game_id}:{$g->home_score}-{$g->away_score}")->all());
    }

    /** @param  array<string>  $results */
    private static function hashResults(array $results): string
    {
        sort($results);

        return hash('sha256', implode("\n", $results));
    }

    /** @param  array<string, mixed>  $input */
    public static function json(array $input): string
    {
        return json_encode($input, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES | JSON_PRESERVE_ZERO_FRACTION);
    }

    /**
     * Odds from just before kickoff for the games that started before `as_of` without a result by then: being
     * played, or waiting for SportsCrunch to mark them final. SportsCrunch's odds at an instant list only games
     * that start after it, so without these a run after one final failed while another game was still on.
     *
     * @param  Collection<int, Game>  $games
     * @param  array<int, array<mixed>>  $odds  the odds at `as_of`, by SportsCrunch game ID
     * @return array<int, array<mixed>>
     */
    private function kickoffOdds(Season $season, Collection $games, CarbonImmutable $asOf, array $odds): array
    {
        $started = $games->filter(fn (Game $g): bool => $g->status !== 'canceled'
            && ! self::isResult($g, $asOf)
            && $g->start_at->lte($asOf)
            && ! isset($odds[$g->sc_game_id]));

        $kickoffOdds = [];
        foreach ($started->groupBy(fn (Game $g): string => SportsCrunchClient::instant($g->start_at)) as $kickoff => $atKickoff) {
            $ids = $atKickoff->pluck('sc_game_id')->flip();
            $before = CarbonImmutable::parse($kickoff)->subSecond();
            foreach ($this->client->historicalOdds($season->sc_season_id, $before) as $row) {
                if ($ids->has($row['id'])) {
                    $kickoffOdds[$row['id']] = $row;
                }
            }
        }

        return $kickoffOdds;
    }

    /** Whether the engine counts the game as played at `as_of`: final (or forfeit) and started before then. */
    private static function isResult(Game $g, CarbonImmutable $asOf): bool
    {
        return in_array($g->status, self::FINAL_STATUSES, true) && $g->start_at->lt($asOf);
    }

    /**
     * A game as the engine sees it at `as_of`: final only if it has a result and started before then,
     * so a backfilled day simulates games that hadn't been played yet.
     *
     * @param  array<int, string>  $teamIds
     * @param  array<int, array<mixed>>  $odds
     * @return array<string, mixed>
     */
    private function gameRow(Game $g, CarbonImmutable $asOf, array $teamIds, array $odds): array
    {
        $row = [
            'id' => "sc-{$g->sc_game_id}",
            'week' => $g->week,
            'start' => SportsCrunchClient::instant($g->start_at),
            'season_type' => 'regular',
            'home' => $teamIds[$g->home_season_team_id],
            'away' => $teamIds[$g->away_season_team_id],
            'neutral' => $g->neutral,
        ];

        if ($g->status === 'canceled') {
            return $row + ['status' => 'canceled'];
        }
        if (self::isResult($g, $asOf)) {
            if ($g->home_score === null || $g->away_score === null) {
                throw new SnapshotException("Game {$g->sc_game_id} is {$g->status} but has no score");
            }

            return $row + ['status' => 'final', 'home_score' => $g->home_score, 'away_score' => $g->away_score];
        }

        $o = $odds[$g->sc_game_id] ?? throw new SnapshotException(
            "SportsCrunch has no odds for game {$g->sc_game_id} at ".SportsCrunchClient::instant($asOf),
        );

        return $row + [
            'status' => 'scheduled',
            'p_home' => (float) $o['home_win_probability'],
            'p_source' => $o['is_projected'] ? 'projected' : 'market',
        ];
    }

    /**
     * SportsCrunch's matchup matrix with its rows labeled by engine team IDs (03 §4).
     *
     * @param  array<int, string>  $teamIdsBySc
     * @return array<string, mixed>
     */
    private function matchups(Season $season, CarbonImmutable $asOf, array $teamIdsBySc, int $teamCount): array
    {
        $m = $this->client->matchupOdds($season->sc_season_id, $asOf);
        $teams = [];
        foreach ($m['teams'] ?? [] as $t) {
            $teams[] = $teamIdsBySc[$t['id']] ?? throw new SnapshotException("Matchup odds list team {$t['id']}, which isn't in the season");
        }
        if (count($teams) !== $teamCount) {
            throw new SnapshotException('Matchup odds cover '.count($teams)." teams; the season has {$teamCount}");
        }

        return [
            'source' => 'sportscrunch',
            'as_of' => $m['as_of'],
            'game_time' => $m['game_time'],
            'model' => $m['model'],
            'teams' => $teams,
            'home' => $m['home'],
            'neutral' => $m['neutral'],
        ];
    }
}
