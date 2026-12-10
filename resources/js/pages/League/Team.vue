<script setup lang="ts">
import { Head, Link } from '@inertiajs/vue3';
import { computed } from 'vue';
import HistoryChart from '@/components/HistoryChart.vue';
import ScenarioLists from '@/components/ScenarioLists.vue';
import TeamClinchWeeks from '@/components/TeamClinchWeeks.vue';
import TeamGameOdds from '@/components/TeamGameOdds.vue';
import SiteLayout from '@/layouts/SiteLayout.vue';
import { carriedGames, change, clinchLabel, pct, record } from '@/lib/format';
import type { Clinch } from '@/lib/format';
import type { TeamClinchWeeks as TeamClinchWeeksData } from '@/types/clinchWeeks';
import type { TeamGameOdds as TeamGameOddsData } from '@/types/gameOdds';
import type { League, Meta, Scenarios, TeamRow } from '@/types/odds';

interface Opponent {
    name: string;
    abbreviation: string;
    slug: string;
}

const props = defineProps<{
    league: League;
    meta: Meta;
    team: TeamRow & {
        p_round: Record<string, number>;
        p_seed: number[];
        wins_hist: Record<string, number>;
        wins_p50: number;
    };
    answer: string;
    history: {
        date: string;
        origin: 'live' | 'reconstructed';
        p_playoffs: number;
        p_division: number;
        p_champion: number;
    }[];
    games: {
        results: {
            week: number | null;
            date: string;
            home: boolean;
            neutral: boolean;
            opponent: Opponent;
            result: 'W' | 'L' | 'T';
            score: string;
        }[];
        remaining: {
            week: number | null;
            date: string;
            home: boolean;
            neutral: boolean;
            opponent: Opponent;
            kickoff: string | null;
            p_win: number | null;
            p_source: string | null;
        }[];
    };
    scenarios: Scenarios;
    game_odds: TeamGameOddsData;
    clinch_weeks: TeamClinchWeeksData;
}>();

const title = computed(
    () => `${props.team.name} Playoff Odds ${props.meta.season}`,
);
const status = computed(() => clinchLabel(props.team.clinch));
const carriedText = computed(() =>
    carriedGames(props.scenarios?.carried ?? []),
);
const destiny = computed(
    () =>
        props.team.clinch.playoffs?.status === 'alive' &&
        props.team.clinch.playoffs.controls_destiny === true,
);
const rounds = computed(
    () =>
        [
            ['Make playoffs', props.team.p_playoffs],
            ['Win division', props.team.p_division],
            ['No. 1 seed (bye)', props.team.p_top_seed],
            ['Reach divisional round', props.team.p_round.divisional],
            ['Reach conference championship', props.team.p_round.conference],
            ['Reach Super Bowl', props.team.p_round.super_bowl],
            ['Win Super Bowl', props.team.p_champion],
        ] as [string, number | undefined][],
);
const wins = computed(() =>
    Object.entries(props.team.wins_hist)
        .map(([w, p]) => ({ w: Number(w), p }))
        .sort((a, b) => a.w - b.w),
);
const maxWinsP = computed(() =>
    Math.max(...wins.value.map((x) => x.p), 0.0001),
);
const where = (g: { home: boolean; neutral: boolean }) =>
    g.neutral ? 'vs (neutral)' : g.home ? 'vs' : '@';
const standingText = computed(() => {
    const s = props.team.standing;
    const parts = [
        s.division_record && `division ${record(s.division_record)}`,
        s.conference_record && `conference ${record(s.conference_record)}`,
        s.points_for !== null &&
            s.points_against !== null &&
            `points ${s.points_for}–${s.points_against}`,
        `No. ${s.conference_rank} in the ${props.team.conference}`,
    ].filter(Boolean);
    return parts.join('; ');
});
const STATUS_TARGETS = [
    ['playoffs', 'Playoff spot'],
    ['division', 'Division title'],
    ['top_seed', 'No. 1 seed'],
] as const;
const statusText = (s: Clinch['status'] | undefined) =>
    s === 'clinched'
        ? 'Clinched'
        : s === 'eliminated'
          ? 'Out of reach'
          : s === 'alive'
            ? 'Still open'
            : '–';
const destinyText = (c: Clinch | undefined) =>
    c?.status !== 'alive' || c.controls_destiny === null
        ? '–'
        : c.controls_destiny
          ? 'Yes'
          : 'No';
const hasStatuses = computed(() => Object.keys(props.team.clinch).length > 0);
</script>

<template>
    <Head :title="title">
        <meta name="description" :content="answer" />
    </Head>
    <SiteLayout :meta="meta">
        <p>
            <Link :href="`/${league.code}`" class="underline"
                >{{ league.name }} odds</Link
            >
            / {{ team.division }}
        </p>
        <h1 class="mb-1 text-xl font-bold">{{ title }}</h1>
        <p class="mb-1">
            {{ record(team.record)
            }}<span v-if="team.seed_now"
                >, seed {{ team.seed_now }} if the season ended today</span
            ><span v-else>, out of the playoffs if the season ended today</span
            >.
            <strong v-if="status">{{ status }}.</strong>
            <span v-if="destiny">
                Controls its own destiny: winning every remaining game clinches
                a playoff spot.</span
            >
        </p>
        <p class="mb-1">Standings: {{ standingText }}.</p>
        <p class="mb-4">{{ answer }}</p>

        <h2 class="text-lg font-bold">Clinching status</h2>
        <p v-if="!hasStatuses" class="mb-4">
            Being worked out for the latest results.
        </p>
        <template v-else>
            <table class="mb-1 border-collapse">
                <thead>
                    <tr>
                        <th class="border px-2"></th>
                        <th class="border px-2 font-normal">Status</th>
                        <th class="border px-2 font-normal">
                            Controls own destiny
                        </th>
                    </tr>
                </thead>
                <tbody>
                    <tr v-for="[target, label] in STATUS_TARGETS" :key="target">
                        <th class="border px-2 text-left font-normal">
                            {{ label }}
                        </th>
                        <td class="border px-2">
                            {{ statusText(team.clinch[target]?.status) }}
                        </td>
                        <td class="border px-2">
                            {{ destinyText(team.clinch[target]) }}
                        </td>
                    </tr>
                </tbody>
            </table>
            <p class="mb-4">
                Proved under the league's tiebreakers for every way the
                remaining games can end, never from a probability. "Controls own
                destiny": winning every remaining game is enough.
            </p>
        </template>

        <template v-if="scenarios === null || scenarios.week !== null">
            <h2 class="text-lg font-bold">
                This week<span v-if="scenarios">
                    (week {{ scenarios.week
                    }}<template v-if="scenarios.carried.length"
                        >, with {{ carriedText }}</template
                    >)</span
                >
            </h2>
            <p v-if="!scenarios" class="mb-4">
                Clinching scenarios for the latest results are being worked out.
            </p>
            <p v-else-if="!scenarios.lists.length" class="mb-4">
                Nothing can be clinched or lost this week.
            </p>
            <ScenarioLists v-else :lists="scenarios.lists" class="mb-4" />
        </template>

        <TeamGameOdds
            v-if="game_odds"
            :league-code="league.code"
            :team-name="team.name"
            :odds="game_odds"
        />

        <TeamClinchWeeks
            v-if="clinch_weeks"
            :team-name="team.name"
            :clinch="clinch_weeks"
        />

        <h2 class="text-lg font-bold">Odds</h2>
        <table class="mb-1 border-collapse">
            <tbody>
                <tr v-for="[label, p] in rounds" :key="label">
                    <th class="border px-2 text-left font-normal">
                        {{ label }}
                    </th>
                    <td class="border px-2 text-right">{{ pct(p) }}</td>
                </tr>
            </tbody>
        </table>
        <p class="mb-4">
            Playoff odds since yesterday: {{ change(team.change_1d) }}; over 7
            days: {{ change(team.change_7d) }}.
        </p>

        <h2 class="text-lg font-bold">Playoff odds this season</h2>
        <HistoryChart
            :points="history"
            :results="games.results"
            :team-name="team.name"
            class="mb-4"
        />

        <h2 class="text-lg font-bold">Projected wins</h2>
        <p>
            Average {{ team.wins.mean.toFixed(1) }}, median {{ team.wins_p50 }},
            80% of simulations between {{ team.wins.p10 }} and
            {{ team.wins.p90 }}.
        </p>
        <table class="mb-4 border-collapse">
            <tbody>
                <tr v-for="x in wins" :key="x.w">
                    <th class="border px-2 text-right font-normal">
                        {{ x.w }} wins
                    </th>
                    <td class="border px-2 text-right">{{ pct(x.p) }}</td>
                    <td class="w-48 border px-1">
                        <div
                            class="h-3 bg-gray-500"
                            :style="`width: ${(x.p / maxWinsP) * 100}%`"
                        />
                    </td>
                </tr>
            </tbody>
        </table>

        <h2 class="text-lg font-bold">Remaining schedule</h2>
        <p v-if="!games.remaining.length">No games left.</p>
        <table v-else class="mb-4 border-collapse">
            <thead>
                <tr>
                    <th class="border px-2">Week</th>
                    <th class="border px-2 text-left">Date</th>
                    <th class="border px-2 text-left">Opponent</th>
                    <th class="border px-2">Win chance</th>
                </tr>
            </thead>
            <tbody>
                <tr
                    v-for="g in games.remaining"
                    :key="g.date + g.opponent.slug"
                >
                    <td class="border px-2 text-right">{{ g.week ?? '' }}</td>
                    <td class="border px-2">
                        {{ g.date }} {{ g.kickoff ?? '(time TBD)' }}
                    </td>
                    <td class="border px-2">
                        {{ where(g) }}
                        <Link
                            :href="`/${league.code}/${g.opponent.slug}`"
                            class="underline"
                            >{{ g.opponent.name }}</Link
                        >
                    </td>
                    <td class="border px-2 text-right">
                        {{ pct(g.p_win)
                        }}<em v-if="g.p_source === 'projected'">
                            (projected)</em
                        >
                    </td>
                </tr>
            </tbody>
        </table>

        <h2 class="text-lg font-bold">Results</h2>
        <table class="mb-4 border-collapse">
            <tbody>
                <tr v-for="g in games.results" :key="g.date + g.opponent.slug">
                    <td class="border px-2 text-right">{{ g.week ?? '' }}</td>
                    <td class="border px-2">{{ g.date }}</td>
                    <td class="border px-2">
                        {{ where(g) }} {{ g.opponent.name }}
                    </td>
                    <td class="border px-2">{{ g.result }} {{ g.score }}</td>
                </tr>
            </tbody>
        </table>
        <p>
            "Projected" win chances come from the model where no betting line
            exists yet; the rest are market lines.
            <Link href="/methodology" class="underline">How this works</Link>.
        </p>
    </SiteLayout>
</template>
