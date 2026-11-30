<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Attributes\Fillable;
use Illuminate\Database\Eloquent\Concerns\HasUlids;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Database\Eloquent\Relations\HasMany;
use Illuminate\Support\Carbon;

/**
 * One simulation run for a league-season at `as_of`. Its odds and standings are immutable once published (02 §1,
 * §3); its clinch statuses can arrive afterwards, from their own job (step 8).
 *
 * @property string $id ULID; also the simulation seed.
 * @property int $league_id
 * @property int $season_id
 * @property Carbon $as_of
 * @property string $trigger scheduled, game_final, backfill or manual.
 * @property string $origin live or reconstructed.
 * @property string $status running, published or failed.
 * @property string|null $clinch_status pending, done, skipped or failed; null before publish (02 §3 step 8).
 * @property string|null $clinch_fallback_id While pending, an earlier snapshot whose statuses still hold for this one.
 * @property string|null $scenarios_status pending, done, skipped or failed (features/14 §5); null before publish.
 * @property string|null $long_scenarios_status pending, running, done, skipped or failed: the week's long scenarios run
 *                                              started from this snapshot (D86); null when none was.
 * @property string|null $input_path
 * @property string|null $input_sha256
 * @property string|null $content_sha256
 * @property string|null $results_sha256
 * @property string|null $standings_sha256 Equal hashes mean the same standings and clinch statuses.
 * @property string|null $scenarios_sha256 Equal hashes mean the same clinching scenarios.
 * @property string|null $engine_build
 * @property string $seed
 * @property int $sims
 * @property string|null $engine_version
 * @property string|null $standings_version
 * @property string|null $rules_id
 * @property int|null $runtime_ms
 * @property array<string, mixed>|null $diagnostics
 * @property string|null $error
 * @property string|null $superseded_by_id
 * @property Carbon|null $published_at
 * @property Carbon|null $created_at
 * @property Carbon|null $updated_at
 */
#[Fillable([
    'id', 'league_id', 'season_id', 'as_of', 'trigger', 'origin', 'status', 'clinch_status', 'clinch_fallback_id', 'scenarios_status', 'long_scenarios_status', 'input_path',
    'input_sha256', 'content_sha256', 'results_sha256', 'standings_sha256', 'scenarios_sha256', 'engine_build', 'seed', 'sims', 'engine_version', 'standings_version', 'rules_id', 'runtime_ms',
    'diagnostics', 'error', 'superseded_by_id', 'published_at',
])]
class Snapshot extends Model
{
    use HasUlids;

    public const STATUS_RUNNING = 'running';

    public const STATUS_PUBLISHED = 'published';

    public const STATUS_FAILED = 'failed';

    /** Queued: the statuses come from the clinch job (`ComputeClinch`). */
    public const CLINCH_PENDING = 'pending';

    /** Written, by the job or copied from a snapshot with the same standings. */
    public const CLINCH_DONE = 'done';

    /** Not computed: a newer snapshot with other results came first, or a backfilled one never became current. */
    public const CLINCH_SKIPPED = 'skipped';

    public const CLINCH_FAILED = 'failed';

    /**
     * The clinching scenarios (`scenarios_status`) go through the same states, after the clinch statuses: pending
     * (`ComputeScenarios`), done (written or copied), skipped, failed.
     */
    public const SCENARIOS_PENDING = 'pending';

    public const SCENARIOS_DONE = 'done';

    public const SCENARIOS_SKIPPED = 'skipped';

    public const SCENARIOS_FAILED = 'failed';

    /**
     * The week's long scenarios run (`long_scenarios_status`, D86): pending (`ComputeLongScenarios`), running, done
     * (its output stored), skipped (the week moved on or the tool changed), failed.
     */
    public const LONG_SCENARIOS_PENDING = 'pending';

    public const LONG_SCENARIOS_RUNNING = 'running';

    public const LONG_SCENARIOS_DONE = 'done';

    public const LONG_SCENARIOS_SKIPPED = 'skipped';

    public const LONG_SCENARIOS_FAILED = 'failed';

    /** @return BelongsTo<League, $this> */
    public function league(): BelongsTo
    {
        return $this->belongsTo(League::class);
    }

    /** @return BelongsTo<Season, $this> */
    public function season(): BelongsTo
    {
        return $this->belongsTo(Season::class);
    }

    /** @return HasMany<TeamOdds, $this> */
    public function teamOdds(): HasMany
    {
        return $this->hasMany(TeamOdds::class);
    }

    /** @return HasMany<ClinchStatus, $this> */
    public function clinchStatuses(): HasMany
    {
        return $this->hasMany(ClinchStatus::class);
    }

    /** @return HasMany<ClinchScenario, $this> */
    public function clinchScenarios(): HasMany
    {
        return $this->hasMany(ClinchScenario::class);
    }

    /** @return HasMany<SnapshotStanding, $this> */
    public function standings(): HasMany
    {
        return $this->hasMany(SnapshotStanding::class);
    }

    /**
     * @return array<string, string>
     */
    protected function casts(): array
    {
        return [
            'as_of' => 'datetime',
            'diagnostics' => 'array',
            'published_at' => 'datetime',
        ];
    }
}
