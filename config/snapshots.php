<?php

/*
| The snapshot pipeline (02 §3): how runs are sized, where inputs are kept and how the engine's
| command-line tools are called.
*/

return [
    // Simulations per run.
    'sims' => (int) env('SNAPSHOT_SIMS', 100000),

    // Disk for the gzipped inputs (the server's local disk; storage/app/private).
    'disk' => env('SNAPSHOT_DISK', 'local'),

    // A run is skipped when results, schedule and engine are unchanged and no game or matchup
    // probability moved by more than this since the last published snapshot. SportsCrunch's
    // projections drift by about 0.0001 a minute on their own.
    'skip_tolerance' => (float) env('SNAPSHOT_SKIP_TOLERANCE', 0.002),

    // A live run's as_of trails the clock by this many seconds; SportsCrunch rejects future instants.
    'live_lag_seconds' => 60,

    // Runs after games go final (02 §3 step 1). `game` runs after every final; `window` waits until
    // no game is in progress, so a slate of games gives one run. Triggers within `debounce_seconds`
    // of each other share a run.
    'after_finals' => [
        'mode' => env('SNAPSHOT_AFTER_FINALS', 'game'),
        'debounce_seconds' => (int) env('SNAPSHOT_DEBOUNCE_SECONDS', 90),
    ],

    // The polling fallback for SportsCrunch's webhooks: while a game is in progress (kicked off in
    // the last `in_progress_hours` and not final), re-sync the season every `every_minutes`.
    'poll' => [
        'enabled' => (bool) env('SNAPSHOT_POLL', true),
        'every_minutes' => (int) env('SNAPSHOT_POLL_MINUTES', 10),
        'in_progress_hours' => 8,
    ],

    // The queue for clinch searches (02 §3 step 8). Give it its own worker, so a search that takes
    // minutes never holds up the next odds run.
    'clinch_queue' => env('SNAPSHOT_CLINCH_QUEUE', 'clinch'),

    // Clinching scenarios (features/14 §5). `total_ms`: the scenarios job's run, within the engine's `timeout`. With
    // `carry`, each run starts from the last lists of the season whose results it only adds to (D86): their ways
    // still decide, so a list another run finished stays complete as the week's games are played.
    'scenarios' => [
        'total_ms' => (int) env('SNAPSHOT_SCENARIOS_TOTAL_MS', 240000),
        'carry' => (bool) env('SNAPSHOT_SCENARIOS_CARRY', true),
        // How many ways of a list are kept with it and shown: a list can have thousands. The page says how many more
        // there are. All of them stay in the engine's output, which is kept beside the snapshot's input.
        'ways' => (int) env('SNAPSHOT_SCENARIOS_WAYS', 25),
        // When the job leaves a list incomplete, one run of hours for the week (D86), at low priority, on its own
        // queue and worker; its connection's retry_after must outlast it (config/queue.php `redis-long`). It stops
        // after `total_ms`, or when the week's scenarios move on to the next week; checked every `check_seconds`.
        'long' => [
            'enabled' => (bool) env('SNAPSHOT_LONG_SCENARIOS', true),
            'connection' => env('SNAPSHOT_LONG_SCENARIOS_CONNECTION'),
            'queue' => env('SNAPSHOT_LONG_SCENARIOS_QUEUE', 'scenarios-long'),
            'total_ms' => (int) env('SNAPSHOT_LONG_SCENARIOS_TOTAL_MS', 12 * 3600 * 1000),
            'check_seconds' => (int) env('SNAPSHOT_LONG_SCENARIOS_CHECK_SECONDS', 60),
        ],
    ],

    // This week's games forced each way on the same sims (features/13 §2, D88), in a job on the clinch queue once a
    // snapshot is current: swings for the rooting guide to a few hundredths of a point. `sims`: per game and result.
    'paired' => [
        'enabled' => (bool) env('SNAPSHOT_PAIRED', true),
        'sims' => (int) env('SNAPSHOT_PAIRED_SIMS', 20000),
    ],

    // When each team clinches (features/14 §9, D89): the current snapshot's first `sims` sims replayed, with each team's
    // claims searched week by week, after the odds and on a queue and worker of its own at the lowest priority, so the
    // odds and the clinch jobs come first. No sim starts after `total_ms`; each search gets `search_ms`. The job's
    // connection's retry_after must outlast `total_ms` and the job's margin (config/queue.php `redis`: 660 s).
    'clinch_weeks' => [
        'enabled' => (bool) env('SNAPSHOT_CLINCH_WEEKS', true),
        'sims' => (int) env('SNAPSHOT_CLINCH_WEEKS_SIMS', 1000),
        'total_ms' => (int) env('SNAPSHOT_CLINCH_WEEKS_TOTAL_MS', 300000),
        'search_ms' => (int) env('SNAPSHOT_CLINCH_WEEKS_SEARCH_MS', 10000),
        'queue' => env('SNAPSHOT_CLINCH_WEEKS_QUEUE', 'clinch-weeks'),
    ],

    // Claims that rest on the solver (D73), searched again by the search alone after a snapshot's statuses and its
    // scenarios, and pending until then: per search, and for one run of the job (within the engine's `timeout`). A
    // claim the run didn't get to is searched by the next one.
    'reproof' => [
        'search_ms' => (int) env('SNAPSHOT_REPROOF_SEARCH_MS', 30000),
        'total_ms' => (int) env('SNAPSHOT_REPROOF_TOTAL_MS', 240000),
        // A claim that search leaves undecided is searched once more at length, on the long scenarios run's queue and
        // worker (`scenarios.long`) and at the lowest priority, one claim at a time: `search_ms` per claim, and
        // `total_ms` for all the claims on one set of results (no search starts without the time for one left). The
        // connection's retry_after must outlast both together.
        'long' => [
            'enabled' => (bool) env('SNAPSHOT_LONG_REPROOF', true),
            'search_ms' => (int) env('SNAPSHOT_LONG_REPROOF_SEARCH_MS', 15 * 60 * 1000),
            'total_ms' => (int) env('SNAPSHOT_LONG_REPROOF_TOTAL_MS', 6 * 3600 * 1000),
        ],
    ],

    // The engine's tools. `simulate` runs under Node. `standings` is the native standings engine (crates/), built
    // into packages/cli/dist; its solver runs in a helper under `python`, which needs the OR-tools version of
    // crates/standings-clinch/requirements.txt (without it the engine answers by search alone, and says so).
    // `workers`: how many of a run's lists and statuses are worked on at once.
    'engine' => [
        'node' => env('NODE_BINARY', 'node'),
        'simulate' => base_path('packages/cli/dist/simulate.mjs'),
        'standings' => base_path('packages/cli/dist/'.(PHP_OS_FAMILY === 'Windows' ? 'standings.exe' : 'standings')),
        // Named, or else the virtual environment in crates/.venv when there is one (as on a development machine).
        'python' => env('STANDINGS_PYTHON') ?? (is_file($venv = base_path('crates/.venv/'.(PHP_OS_FAMILY === 'Windows' ? 'Scripts/python.exe' : 'bin/python'))) ? $venv : null),
        'workers' => (int) env('SNAPSHOT_ENGINE_WORKERS', 2),
        'timeout' => (int) env('SNAPSHOT_ENGINE_TIMEOUT', 300),
    ],
];
