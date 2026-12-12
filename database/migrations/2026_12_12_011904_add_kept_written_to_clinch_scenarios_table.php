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
            // Per kept way, whether it is one of the list's ways as written. A way that rests on the solver is shown
            // once a search has confirmed the kept way with its conditions, and a row holds only the first of its
            // ways: with this, it can count the confirmed ones it doesn't hold. Null for a list that doesn't rest on
            // the solver, and for a row from before.
            $table->json('kept_written')->nullable()->after('kept_reproof');
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('clinch_scenarios', function (Blueprint $table): void {
            $table->dropColumn('kept_written');
        });
    }
};
