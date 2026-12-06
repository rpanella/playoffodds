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
        Schema::create('game_paired_odds', function (Blueprint $table) {
            $table->id();
            $table->foreignUlid('snapshot_id')->constrained()->cascadeOnDelete();
            // A game SportsCrunch drops is deleted by the sync; its counts go with it.
            $table->foreignId('game_id')->constrained()->cascadeOnDelete();
            $table->foreignId('season_team_id')->constrained();
            $table->unsignedInteger('sims');
            foreach (['playoffs', 'division', 'top_seed'] as $target) {
                foreach (['home', 'away', 'discordant'] as $count) {
                    $table->unsignedInteger("{$target}_{$count}");
                }
            }

            $table->unique(['snapshot_id', 'game_id', 'season_team_id']);
            $table->index(['snapshot_id', 'season_team_id']);
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::dropIfExists('game_paired_odds');
    }
};
