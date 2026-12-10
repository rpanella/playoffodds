<script setup lang="ts">
import { Head, Link } from '@inertiajs/vue3';
import { computed } from 'vue';
import ScenarioLists from '@/components/ScenarioLists.vue';
import SiteLayout from '@/layouts/SiteLayout.vue';
import { carriedGames } from '@/lib/format';
import type { League, Meta, Scenarios } from '@/types/odds';

const props = defineProps<{
    league: League;
    meta: Meta | null;
    scenarios: Scenarios;
}>();

const title = computed(() =>
    `${props.league.name} Clinching Scenarios ${props.meta?.season ?? ''}`.trim(),
);
const carriedText = computed(() =>
    carriedGames(props.scenarios?.carried ?? []),
);
const conferences = computed(() => {
    const out: Record<string, NonNullable<Scenarios>['lists']> = {};
    for (const list of props.scenarios?.lists ?? []) {
        (out[list.team.conference] ??= []).push(list);
    }
    return out;
});
</script>

<template>
    <Head :title="title">
        <meta
            name="description"
            :content="`How each ${league.name} team can clinch a playoff spot, its division or the No. 1 seed this week, or be eliminated.`"
        />
    </Head>
    <SiteLayout :meta="meta">
        <h1 class="mb-2 text-xl font-bold">{{ title }}</h1>
        <p v-if="!meta">No odds yet.</p>
        <p v-else-if="!scenarios">
            The scenarios for the latest results are being worked out.
        </p>
        <p v-else-if="scenarios.week === null">The regular season is over.</p>
        <template v-else>
            <p class="mb-2">
                Week {{ scenarios.week
                }}<template v-if="scenarios.carried.length">
                    (with {{ carriedText }})</template
                >: the ways this week's results can clinch a playoff spot, a
                division or the No. 1 seed, or end a team's chances, whatever
                happens after this week. Each line is one way; all of its
                results must happen. A list shows up to
                {{ scenarios.ways }} ways and says how many more there are.
            </p>
            <p v-if="!scenarios.lists.length">
                No team can clinch or be eliminated this week.
            </p>
            <section
                v-for="(lists, conf) in conferences"
                :key="conf"
                class="mb-6"
            >
                <h2 class="text-lg font-bold">{{ conf }}</h2>
                <ScenarioLists :lists="lists" />
            </section>
        </template>
        <p>
            <Link :href="`/${league.code}`" class="underline"
                >{{ league.name }} playoff odds</Link
            >
        </p>
    </SiteLayout>
</template>
