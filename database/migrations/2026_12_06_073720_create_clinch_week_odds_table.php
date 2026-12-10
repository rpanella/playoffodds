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
        Schema::create('clinch_week_odds', function (Blueprint $table) {
            $table->id();
            $table->foreignUlid('snapshot_id')->constrained()->cascadeOnDelete();
            $table->foreignId('season_team_id')->constrained();
            // playoffs, division, top_seed or eliminated (from the playoffs).
            $table->string('target', 16);
            $table->unsignedTinyInteger('week');
            // Of the run's `run_sims` sims, those in which the team first had it after this week.
            $table->unsignedInteger('sims');
            $table->unsignedInteger('run_sims');

            $table->unique(['snapshot_id', 'season_team_id', 'target', 'week']);
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::dropIfExists('clinch_week_odds');
    }
};
