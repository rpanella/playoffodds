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
        Schema::table('clinch_scenarios', function (Blueprint $table): void {
            // A list can have thousands of ways. A row holds the first of them, as many as a page shows
            // (`snapshots.scenarios.ways`), and here how many the engine listed: all of them, and those among them
            // that a search proved (the others rest on the solver, and wait for their proof).
            $table->unsignedInteger('ways_total')->nullable()->after('alternatives');
            $table->unsignedInteger('ways_proven')->nullable()->after('ways_total');
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('clinch_scenarios', function (Blueprint $table): void {
            $table->dropColumn(['ways_total', 'ways_proven']);
        });
    }
};
