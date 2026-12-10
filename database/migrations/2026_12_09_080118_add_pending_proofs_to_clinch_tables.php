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
        // A claim that rests on the solver is pending until a search has proved it (`SolverReproof`), and pages show
        // nothing of it until then. For that each claim needs its own record of what the search found.
        Schema::table('clinch_statuses', function (Blueprint $table): void {
            // "Controls its own destiny" rests on the solver, and what searching it again found (as `reproof`).
            $table->boolean('destiny_by_solver')->default(false)->after('reproof');
            $table->string('destiny_reproof', 16)->nullable()->after('destiny_by_solver');
            // The completions that contradict the status or the destiny claim, by claim; null unless one was found.
            $table->json('contradiction')->nullable()->after('destiny_reproof');
        });
        Schema::table('clinch_scenarios', function (Blueprint $table): void {
            // Per alternative, whether it rests on the solver; null for a list that doesn't.
            $table->json('ways_by_solver')->nullable()->after('alternatives');
            // The ways the list holds that rest on the solver, which the search proves again, each written as an
            // alternative is; and what the search found for each, null until it has been searched.
            $table->json('solver_kept')->nullable()->after('ways_by_solver');
            $table->json('kept_reproof')->nullable()->after('solver_kept');
            // The completions that contradict kept ways, each with the way's index; null unless one was found.
            $table->json('contradiction')->nullable()->after('kept_reproof');
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('clinch_statuses', function (Blueprint $table): void {
            $table->dropColumn(['destiny_by_solver', 'destiny_reproof', 'contradiction']);
        });
        Schema::table('clinch_scenarios', function (Blueprint $table): void {
            $table->dropColumn(['ways_by_solver', 'solver_kept', 'kept_reproof', 'contradiction']);
        });
    }
};
