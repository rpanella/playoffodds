<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Query\Builder;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    /**
     * Run the migrations.
     */
    public function up(): void
    {
        Schema::table('snapshots', function (Blueprint $table): void {
            // Hash of what the standings tool reads (alignment, schedule, results) and its build: snapshots
            // with equal hashes have the same standings and clinch statuses, so a run copies them (02 §3).
            $table->char('standings_sha256', 64)->nullable()->after('results_sha256');
            // The clinch statuses, written after the publish by their own job: pending, done, skipped or failed.
            $table->string('clinch_status', 16)->nullable()->after('status');
            // Until then, the earlier snapshot whose statuses pages may show: one whose results this one only adds to.
            $table->ulid('clinch_fallback_id')->nullable()->after('clinch_status');

            $table->index(['season_id', 'standings_sha256']);
        });

        // Snapshots from before the split computed their statuses in the run.
        DB::table('snapshots')
            ->whereExists(fn (Builder $q): Builder => $q->from('clinch_statuses')->whereColumn('clinch_statuses.snapshot_id', 'snapshots.id'))
            ->update(['clinch_status' => 'done']);
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('snapshots', function (Blueprint $table): void {
            $table->dropIndex(['season_id', 'standings_sha256']);
            $table->dropColumn(['standings_sha256', 'clinch_status', 'clinch_fallback_id']);
        });
    }
};
