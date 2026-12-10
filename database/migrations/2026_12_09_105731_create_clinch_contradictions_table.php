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
        // Every claim that rested on the solver and that a search contradicted (`SolverReproof`), with the completion
        // that breaks it. Kept apart from the claim's own row, which is replaced when the snapshot's lists are
        // computed again, and from the snapshot's diagnostics, which pages load and which hold only the first few.
        Schema::create('clinch_contradictions', function (Blueprint $table) {
            $table->id();
            $table->foreignUlid('snapshot_id')->constrained()->cascadeOnDelete();
            $table->foreignId('season_team_id')->constrained();
            $table->string('target', 32); // playoffs, division, top_seed
            $table->string('question', 32); // clinched, eliminated, controls_destiny
            // The way the claim is about, as the engine was asked: a list of {game, results}. Null for a status.
            $table->json('conditions')->nullable();
            // The completion: every game that was still to play, as {game, result}.
            $table->json('results');
            $table->timestamp('created_at')->nullable();
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::dropIfExists('clinch_contradictions');
    }
};
