<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    /**
     * Run the migrations.
     */
    public function up(): void
    {
        // This week's clinching and elimination scenarios (features/14 §5): per team, target and outcome, every way
        // this week's results decide it.
        Schema::create('clinch_scenarios', function (Blueprint $table) {
            $table->id();
            $table->foreignUlid('snapshot_id')->constrained()->cascadeOnDelete();
            $table->foreignId('season_team_id')->constrained();
            $table->string('target', 32); // playoffs, division, top_seed (later seeds, features/14 §8)
            $table->string('outcome', 16); // clinch, eliminate
            $table->unsignedTinyInteger('week');
            // False when the search ran out of time or the list was too long: each alternative still holds.
            $table->boolean('complete');
            // Alternatives, fewest conditions first: each a list of {game_id, results, season_team_id, result}.
            $table->json('alternatives');
            $table->string('method_version', 32);

            $table->unique(['snapshot_id', 'season_team_id', 'target', 'outcome'], 'clinch_scenarios_unique');
        });

        Schema::table('snapshots', function (Blueprint $table): void {
            // Hash of what the scenarios depend on: the standings hash's inputs plus the week of every game still
            // to play. Snapshots with equal hashes have the same scenarios, so a run copies them.
            $table->char('scenarios_sha256', 64)->nullable()->after('standings_sha256');
            // Written after the clinch statuses by their own job: pending, done, skipped or failed.
            $table->string('scenarios_status', 16)->nullable()->after('clinch_fallback_id');

            $table->index(['season_id', 'scenarios_sha256']);
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('snapshots', function (Blueprint $table): void {
            $table->dropIndex(['season_id', 'scenarios_sha256']);
            $table->dropColumn(['scenarios_sha256', 'scenarios_status']);
        });
        Schema::dropIfExists('clinch_scenarios');
    }
};
