<?php

namespace App\Services\Snapshots;

use Closure;
use Illuminate\Support\Facades\Process;
use Illuminate\Support\Sleep;

/**
 * Runs the engine's bundled command-line tools (02 §3 step 6): JSON in on stdin, JSON out on stdout,
 * and on failure a JSON error on stderr (exit 2 for bad input, 1 otherwise).
 */
class EngineCli
{
    /**
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function simulate(array $input): array
    {
        return $this->run('simulate', [config()->string('snapshots.engine.simulate')], $input);
    }

    /**
     * Paired runs (features/13 §2): each of `$gameIds` forced both ways on the same `$sims` sims of the input.
     *
     * @param  array<string, mixed>  $input
     * @param  list<string>  $gameIds  engine game IDs, all still to play
     * @return array<string, mixed>
     */
    public function paired(array $input, array $gameIds, int $sims): array
    {
        return $this->run('simulate', [
            config()->string('snapshots.engine.simulate'),
            '--paired-games='.implode(',', $gameIds),
            "--paired-sims={$sims}",
        ], $input);
    }

    /**
     * When each team clinches (features/14 §9): the input's first `$sims` sims replayed, each team's claims searched week
     * by week, `$searchMs` per search, no sim started after `$totalMs`; at the lowest priority, so the site and the other
     * jobs come first.
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function clinchWeeks(array $input, int $sims, int $totalMs, int $searchMs): array
    {
        $command = [config()->string('snapshots.engine.node'), config()->string('snapshots.engine.simulate'),
            "--clinch-weeks={$sims}", "--clinch-weeks-ms={$totalMs}", "--clinch-search-ms={$searchMs}"];
        if (PHP_OS_FAMILY !== 'Windows') {
            $command = ['nice', '-n', '19', ...$command];
        }
        // It stops starting sims at `$totalMs`; the timeout allows for the sims under way and one that doesn't stop.
        $result = Process::timeout(intdiv($totalMs, 1000) + 120)->input(InputBuilder::json($input))->run($command);
        if ($result->failed()) {
            throw new SnapshotException("Engine clinch weeks failed (exit {$result->exitCode()}): {$this->errorMessage($result->errorOutput())}");
        }
        $output = json_decode($result->output(), true);
        if (! is_array($output)) {
            throw new SnapshotException('Engine clinch weeks printed no JSON result');
        }

        return $output;
    }

    /**
     * Standings and seeds if the season ended at the input's `as_of`.
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function standings(array $input): array
    {
        return $this->run('standings', [config()->string('snapshots.engine.standings'), 'standings'], $input);
    }

    /**
     * Clinched, eliminated or alive for every team and target at the input's as_of (features/14).
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function clinch(array $input): array
    {
        return $this->run('clinch', [config()->string('snapshots.engine.standings'), 'clinch'], $input);
    }

    /**
     * This week's clinching and elimination scenarios (features/14 §5), for `snapshots.scenarios.total_ms`. The input
     * carries the clinch statuses for the same results (`clinch_statuses`), so settled targets are skipped, and
     * optionally earlier runs to start from (`earlier_scenarios`, D86).
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function scenarios(array $input): array
    {
        $totalMs = (string) config()->integer('snapshots.scenarios.total_ms');

        return $this->run('scenarios', [config()->string('snapshots.engine.standings'), 'scenarios', '--total-ms', $totalMs], $input);
    }

    /**
     * The week's long scenarios run (D86): without caps, for up to `$totalMs`, at the lowest priority, with a heap of
     * `$memoryMb`. Its input and output go through files, since a run of hours reads and writes only at its start
     * and end, and the output comes back as JSON text with the engine's summary of it: decoded, a long run's lists
     * can take more memory than PHP has. Every `$checkSeconds` it asks `$stopIf`, and stops the run when that gives a
     * reason.
     *
     * @param  array<string, mixed>  $input
     * @param  Closure(): ?string  $stopIf
     * @return array{summary: array<string, mixed>, json: string}|string The output, or the reason the run was stopped.
     */
    public function scenariosLong(array $input, int $totalMs, int $memoryMb, int $checkSeconds, Closure $stopIf): array|string
    {
        $in = tempnam(sys_get_temp_dir(), 'podds-scenarios-');
        if ($in === false || file_put_contents($in, InputBuilder::json($input)) === false) {
            throw new SnapshotException('Could not write the input of the long scenarios run');
        }
        $out = "{$in}.out";
        $command = [config()->string('snapshots.engine.node'), "--max-old-space-size={$memoryMb}", config()->string('snapshots.engine.standings'),
            'scenarios', '--uncapped', '--total-ms', (string) $totalMs, '--in', $in, '--out', $out];
        if (PHP_OS_FAMILY !== 'Windows') {
            $command = ['nice', '-n', '19', ...$command]; // the site and the other jobs come first
        }
        try {
            // The run stops itself at `$totalMs`; the timeout is for one that doesn't.
            $process = Process::timeout(intdiv($totalMs, 1000) + 1800)->start($command);
            while ($process->running()) {
                Sleep::for($checkSeconds)->seconds();
                $reason = $stopIf();
                if ($reason !== null) {
                    $process->stop();

                    return $reason;
                }
                $process->ensureNotTimedOut();
            }
            $result = $process->wait();
            if ($result->failed()) {
                throw new SnapshotException("Engine scenarios (long) failed (exit {$result->exitCode()}): {$this->errorMessage($result->errorOutput())}");
            }
            $summary = json_decode($result->output(), true);
            $json = is_file($out) ? file_get_contents($out) : false;
            if (! is_array($summary) || $json === false || $json === '') {
                throw new SnapshotException('Engine scenarios (long) wrote no JSON result');
            }

            return ['summary' => $summary, 'json' => $json];
        } finally {
            @unlink($in);
            @unlink($out);
        }
    }

    /**
     * Eliminations the integer program proved, searched again without it (D73): per claim `confirmed`,
     * `contradicted` (a completion gets the team in) or `undecided`.
     *
     * @param  array<string, mixed>  $input  The stored input, with `claims` and optional time limits.
     * @return array<string, mixed>
     */
    public function reprove(array $input): array
    {
        return $this->run('reprove', [config()->string('snapshots.engine.standings'), 'reprove'], $input);
    }

    /** A hash of both bundles, so any change to the engine or the standings package changes it. */
    public function build(): string
    {
        return hash('sha256', $this->toolHash('simulate').$this->toolHash('standings'));
    }

    /** A hash of the standings bundle alone: what standings and clinch statuses depend on. */
    public function standingsBuild(): string
    {
        return $this->toolHash('standings');
    }

    private function toolHash(string $tool): string
    {
        $path = config()->string("snapshots.engine.{$tool}");
        if (! is_file($path)) {
            throw new SnapshotException("The engine's {$tool} tool isn't built ({$path}); run npm run build:cli");
        }

        return (string) hash_file('sha256', $path);
    }

    /**
     * @param  list<string>  $args
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    private function run(string $tool, array $args, array $input): array
    {
        $result = Process::timeout(config()->integer('snapshots.engine.timeout'))
            ->input(InputBuilder::json($input))
            ->run([config()->string('snapshots.engine.node'), ...$args]);

        if ($result->failed()) {
            throw new SnapshotException("Engine {$tool} failed (exit {$result->exitCode()}): {$this->errorMessage($result->errorOutput())}");
        }
        $output = json_decode($result->output(), true);
        if (! is_array($output)) {
            throw new SnapshotException("Engine {$tool} printed no JSON result");
        }

        return $output;
    }

    /** The CLI's JSON error message, or its stderr as it is. */
    private function errorMessage(string $stderr): string
    {
        $error = json_decode($stderr, true);

        return is_array($error) && is_string($error['message'] ?? null) ? $error['message'] : trim($stderr);
    }
}
