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
        // The week's long scenarios run (D86), started from a snapshot whose scenarios job left a list incomplete:
        // pending, running, done, skipped or failed; null when none was started from it.
        Schema::table('snapshots', function (Blueprint $table): void {
            $table->string('long_scenarios_status', 16)->nullable()->after('scenarios_status');
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('snapshots', function (Blueprint $table): void {
            $table->dropColumn('long_scenarios_status');
        });
    }
};
