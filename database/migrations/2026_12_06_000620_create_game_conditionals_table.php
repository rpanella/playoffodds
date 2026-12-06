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
        Schema::create('game_conditionals', function (Blueprint $table) {
            $table->id();
            $table->foreignUlid('snapshot_id')->constrained()->cascadeOnDelete();
            // A game SportsCrunch drops is deleted by the sync; its counts go with it.
            $table->foreignId('game_id')->constrained()->cascadeOnDelete();
            $table->foreignId('season_team_id')->constrained();
            foreach (['sims', 'playoffs', 'division', 'top_seed'] as $count) {
                foreach (['home', 'away', 'tie'] as $result) {
                    $table->unsignedInteger("{$count}_{$result}");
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
        Schema::dropIfExists('game_conditionals');
    }
};
