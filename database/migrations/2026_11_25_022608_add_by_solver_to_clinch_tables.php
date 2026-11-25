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
        // An elimination, or a list with a way, that rests on the integer program rather than the exact search (D73),
        // and what searching it again without it found (`SolverReproof`): confirmed, undecided or contradicted; null
        // until then. A copied row keeps both.
        Schema::table('clinch_statuses', function (Blueprint $table): void {
            $table->boolean('by_solver')->default(false)->after('timed_out');
            $table->string('reproof', 16)->nullable()->after('by_solver');
        });
        Schema::table('clinch_scenarios', function (Blueprint $table): void {
            $table->boolean('by_solver')->default(false)->after('complete');
            $table->string('reproof', 16)->nullable()->after('by_solver');
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('clinch_statuses', function (Blueprint $table): void {
            $table->dropColumn(['by_solver', 'reproof']);
        });
        Schema::table('clinch_scenarios', function (Blueprint $table): void {
            $table->dropColumn(['by_solver', 'reproof']);
        });
    }
};
