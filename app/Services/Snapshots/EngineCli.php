<?php

namespace App\Services\Snapshots;

use Closure;
use Illuminate\Support\Facades\Process;
use Illuminate\Support\Sleep;

/**
 * Runs the engine's command-line tools (02 §3 step 6): JSON in on stdin, JSON out on stdout, and on failure a JSON
 * error on stderr (exit 2 for bad input, 1 otherwise). The simulation is a bundle run by Node; standings, clinch
 * statuses, scenarios and the re-proof are the native standings engine (crates/), whose solver runs in a helper
 * under Python (`snapshots.engine.python`).
 */
class EngineCli
{
    /** How long an identity read from the standings engine is taken to hold, in seconds. */
    private const IDENTITY_SECONDS = 600;

    /** @var array<string, array{identity: array<string, mixed>, until: int}> The standings engine's identity, by the hash of its binary. */
    private static array $identities = [];

    /**
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function simulate(array $input): array
    {
        return $this->run('simulate', [config()->string('snapshots.engine.node'), config()->string('snapshots.engine.simulate')], $input);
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
            config()->string('snapshots.engine.node'),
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
     * Clinched, eliminated or alive for every team and target at the input's as_of (features/14), within the
     * engine's `timeout`: a status that isn't settled by then comes back alive and marked.
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function clinch(array $input): array
    {
        // The engine stops itself a little before the wrapper would stop it, so that it writes what it has.
        $totalMs = (string) max(1000, (config()->integer('snapshots.engine.timeout') - 30) * 1000);

        return $this->run('clinch', [config()->string('snapshots.engine.standings'), 'clinch', '--workers', $this->workers(), '--total-ms', $totalMs], $input);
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

        return $this->run('scenarios', [config()->string('snapshots.engine.standings'), 'scenarios', '--workers', $this->workers(), '--total-ms', $totalMs], $input);
    }

    /**
     * The week's long scenarios run (D86): for up to `$totalMs`, at the lowest priority. Its input and output go
     * through files, since a run of hours reads and writes only at its start and end, and the output comes back as
     * JSON text with the engine's summary of it: decoded, a long run's lists can take more memory than PHP has.
     * Every `$checkSeconds` it asks `$stopIf`, and stops the run when that gives a reason; the engine's solver
     * helpers stop with it.
     *
     * @param  array<string, mixed>  $input
     * @param  Closure(): ?string  $stopIf
     * @return array{summary: array<string, mixed>, json: string}|string The output, or the reason the run was stopped.
     */
    public function scenariosLong(array $input, int $totalMs, int $checkSeconds, Closure $stopIf): array|string
    {
        $in = tempnam(sys_get_temp_dir(), 'podds-scenarios-');
        if ($in === false || file_put_contents($in, InputBuilder::json($input)) === false) {
            throw new SnapshotException('Could not write the input of the long scenarios run');
        }
        $out = "{$in}.out";
        $command = [config()->string('snapshots.engine.standings'), 'scenarios', '--workers', $this->workers(), '--total-ms', (string) $totalMs, '--in', $in, '--out', $out];
        if (PHP_OS_FAMILY !== 'Windows') {
            $command = ['nice', '-n', '19', ...$command]; // the site and the other jobs come first
        }
        try {
            // The run stops itself at `$totalMs`; the timeout is for one that doesn't.
            $process = Process::timeout(intdiv($totalMs, 1000) + 1800)->env($this->environment())->start($command);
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
     * Claims that rest on the solver, searched again without it (D73): per claim `confirmed`, `contradicted` (with
     * the completion that breaks it: every game still to play, with its result) or `undecided`, and whether the
     * claim had the time for its search (`searched`).
     *
     * @param  array<string, mixed>  $input  The stored input, with `claims` and optional time limits.
     * @return array<string, mixed>
     */
    public function reprove(array $input): array
    {
        return $this->run('reprove', [config()->string('snapshots.engine.standings'), 'reprove'], $input);
    }

    /**
     * Claims that search left undecided, searched once more at length: each for up to `$searchMs`, one after the
     * other, at the lowest priority, so the site and the other jobs come first. Answers as `reprove` does.
     *
     * @param  array<string, mixed>  $input  The stored input, with `claims`.
     * @return array<string, mixed>
     */
    public function reproveLong(array $input, int $searchMs): array
    {
        $claims = is_array($input['claims'] ?? null) ? count($input['claims']) : 0;
        // A minute past the searches: the engine takes a claim to have had its search only when the whole of it
        // fits before the run's end (`searched`), and it reads the input first.
        $totalMs = max(1, $claims) * $searchMs + 60000;
        $command = [config()->string('snapshots.engine.standings'), 'reprove'];
        if (PHP_OS_FAMILY !== 'Windows') {
            $command = ['nice', '-n', '19', ...$command];
        }

        // The run stops itself at `$totalMs`; the timeout is for one that doesn't.
        return $this->run('reprove', $command, ['search_time_limit_ms' => $searchMs, 'total_time_limit_ms' => $totalMs] + $input, intdiv($totalMs, 1000) + 120);
    }

    /**
     * The digest of an input as a scenarios output names the input it was made from (`input_digest`): of every field
     * the standings engine reads. An output is an answer to the input whose digest it names, and to no other.
     *
     * @param  array<string, mixed>  $input
     */
    public function inputDigest(array $input): string
    {
        $digest = $this->run('digest', [config()->string('snapshots.engine.standings'), 'digest'], $input)['input_digest'] ?? null;

        return is_string($digest) && $digest !== '' ? $digest : throw new SnapshotException('Engine digest printed no digest');
    }

    /**
     * What the standings engine's outputs are made by on this machine: its version, the methods of the statuses and
     * of the lists, and the version of its solver (`solver`), or null when it has none and answers by search alone.
     * Read from the engine, and taken to hold for a while.
     *
     * @return array<string, mixed>
     */
    public function identity(): array
    {
        $binary = $this->toolHash('standings');
        $known = self::$identities[$binary] ?? null;
        if ($known === null || $known['until'] < time()) {
            $result = Process::timeout(120)->env($this->environment())->run([config()->string('snapshots.engine.standings'), 'identity']);
            $identity = json_decode($result->output(), true);
            if ($result->failed() || ! is_array($identity)) {
                throw new SnapshotException("Engine identity failed (exit {$result->exitCode()}): {$this->errorMessage($result->errorOutput())}");
            }
            ksort($identity);
            $known = self::$identities[$binary] = ['identity' => $identity, 'until' => time() + self::IDENTITY_SECONDS];
        }

        return $known['identity'];
    }

    /**
     * Whether a run that was started under `$standingsBuild`, and that says of itself whether it had its solver
     * (`$hadSolver`), is one of that build: the standings engine is still the one the build names, and has its
     * solver or has none as the run did. A run that isn't (the solver went missing or came back, or a deploy
     * installed another engine, while it ran) was made by something no build here names, so nothing of it is kept
     * or handed on under one. The identity is then read again before it is next used.
     */
    public function madeBy(string $standingsBuild, bool $hadSolver): bool
    {
        if ($this->standingsBuild() === $standingsBuild && $hadSolver === (($this->identity()['solver'] ?? null) !== null)) {
            return true;
        }
        self::forgetIdentities();

        return false;
    }

    /** Forgets the identities read so far, so the next one asked for is read from the engine. */
    public static function forgetIdentities(): void
    {
        self::$identities = [];
    }

    /** A hash of both tools, so any change to the engine or the standings engine changes it. */
    public function build(): string
    {
        return hash('sha256', $this->toolHash('simulate').$this->standingsBuild());
    }

    /**
     * What standings, clinch statuses and scenarios depend on beside their input: the standings engine's binary, which
     * has its solver's helper script and the one OR-tools version that helper accepts built in, and whether the
     * machine has that solver (`identity`). Outputs are kept and handed on under it, so a run never starts from
     * what another binary made, nor from a run with the solver when it has none, nor the other way round.
     */
    public function standingsBuild(): string
    {
        return hash('sha256', $this->toolHash('standings').json_encode($this->identity()));
    }

    private function toolHash(string $tool): string
    {
        $path = config()->string("snapshots.engine.{$tool}");
        if (! is_file($path)) {
            throw new SnapshotException("The engine's {$tool} tool isn't built ({$path}); run npm run build:cli");
        }

        return (string) hash_file('sha256', $path);
    }

    private function workers(): string
    {
        return (string) max(1, config()->integer('snapshots.engine.workers'));
    }

    /**
     * What a tool is given beside what this process has: the Python for the standings engine's solver, when one is
     * named.
     *
     * @return array<string, string>
     */
    private function environment(): array
    {
        $python = config('snapshots.engine.python');

        return is_string($python) && $python !== '' ? ['STANDINGS_PYTHON' => $python] : [];
    }

    /**
     * @param  list<string>  $command
     * @param  array<string, mixed>  $input
     * @param  int|null  $timeout  In seconds; the engine's own (`snapshots.engine.timeout`) when null.
     * @return array<string, mixed>
     */
    private function run(string $tool, array $command, array $input, ?int $timeout = null): array
    {
        $result = Process::timeout($timeout ?? config()->integer('snapshots.engine.timeout'))
            ->env($this->environment())
            ->input(InputBuilder::json($input))
            ->run($command);

        if ($result->failed()) {
            throw new SnapshotException("Engine {$tool} failed (exit {$result->exitCode()}): {$this->errorMessage($result->errorOutput())}");
        }
        $output = json_decode($result->output(), true);
        if (! is_array($output)) {
            throw new SnapshotException("Engine {$tool} printed no JSON result");
        }

        return $output;
    }

    /** The tool's JSON error message, with what it had to say beside it (`notices`), or its stderr as it is. */
    private function errorMessage(string $stderr): string
    {
        $error = json_decode($stderr, true);
        if (! is_array($error) || ! is_string($error['message'] ?? null)) {
            return trim($stderr);
        }
        $notices = array_filter((array) ($error['notices'] ?? []), is_string(...));

        return $error['message'].($notices === [] ? '' : ' ('.implode('; ', $notices).')');
    }
}
