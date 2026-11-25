<?php

namespace App\Services\Snapshots;

use Illuminate\Support\Facades\Process;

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
     * This week's clinching and elimination scenarios (features/14 §5). The input carries the clinch statuses for
     * the same results (`clinch_statuses`), so settled targets are skipped.
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function scenarios(array $input): array
    {
        return $this->run('scenarios', [config()->string('snapshots.engine.standings'), 'scenarios'], $input);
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
            $error = json_decode($result->errorOutput(), true);
            $message = is_array($error) && is_string($error['message'] ?? null) ? $error['message'] : trim($result->errorOutput());
            throw new SnapshotException("Engine {$tool} failed (exit {$result->exitCode()}): {$message}");
        }
        $output = json_decode($result->output(), true);
        if (! is_array($output)) {
            throw new SnapshotException("Engine {$tool} printed no JSON result");
        }

        return $output;
    }
}
