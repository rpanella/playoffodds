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
        Schema::table('seasons', function (Blueprint $table): void {
            // How often a search has contradicted a claim of the season that rests on the solver. A scenarios output
            // is handed to later runs only while this is what it was when the output was kept (`ScenarioOutputs`).
            $table->unsignedInteger('scenario_carry_epoch')->default(0)->after('synced_at');
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('seasons', function (Blueprint $table): void {
            $table->dropColumn('scenario_carry_epoch');
        });
    }
};
