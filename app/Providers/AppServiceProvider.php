<?php

namespace App\Providers;

use App\Services\SportsCrunch\SportsCrunchClient;
use Carbon\CarbonImmutable;
use Illuminate\Foundation\DevCommands;
use Illuminate\Support\Facades\Date;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\ServiceProvider;
use Illuminate\Validation\Rules\Password;

class AppServiceProvider extends ServiceProvider
{
    /**
     * Register any application services.
     */
    public function register(): void
    {
        $this->app->singleton(SportsCrunchClient::class, fn (): SportsCrunchClient => new SportsCrunchClient(
            url: config()->string('services.sportscrunch.url'),
            token: config('services.sportscrunch.token'),
            timeout: config()->integer('services.sportscrunch.timeout'),
        ));
    }

    /**
     * Bootstrap any application services.
     */
    public function boot(): void
    {
        $this->configureDefaults();

        // `php artisan dev` listens on the default queue; clinch searches have their own (02 §3 step 8).
        DevCommands::artisan('queue:listen --queue='.config()->string('snapshots.clinch_queue').' --tries=1 --timeout=0', 'clinch');
    }

    /**
     * Configure default behaviors for production-ready applications.
     */
    protected function configureDefaults(): void
    {
        Date::use(CarbonImmutable::class);

        DB::prohibitDestructiveCommands(
            app()->isProduction(),
        );

        Password::defaults(fn (): ?Password => app()->isProduction()
            ? Password::min(12)
                ->mixedCase()
                ->letters()
                ->numbers()
                ->symbols()
                ->uncompromised()
            : null,
        );
    }
}
