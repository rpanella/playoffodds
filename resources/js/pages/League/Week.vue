<script setup lang="ts">
import { Head, Link } from '@inertiajs/vue3';
import { computed } from 'vue';
import SiteLayout from '@/layouts/SiteLayout.vue';
import { pct } from '@/lib/format';
import { CLINCH_WEEK_LABELS, wholePct } from '@/types/clinchWeeks';
import type { Clinchers, ClinchWeekTarget } from '@/types/clinchWeeks';
import { pointsWithError, TARGET_LABELS } from '@/types/gameOdds';
import type { Target, WeekOdds, WeekSide } from '@/types/gameOdds';
import type { League, Meta } from '@/types/odds';

const props = defineProps<{
    league: League;
    meta: Meta | null;
    week: WeekOdds;
    clinchers: Clinchers;
}>();

const title = computed(() =>
    `${props.league.name} Week ${props.week?.week ?? ''} Playoff Stakes ${props.meta?.season ?? ''}`
        .replace(/\s+/g, ' ')
        .trim(),
);
const targets: Target[] = ['playoffs', 'division', 'top_seed'];
const clinchTargets: ClinchWeekTarget[] = [
    'top_seed',
    'division',
    'playoffs',
    'eliminated',
];
const sides = (g: NonNullable<WeekOdds>['games'][number]): WeekSide[] => [
    g.away,
    g.home,
];
</script>

<template>
    <Head :title="title">
        <meta
            name="description"
            :content="`What each ${league.name} game this week means for both teams' playoff, division and No. 1 seed odds, and which other teams have a stake in it.`"
        />
    </Head>
    <SiteLayout :meta="meta">
        <h1 class="mb-2 text-xl font-bold">{{ title }}</h1>
        <p v-if="!meta">No odds yet.</p>
        <p v-else-if="!week">
            Odds by game result aren't available for the latest update yet.
        </p>
        <p v-else-if="!week.games.length">The regular season is over.</p>
        <template v-else>
            <p class="mb-4">
                Each team's odds now, if it wins this week's game and if it
                loses: from the same simulated seasons played with each result
                (marked "paired"), or else from the simulations in which the
                game went that way. Other teams are listed when the game moves
                their odds by at least a point, beyond the simulations' noise.
            </p>
            <section v-if="clinchers" class="mb-6">
                <h2 class="font-bold">Who can clinch this week</h2>
                <p class="mb-1">
                    In {{ clinchers.sims.toLocaleString() }} simulated seasons,
                    the chance each team first clinches (or is eliminated) in
                    this week's games.<template v-if="clinchers.as_of">
                        As of {{ clinchers.as_of }}; the odds have updated
                        since.</template
                    >
                </p>
                <p v-if="clinchers.incomplete || clinchers.late" class="mb-1">
                    <template v-if="clinchers.incomplete"
                        >Some teams' claims couldn't be worked out in time and
                        aren't counted.</template
                    >
                    <template v-if="clinchers.late">
                        A few proofs ran out of time, so a few chances may count
                        in a later week.</template
                    >
                </p>
                <ul>
                    <li v-for="t in clinchTargets" :key="t">
                        {{ CLINCH_WEEK_LABELS[t] }}:
                        <template v-if="!clinchers.targets[t].length"
                            >no team in these simulated seasons.</template
                        >
                        <template
                            v-for="(c, i) in clinchers.targets[t]"
                            :key="c.slug"
                            ><template v-if="i">, </template>
                            <Link
                                :href="`/${league.code}/${c.slug}`"
                                class="underline"
                                >{{ c.name }}</Link
                            >
                            {{ wholePct(c.p) }}</template
                        >
                    </li>
                </ul>
            </section>
            <section v-for="g in week.games" :key="g.id" class="mb-6">
                <h2 class="font-bold">
                    {{ g.away_team.name }}
                    {{ g.neutral ? 'vs' : 'at' }} {{ g.home_team.name }}
                    <span class="font-normal text-gray-600"
                        >· week {{ g.week }}, {{ g.date }}
                        {{ g.kickoff ?? '(time TBD)'
                        }}<template v-if="g.forced">, paired</template></span
                    >
                </h2>
                <div class="overflow-x-auto">
                    <table class="border-collapse">
                        <thead>
                            <tr>
                                <th class="border px-2" rowspan="2"></th>
                                <th
                                    v-for="t in targets"
                                    :key="t"
                                    class="border px-2"
                                    colspan="3"
                                >
                                    {{ TARGET_LABELS[t] }}
                                </th>
                            </tr>
                            <tr>
                                <template v-for="t in targets" :key="t">
                                    <th class="border px-2 font-normal">Now</th>
                                    <th class="border px-2 font-normal">Win</th>
                                    <th class="border px-2 font-normal">
                                        Lose
                                    </th>
                                </template>
                            </tr>
                        </thead>
                        <tbody>
                            <tr v-for="s in sides(g)" :key="s.slug">
                                <th class="border px-2 text-left font-normal">
                                    <Link
                                        :href="`/${league.code}/${s.slug}`"
                                        class="underline"
                                        >{{ s.name }}</Link
                                    >
                                </th>
                                <template v-for="t in targets" :key="t">
                                    <td class="border px-2 text-right">
                                        {{ pct(s.now?.[t]) }}
                                    </td>
                                    <td class="border px-2 text-right">
                                        {{ pct(s.win?.[t]) }}
                                    </td>
                                    <td class="border px-2 text-right">
                                        {{ pct(s.lose?.[t]) }}
                                    </td>
                                </template>
                            </tr>
                        </tbody>
                    </table>
                </div>
                <p v-if="g.others.length" class="mt-1">
                    Also at stake for:
                    <template v-for="(o, i) in g.others" :key="o.slug"
                        ><template v-if="i">; </template>
                        <Link
                            :href="`/${league.code}/${o.slug}`"
                            class="underline"
                            >{{ o.name }}</Link
                        >
                        ({{ TARGET_LABELS[o.swing.target] }}
                        {{ pointsWithError(o.swing) }}, roots for
                        {{ o.root_for?.name }})</template
                    >.
                </p>
            </section>
        </template>
        <p>
            <Link :href="`/${league.code}`" class="underline"
                >{{ league.name }} playoff odds</Link
            >
            ·
            <Link :href="`/${league.code}/scenarios`" class="underline"
                >This week's clinching scenarios</Link
            >
        </p>
    </SiteLayout>
</template>
