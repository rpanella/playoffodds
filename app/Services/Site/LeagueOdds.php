<?php

namespace App\Services\Site;

use App\Models\ClinchContradiction;
use App\Models\ClinchScenario;
use App\Models\ClinchStatus;
use App\Models\CurrentSnapshot;
use App\Models\Game;
use App\Models\League;
use App\Models\Season;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Models\SnapshotStanding;
use App\Models\TeamOdds;
use App\Services\Snapshots\GameWatch;
use Carbon\CarbonImmutable;
use Carbon\CarbonInterface;
use Illuminate\Support\Collection;

/**
 * What the pages show for a league: the current snapshot's odds, standings and clinch statuses, daily history
 * points and movement (features/10, features/11). Reads only local tables (D40).
 */
class LeagueOdds
{
    /** No published run for this long (during a season) shows the stale banner. */
    private const STALE_HOURS = 26;

    /** Results in the mirror that the current run hasn't counted, this long after kickoff, also show it. */
    private const STALE_AFTER_KICKOFF_HOURS = 7;

    /** A condition's result, as words after the team's abbreviation. */
    private const RESULT_WORDS = [
        'win' => 'win',
        'loss' => 'loss',
        'tie' => 'tie',
        'win_or_tie' => 'win or tie',
        'loss_or_tie' => 'loss or tie',
        'win_or_loss' => 'win or loss (not a tie)',
    ];

    public function __construct(private readonly GameWatch $watch) {}

    /** The league's latest active season, or its latest season. */
    public function season(League $league): ?Season
    {
        return $league->seasons()->orderByRaw("status = 'active' desc")->orderByDesc('year')->first();
    }

    public function current(Season $season): ?Snapshot
    {
        return CurrentSnapshot::with('snapshot')->find($season->id)?->snapshot;
    }

    /**
     * The snapshot whose clinch statuses the pages show: this one once they're written, otherwise (while the clinch
     * job runs, or if it failed) the earlier one the run found it only adds results to (`clinch_fallback_id`). Its
     * clinched and eliminated claims still hold, so at worst a new claim shows up a few minutes late. After a
     * corrected score or a schedule change there's none, and pages show no claims until the search finishes.
     */
    public function clinchSnapshot(Season $season, Snapshot $snapshot): ?Snapshot
    {
        if ($snapshot->clinch_status === Snapshot::CLINCH_DONE) {
            return $snapshot;
        }
        if ($snapshot->clinch_fallback_id === null) {
            return null;
        }

        return Snapshot::where('season_id', $season->id)
            ->where('clinch_status', Snapshot::CLINCH_DONE)
            ->find($snapshot->clinch_fallback_id);
    }

    /**
     * One row per team in the current snapshot: alignment, odds, standing, clinch statuses and movement.
     *
     * @return list<array<string, mixed>>
     */
    public function rows(Season $season, Snapshot $snapshot): array
    {
        $teams = $season->seasonTeams()->with('team')->get()->keyBy('id');
        $odds = TeamOdds::where('snapshot_id', $snapshot->id)->get()->keyBy('season_team_id');
        $standings = SnapshotStanding::where('snapshot_id', $snapshot->id)->get()->keyBy('season_team_id');
        $clinchSnapshot = $this->clinchSnapshot($season, $snapshot);
        $clinch = ClinchStatus::where('snapshot_id', $clinchSnapshot?->id)->get()->groupBy('season_team_id');
        // From a snapshot with other results, "controls its own destiny" may no longer hold (a loss since), so it's left out.
        $sameResults = $clinchSnapshot !== null && ($clinchSnapshot->id === $snapshot->id
            || ($snapshot->standings_sha256 !== null && $clinchSnapshot->standings_sha256 === $snapshot->standings_sha256));
        $before = $this->pointsBefore($season, $snapshot);

        return array_values($teams->map(function (SeasonTeam $st) use ($odds, $standings, $clinch, $sameResults, $before): array {
            $o = $odds[$st->id];
            $s = $standings[$st->id];
            $statuses = collect($clinch[$st->id] ?? [])->keyBy('target');

            return [
                'id' => $st->id,
                'slug' => $st->team->slug,
                'name' => $st->team->name,
                'short_name' => $st->team->short_name,
                'abbreviation' => $st->team->abbreviation,
                'conference' => $st->conference,
                'division' => $st->division,
                'record' => ['w' => $s->wins, 'l' => $s->losses, 't' => $s->ties],
                'seed_now' => $s->seed,
                'division_rank' => $s->division_rank,
                // The rest of the standings, if the season ended now.
                'standing' => [
                    'win_pct' => (float) $s->win_pct,
                    'conference_rank' => $s->conference_rank,
                    'division_record' => $s->extras['division_record'] ?? null,
                    'conference_record' => $s->extras['conference_record'] ?? null,
                    'points_for' => $s->extras['points_for'] ?? null,
                    'points_against' => $s->extras['points_against'] ?? null,
                ],
                'wins' => ['mean' => $o->wins_mean, 'p10' => $o->wins_p10, 'p90' => $o->wins_p90],
                'p_playoffs' => $o->p_playoffs,
                'p_division' => $o->p_division,
                'p_top_seed' => $o->p_top_seed,
                'p_super_bowl' => $o->p_round['super_bowl'] ?? null,
                'p_champion' => $o->p_champion,
                'change_1d' => isset($before['1d'][$st->id]) ? $o->p_playoffs - $before['1d'][$st->id] : null,
                'change_7d' => isset($before['7d'][$st->id]) ? $o->p_playoffs - $before['7d'][$st->id] : null,
                // As they count now: a claim that rests on the solver is pending until a search has proved it.
                'clinch' => $statuses->map(fn (ClinchStatus $c): array => [
                    'status' => $c->shownStatus(),
                    'controls_destiny' => $sameResults ? $c->shownControlsDestiny() : null,
                ])->all(),
                'odds' => $o,
            ];
        })->sortBy([['conference', 'asc'], ['division', 'asc'], ['division_rank', 'asc']])->all());
    }

    /**
     * This week's clinching scenarios (features/14 §5): for each team (or just `$team`), every target it can clinch
     * or be eliminated from with this week's results, and every way; plus the lists the search couldn't finish,
     * found ways or not. Only the current snapshot's own: unlike a clinch, a scenario list from before a result came
     * in is out of date. Null while its job runs or if it failed. `carried` names the week before's last games
     * still to play when they're part of this week's scenarios (from Sunday evening on).
     *
     * A way that rests on the solver is pending until a search has proved it: a list shows the ways that are proved,
     * and counts as complete only once all of them are (`ClinchScenario::shownAlternatives`). A list for a target
     * the team has clinched or is out of, as its statuses count now, is left out: it was computed while that was
     * still pending.
     *
     * A list that a completion on record stands against shows none of its ways and isn't complete: a search found
     * results that break a claim of that list, which is a fault of the engine. The snapshot's own record of such
     * completions (`ClinchContradiction`) counts as well as the list's, since the list may have been computed again.
     *
     * @return array{week: int|null, carried: list<array{week: int|null, game: string}>, ways: int, lists: list<array<string, mixed>>}|null
     */
    public function scenarios(Season $season, Snapshot $snapshot, ?SeasonTeam $team = null): ?array
    {
        if ($snapshot->scenarios_status !== Snapshot::SCENARIOS_DONE) {
            return null;
        }
        $teams = $season->seasonTeams()->with('team')->get()->keyBy('id');
        $settled = ClinchStatus::where('snapshot_id', $snapshot->id)
            ->when($team !== null, fn ($q) => $q->where('season_team_id', $team?->id))
            ->get()
            ->filter(fn (ClinchStatus $c): bool => $c->shownStatus() !== ClinchStatus::ALIVE)
            ->map(fn (ClinchStatus $c): string => "{$c->season_team_id}:{$c->target}");
        // The lists before the completions on record: one found and the list computed again in between is then seen.
        $rows = ClinchScenario::where('snapshot_id', $snapshot->id)
            ->when($team !== null, fn ($q) => $q->where('season_team_id', $team?->id))
            ->get();
        $against = ClinchContradiction::where('snapshot_id', $snapshot->id)->whereIn('question', ['clinched', 'eliminated'])
            ->when($team !== null, fn ($q) => $q->where('season_team_id', $team?->id))
            ->get()
            ->map(fn (ClinchContradiction $c): string => "{$c->season_team_id}:{$c->target}:".($c->question === 'clinched' ? ClinchScenario::CLINCH : ClinchScenario::ELIMINATE));
        $disproved = fn (ClinchScenario $sc): bool => $sc->disproved() || $against->contains("{$sc->season_team_id}:{$sc->target}:{$sc->outcome}");
        $ways = fn (ClinchScenario $sc): array => $disproved($sc) ? [] : $sc->shownAlternatives();
        $rows = $rows
            ->reject(fn (ClinchScenario $sc): bool => $settled->contains("{$sc->season_team_id}:{$sc->target}"))
            // An empty complete list: it can't happen this week, which pages leave unsaid.
            ->filter(fn (ClinchScenario $sc): bool => $ways($sc) !== [] || $disproved($sc) || ! $sc->shownComplete());
        $gameIds = $rows->flatMap(fn (ClinchScenario $sc): array => array_column(array_merge(...$ways($sc)), 'game_id'))->unique()->values();
        $games = Game::whereIn('id', $gameIds)->get()->keyBy('id');
        $targets = ['playoffs' => 0, 'division' => 1, 'top_seed' => 2];
        $carriedIds = $snapshot->diagnostics['scenarios']['carried'] ?? [];
        $carriedIds = is_array($carriedIds) ? $carriedIds : [];

        $lists = $rows
            ->sortBy([
                fn (ClinchScenario $a, ClinchScenario $b): int => [$teams[$a->season_team_id]->conference, $teams[$a->season_team_id]->division, $teams[$a->season_team_id]->team->name]
                    <=> [$teams[$b->season_team_id]->conference, $teams[$b->season_team_id]->division, $teams[$b->season_team_id]->team->name],
                fn (ClinchScenario $a, ClinchScenario $b): int => [$a->outcome !== ClinchScenario::CLINCH, $targets[$a->target] ?? 9] <=> [$b->outcome !== ClinchScenario::CLINCH, $targets[$b->target] ?? 9],
            ])
            ->map(function (ClinchScenario $sc) use ($teams, $games, $carriedIds, $disproved, $ways): array {
                $st = $teams[$sc->season_team_id];

                return [
                    'team' => ['name' => $st->team->name, 'short_name' => $st->team->short_name, 'abbreviation' => $st->team->abbreviation, 'slug' => $st->team->slug, 'conference' => $st->conference],
                    'target' => $sc->target,
                    'outcome' => $sc->outcome,
                    'heading' => self::scenarioHeading($sc->outcome, $sc->target, $st->division),
                    'can' => self::scenarioHeading($sc->outcome, $sc->target, $st->division, after: 'can'),
                    'complete' => ! $disproved($sc) && $sc->shownComplete(),
                    // The ways the list has beside the ones here: a list keeps as many as a page shows.
                    'more' => $disproved($sc) ? 0 : $sc->moreWays(),
                    // A carried game is flagged: its teams also play this week, so "ATL win" alone could be either.
                    'alternatives' => array_map(fn (array $alternative): array => array_map(fn (array $c): array => [
                        'text' => $teams[$c['season_team_id']]->team->abbreviation.' '.self::RESULT_WORDS[$c['result']],
                        'game' => self::gameLabel($games[$c['game_id']], $teams),
                        'carried' => in_array($c['game_id'], $carriedIds, true),
                    ], $alternative), $ways($sc)),
                ];
            })->values()->all();

        $week = $snapshot->diagnostics['scenarios']['week'] ?? null;
        $carried = Game::whereIn('id', $carriedIds)->orderBy('start_at')->orderBy('sc_game_id')->get()
            ->map(fn (Game $game): array => ['week' => $game->week, 'game' => self::gameLabel($game, $teams)])
            ->all();

        return [
            'week' => is_int($week) ? $week : null,
            'carried' => array_values($carried),
            // How many ways a list shows at most; it counts the rest (`more`).
            'ways' => max(1, config()->integer('snapshots.scenarios.ways')),
            'lists' => array_values($lists),
        ];
    }

    /**
     * What the team does in the list, after its name ("clinch a playoff spot", "are eliminated from the AFC East
     * race") or after "can" ("be eliminated from the AFC East race").
     */
    private static function scenarioHeading(string $outcome, string $target, string $division, string $after = 'name'): string
    {
        $what = match ($target) {
            'playoffs' => ['a playoff spot', 'playoff contention'],
            'division' => ["the {$division}", "the {$division} race"],
            'top_seed' => ['the No. 1 seed', 'the race for the No. 1 seed'],
            default => [$target, $target],
        };

        if ($outcome === ClinchScenario::CLINCH) {
            return "clinch {$what[0]}";
        }

        return ($after === 'can' ? 'be' : 'are')." eliminated from {$what[1]}";
    }

    /** @param  Collection<int, SeasonTeam>  $teams */
    private static function gameLabel(?Game $game, Collection $teams): string
    {
        if ($game === null) {
            return '';
        }

        return $teams[$game->away_season_team_id]->team->abbreviation.' at '.$teams[$game->home_season_team_id]->team->abbreviation;
    }

    /**
     * The last published snapshot of each league-local day (features/11 §1), oldest first.
     *
     * @return Collection<int, Snapshot>
     */
    public function dailySnapshots(Season $season): Collection
    {
        $tz = $season->league->timezone;

        return Snapshot::where('season_id', $season->id)
            ->where('status', Snapshot::STATUS_PUBLISHED)
            ->whereNull('superseded_by_id')
            ->orderBy('as_of')
            ->get(['id', 'as_of', 'origin'])
            ->groupBy(fn (Snapshot $s): string => $s->as_of->setTimezone($tz)->toDateString())
            ->map(fn (Collection $day): Snapshot => $day->last())
            ->values();
    }

    /**
     * A team's history: one point per day with its playoff, division and Super Bowl odds.
     *
     * @return list<array<string, mixed>>
     */
    public function history(Season $season, SeasonTeam $team): array
    {
        $days = $this->dailySnapshots($season);
        $odds = TeamOdds::whereIn('snapshot_id', $days->pluck('id'))->where('season_team_id', $team->id)->get()->keyBy('snapshot_id');
        $tz = $season->league->timezone;

        return array_values($days->filter(fn (Snapshot $s): bool => $odds->has($s->id))->map(fn (Snapshot $s): array => [
            'date' => $s->as_of->setTimezone($tz)->toDateString(),
            'origin' => $s->origin,
            'p_playoffs' => $odds[$s->id]->p_playoffs,
            'p_division' => $odds[$s->id]->p_division,
            'p_champion' => $odds[$s->id]->p_champion,
        ])->all());
    }

    /**
     * A team's games: results so far and the remaining schedule with the current snapshot's win probability.
     *
     * @return array{results: list<array<string, mixed>>, remaining: list<array<string, mixed>>}
     */
    public function games(Season $season, SeasonTeam $team): array
    {
        $tz = $season->league->timezone;
        $games = Game::where('season_id', $season->id)
            ->where('season_type', 'regular')
            ->where(fn ($q) => $q->where('home_season_team_id', $team->id)->orWhere('away_season_team_id', $team->id))
            ->with('homeTeam.team', 'awayTeam.team')
            ->orderBy('start_at')
            ->get();

        $results = [];
        $remaining = [];
        foreach ($games as $g) {
            $home = $g->home_season_team_id === $team->id;
            $opponent = $home ? $g->awayTeam->team : $g->homeTeam->team;
            $base = [
                'week' => $g->week,
                'date' => $g->start_at->setTimezone($tz)->toDateString(),
                'home' => $home,
                'neutral' => $g->neutral,
                'opponent' => ['name' => $opponent->name, 'abbreviation' => $opponent->abbreviation, 'slug' => $opponent->slug],
            ];
            if (in_array($g->status, ['final', 'forfeit'], true) && $g->home_score !== null && $g->away_score !== null) {
                [$for, $against] = $home ? [$g->home_score, $g->away_score] : [$g->away_score, $g->home_score];
                $results[] = $base + ['result' => $for > $against ? 'W' : ($for < $against ? 'L' : 'T'), 'score' => "{$for}-{$against}"];
            } elseif ($g->status !== 'canceled') {
                $remaining[] = $base + [
                    'kickoff' => $g->status === 'scheduled-tbd' ? null : $g->start_at->setTimezone($tz)->format('D g:i A'),
                    'p_win' => $g->p_home === null ? null : ($home ? $g->p_home : 1 - $g->p_home),
                    'p_source' => $g->p_source,
                ];
            }
        }

        return ['results' => $results, 'remaining' => $remaining];
    }

    /** Stale when no run has published for a day, or a counted result is missing hours after its kickoff. */
    public function isStale(Season $season, Snapshot $snapshot, ?CarbonImmutable $now = null): bool
    {
        $now ??= CarbonImmutable::now();
        if ($season->status !== 'active') {
            return false;
        }
        if ($snapshot->as_of->lt($now->subHours(self::STALE_HOURS))) {
            return true;
        }
        $lastFinal = $season->games()->whereIn('status', ['final', 'forfeit'])->max('start_at');

        return $lastFinal !== null
            && CarbonImmutable::parse($lastFinal)->lt($now->subHours(self::STALE_AFTER_KICKOFF_HOURS))
            && $this->watch->resultsChanged($season, $now);
    }

    /** "Nov 20, 2026, 9:00 AM ET" in the league's time zone. */
    public static function formatAsOf(CarbonInterface $asOf, string $timezone): string
    {
        return $asOf->setTimezone($timezone)->format('M j, Y, g:i A').($timezone === 'America/New_York' ? ' ET' : ' '.$asOf->setTimezone($timezone)->format('T'));
    }

    /**
     * Playoff odds at the daily points 1 and 7 days before the snapshot's day, by season team.
     *
     * @return array{'1d': array<int, float>, '7d': array<int, float>}
     */
    private function pointsBefore(Season $season, Snapshot $snapshot): array
    {
        $tz = $season->league->timezone;
        $day = $snapshot->as_of->setTimezone($tz)->startOfDay();
        $days = $this->dailySnapshots($season);
        $at = fn (int $back): ?Snapshot => $days->last(fn (Snapshot $s): bool => $s->as_of->setTimezone($tz)->lt($day->subDays($back - 1)));
        $pick = function (?Snapshot $s): array {
            return $s === null ? [] : TeamOdds::where('snapshot_id', $s->id)->pluck('p_playoffs', 'season_team_id')->map(fn ($p): float => (float) $p)->all();
        };

        return ['1d' => $pick($at(1)), '7d' => $pick($at(7))];
    }
}
