<?php

namespace App\Services\Site;

use App\Models\ClinchStatus;
use App\Models\ClinchWeekOdds;
use App\Models\Game;
use App\Models\Season;
use App\Models\SeasonTeam;
use App\Models\Snapshot;
use App\Models\Team;
use App\Services\Snapshots\InputBuilder;
use Closure;
use Illuminate\Database\Eloquent\Collection;

/**
 * When each team clinches (features/14 §9, D89), as the pages show it: per target, the chance the team first has it
 * after each week's games, from the latest run on the current snapshot's games and engine. The run starts after the odds
 * are out and takes minutes, so it can be a snapshot behind; one on other games (a result, a game moved or canceled) or
 * from another engine isn't shown. Chances come from whole counts over the run's sims, so both pages round alike.
 */
class ClinchWeeks
{
    public function __construct(private readonly GameOdds $gameOdds, private readonly LeagueOdds $odds) {}

    /**
     * One team's chances, week by week, of each target it can still have (and of elimination), with the chance it has
     * it by then. Settled targets are left out: by the run before any game, or by the clinch statuses pages show.
     * `unseen`: those still open that no sim had it reach; `unknown`: those the run couldn't settle in time, so
     * not counted; `already`: settled before any game by its own search, though the statuses shown don't have it yet;
     * `late`: some searches ran out, so some claims may come a week or more late; `statuses`: whether
     * the clinch statuses were in, without which an unseen target may be one already ruled out. Null until a run on
     * the current games is in.
     *
     * @return array{as_of: string|null, sims: int, targets: list<array{target: string, total: float, weeks: list<array{week: int, p: float, by: float}>}>, unseen: list<string>, unknown: list<string>, already: list<string>, late: bool, statuses: bool}|null
     */
    public function forTeam(Season $season, Snapshot $current, SeasonTeam $team): ?array
    {
        $clinch = $this->odds->clinchSnapshot($season, $current);
        // As pages show them: a claim that rests on the solver settles nothing until a search has proved it.
        /** @var array<string, string> $statuses */
        $statuses = $clinch === null ? [] : ClinchStatus::where('snapshot_id', $clinch->id)->where('season_team_id', $team->id)->get()
            ->mapWithKeys(fn (ClinchStatus $c): array => [$c->target => $c->shownStatus()])->all();

        return $this->fromRun($current, fn (Snapshot $source): Collection => ClinchWeekOdds::where('snapshot_id', $source->id)->where('season_team_id', $team->id)->get(),
            function (Snapshot $source, Collection $rows) use ($season, $current, $team, $statuses): array {
                $run = $source->diagnostics['clinch_weeks'];
                $id = InputBuilder::engineTeamId($season->league->code, $team->team->abbreviation);
                $decided = $run['decided'][$id] ?? [];
                $unknown = array_values(array_filter($run['undecided'][$id] ?? [], fn (string $t): bool => self::open($t, $decided, $statuses)));
                // Settled by the run's own search before any game, though the statuses pages show don't have it yet
                // (a claim of the standings engine still waiting on its proof, or statuses not in): said, not just left out.
                $already = array_values(array_filter($decided, fn (string $t): bool => $t === 'eliminated'
                    ? ($statuses['playoffs'] ?? null) !== 'eliminated'
                    : ($statuses[$t] ?? null) !== 'clinched'));
                $byTarget = $rows->groupBy('target');
                $targets = [];
                $unseen = [];
                foreach (ClinchWeekOdds::TARGETS as $target) {
                    if (! self::open($target, $decided, $statuses) || in_array($target, $unknown, true)) {
                        continue;
                    }
                    if (! $byTarget->has($target)) {
                        $unseen[] = $target;

                        continue;
                    }
                    $byWeek = $byTarget[$target]->keyBy('week');
                    $sims = 0;
                    $weeks = [];
                    foreach ($run['weeks'] as $week) {
                        $count = $byWeek[$week]->sims ?? 0;
                        $sims += $count;
                        $weeks[] = ['week' => (int) $week, 'p' => fdiv($count, $run['sims']), 'by' => fdiv($sims, $run['sims'])];
                    }
                    $targets[] = ['target' => $target, 'total' => fdiv($sims, $run['sims']), 'weeks' => $weeks];
                }

                return [
                    'as_of' => $this->asOf($season, $source, $current), 'sims' => (int) $run['sims'], 'targets' => $targets,
                    'unseen' => $unseen, 'unknown' => $unknown, 'already' => $already, 'late' => self::late($run), 'statuses' => $statuses !== [],
                ];
            });
    }

    /**
     * Who can clinch this week (the scenarios' week, with the earlier week's last games when they're carried): per
     * target, the teams with a chance of first having it after this week's games, most likely first. Null until a run
     * on the current games is in, once no game is left, or while this week's games as pages list them aren't the run's
     * (a game moved before the next publish). `incomplete`: some teams' claims couldn't be settled before
     * any game, so they aren't counted; `late`: as for a team.
     *
     * @return array{week: int, as_of: string|null, sims: int, targets: array<string, list<array{name: string, abbreviation: string, slug: string, p: float}>>, incomplete: bool, late: bool}|null
     */
    public function thisWeek(Season $season, Snapshot $current): ?array
    {
        $games = $this->gameOdds->thisWeek($current);
        $week = $games->map(fn (Game $g): ?int => $g->week)->filter()->max();
        if ($week === null) {
            return null;
        }
        $listed = $games->map(fn (Game $g): string => "sc-{$g->sc_game_id}")->sort()->values()->all();

        return $this->fromRun($current, fn (Snapshot $source): Collection => ClinchWeekOdds::where('snapshot_id', $source->id)->where('week', '<=', $week)->with('seasonTeam.team')->get(),
            function (Snapshot $source, Collection $rows) use ($season, $current, $week, $listed): ?array {
                $run = $source->diagnostics['clinch_weeks'];
                if (($run['window_games'] ?? null) !== $listed) {
                    return null;
                }
                $sims = (int) $run['sims'];
                $targets = [];
                foreach (ClinchWeekOdds::TARGETS as $target) {
                    $targets[$target] = array_values($rows->where('target', $target)
                        ->groupBy('season_team_id')
                        ->map(fn ($teamRows): array => self::team($teamRows->first()->seasonTeam->team) + ['p' => fdiv((int) $teamRows->sum('sims'), $sims)])
                        ->sortByDesc('p')
                        ->all());
                }

                return [
                    'week' => (int) $week, 'as_of' => $this->asOf($season, $source, $current), 'sims' => $sims, 'targets' => $targets,
                    'incomplete' => ($run['undecided'] ?? []) !== [], 'late' => self::late($run),
                ];
            });
    }

    /**
     * Reads the run pages use for the current snapshot with `$read`, then shapes it with `$shape`. A run pruned between
     * finding it and reading its rows (a newer one landed) reads as having none, so it's found again once.
     *
     * @template T
     *
     * @param  Closure(Snapshot): Collection<int, ClinchWeekOdds>  $read
     * @param  Closure(Snapshot, Collection<int, ClinchWeekOdds>): T  $shape
     * @return T|null
     */
    private function fromRun(Snapshot $current, Closure $read, Closure $shape): mixed
    {
        for ($attempt = 0; $attempt < 2; $attempt++) {
            $source = $this->source($current);
            if ($source === null) {
                return null;
            }
            $rows = $read($source);
            if ($rows->isNotEmpty() || ClinchWeekOdds::where('snapshot_id', $source->id)->exists()) {
                return $shape($source, $rows);
            }
        }

        return null;
    }

    /**
     * The latest run on the current snapshot's games (results, schedule and weeks: the scenarios' hash) and engine, if
     * any; odds alone may have moved since.
     */
    private function source(Snapshot $current): ?Snapshot
    {
        if ($current->scenarios_sha256 === null || $current->engine_build === null) {
            return null;
        }

        return Snapshot::where('season_id', $current->season_id)
            ->where('scenarios_sha256', $current->scenarios_sha256)
            ->where('engine_build', $current->engine_build)
            ->whereIn('id', ClinchWeekOdds::select('snapshot_id'))
            ->orderByDesc('as_of')
            ->orderByDesc('id')
            ->first();
    }

    /**
     * Whether a target can still come, given those the run settled before any game (`eliminated`: from the playoffs)
     * and the team's clinch statuses (clinched, eliminated or alive per target): not one already had or ruled out,
     * nothing once out of the playoffs, and no elimination once a playoff spot is clinched.
     *
     * @param  list<string>  $decided
     * @param  array<string, string>  $statuses
     */
    private static function open(string $target, array $decided, array $statuses): bool
    {
        $out = in_array('eliminated', $decided, true) || ($statuses['playoffs'] ?? null) === 'eliminated';
        $inPlayoffs = in_array('playoffs', $decided, true) || ($statuses['playoffs'] ?? null) === 'clinched';

        return ! $out && ! in_array($target, $decided, true) && match ($target) {
            'eliminated' => ! $inPlayoffs,
            default => ! in_array($statuses[$target] ?? null, ['clinched', 'eliminated'], true),
        };
    }

    /**
     * Whether some of the run's searches ran out or were left unverified, so some claims may come later than proved.
     *
     * @param  array<string, mixed>  $run
     */
    private static function late(array $run): bool
    {
        return ($run['timed_out'] ?? 0) + ($run['unverified'] ?? 0) > 0;
    }

    /** When the run's snapshot was, if it isn't the current one. */
    private function asOf(Season $season, Snapshot $source, Snapshot $current): ?string
    {
        return $source->id === $current->id ? null : LeagueOdds::formatAsOf($source->as_of, $season->league->timezone);
    }

    /**
     * @return array{name: string, abbreviation: string, slug: string}
     */
    private static function team(Team $team): array
    {
        return ['name' => $team->name, 'abbreviation' => $team->abbreviation, 'slug' => $team->slug];
    }
}
