<script setup lang="ts">
import { Head } from '@inertiajs/vue3';
import SiteLayout from '@/layouts/SiteLayout.vue';

defineProps<{
    current: {
        league: string;
        season: number;
        as_of: string;
        sims: number;
        engine_version: string;
        standings_version: string;
        rules_id: string;
        clinch_method: string | null;
        origin: string;
        tiebreak_draws: {
            count: number;
            by_reason: Record<string, number>;
        } | null;
    }[];
}>();

const REASONS: Record<string, string> = {
    coin_toss: 'at a coin toss',
    no_scores: 'at a points step',
    no_touchdowns: 'at a touchdowns step',
    open_games: 'with games unplayed',
};
const draws = (d: { count: number; by_reason: Record<string, number> }) =>
    Object.entries(d.by_reason)
        .filter(([, n]) => n > 0)
        .map(([r, n]) => `${n.toLocaleString('en-US')} ${REASONS[r] ?? r}`)
        .join(', ');
</script>

<template>
    <Head title="How the playoff odds work">
        <meta
            name="description"
            content="How PlayoffOdds simulates the rest of the season, applies tiebreakers and decides clinches."
        />
    </Head>
    <SiteLayout>
        <h1 class="mb-2 text-xl font-bold">How the playoff odds work</h1>

        <h2 class="mt-4 text-lg font-bold">Game probabilities</h2>
        <p>
            Each remaining game has a win probability: the sportsbook consensus
            where a betting line exists, and a model built on those lines where
            one doesn't yet. Pages mark model-based chances as "projected".
        </p>

        <h2 class="mt-4 text-lg font-bold">Simulating the season</h2>
        <p>
            We play out the rest of the season many thousands of times. Teams'
            strength drifts within each simulated season the way betting lines
            have historically moved, so later games are less certain than next
            week's. Each simulated season then gets standings, seeds and a
            playoff bracket.
        </p>

        <h2 class="mt-4 text-lg font-bold">Tiebreakers</h2>
        <p>
            Standings and seeds follow the league's official tiebreaking
            procedure. When a tie would come down to a coin toss, or to point
            totals in games not played yet, the simulation decides it at random.
            "Current run" below counts how often that happens.
        </p>

        <h2 class="mt-4 text-lg font-bold">Clinched and eliminated</h2>
        <p>
            "Clinched" and "eliminated" are never read off a probability. A
            separate check proves them across every possible result of the
            remaining games, using the league's tiebreakers. Tiebreakers that
            depend on points scored in games not yet played are assumed to go
            against the claim, so a clinch that rests on one may show up after
            the league announces it.
        </p>

        <h2 class="mt-4 text-lg font-bold">Clinching scenarios</h2>
        <p>
            Each week's scenarios come from the same check, run on every
            combination of that week's results: a combination is listed when it
            decides the clinch (or elimination) however every later game turns
            out. Each line is one way, and each is as short as it can be:
            leaving out any of its results would no longer guarantee it. A way
            the others already cover between them isn't listed. Once a week is
            down to its last game or two (Sunday and Monday night), the
            scenarios are next week's, with those games among the results. When
            a race is close five or six weeks out, or strength of victory
            decides it, the ways can take too long to work out; such a list says
            it isn't complete, though every way it shows holds.
        </p>

        <h2 class="mt-4 text-lg font-bold">What each game is worth</h2>
        <p>
            A team's odds if a game goes one way or the other come from the same
            simulated seasons, split by that game's result. For this week's
            games we go further: each is forced both ways on one shared set of
            simulated seasons, so the difference between the two comes from that
            game alone, to within a few hundredths of a point. That is what the
            rooting guide and this week's stakes show. Swings that are too small
            to tell apart from chance are marked as barely mattering.
        </p>

        <h2 class="mt-4 text-lg font-bold">When teams clinch</h2>
        <p>
            In a thousand of the simulated seasons, we find the first week after
            which each team had clinched (or been eliminated), using the same
            proof as the clinching status: the clinch has to hold for every way
            the later games could have gone, not just the way that season went.
            Counted over those seasons, that gives each team's chance of
            clinching in each week, and the week page's "Who can clinch this
            week". These come from simulation, so they carry its noise; this
            week's clinching scenarios will later give exact chances from the
            game probabilities.
        </p>

        <h2 class="mt-4 text-lg font-bold">History</h2>
        <p>
            Charts show one point per day. Days before the odds were first
            published live are reconstructed later from historical lines and are
            drawn dashed.
        </p>

        <h2 class="mt-4 text-lg font-bold">Current run</h2>
        <table class="border-collapse">
            <thead>
                <tr>
                    <th class="border px-2 text-left">League</th>
                    <th class="border px-2">Updated</th>
                    <th class="border px-2">Simulations</th>
                    <th class="border px-2">Engine</th>
                    <th class="border px-2">Standings</th>
                    <th class="border px-2">Rules</th>
                    <th class="border px-2">Clinch check</th>
                    <th class="border px-2">Ties settled by a draw</th>
                </tr>
            </thead>
            <tbody>
                <tr v-for="c in current" :key="c.league">
                    <td class="border px-2">{{ c.league }} {{ c.season }}</td>
                    <td class="border px-2">{{ c.as_of }}</td>
                    <td class="border px-2 text-right">
                        {{ c.sims.toLocaleString('en-US') }}
                    </td>
                    <td class="border px-2">{{ c.engine_version }}</td>
                    <td class="border px-2">{{ c.standings_version }}</td>
                    <td class="border px-2">{{ c.rules_id }}</td>
                    <td class="border px-2">{{ c.clinch_method ?? '–' }}</td>
                    <td class="border px-2">
                        <template v-if="c.tiebreak_draws"
                            >{{
                                c.tiebreak_draws.count.toLocaleString('en-US')
                            }}
                            in
                            {{ c.sims.toLocaleString('en-US') }}
                            seasons<template v-if="c.tiebreak_draws.count">
                                ({{ draws(c.tiebreak_draws) }})</template
                            ></template
                        ><template v-else>–</template>
                    </td>
                </tr>
            </tbody>
        </table>
    </SiteLayout>
</template>
