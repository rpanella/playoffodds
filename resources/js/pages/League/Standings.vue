<script setup lang="ts">
import { Head, Link } from '@inertiajs/vue3';
import { computed } from 'vue';
import SiteLayout from '@/layouts/SiteLayout.vue';
import { clinchLabel, record } from '@/lib/format';
import type { League, Meta, TeamRow } from '@/types/odds';

const props = defineProps<{
    league: League;
    meta: Meta | null;
    conferences: {
        name: string;
        divisions: { name: string; teams: TeamRow[] }[];
    }[];
}>();

const title = computed(() =>
    `${props.league.name} Standings ${props.meta?.season ?? ''}`.trim(),
);
const pctText = (p: number) => p.toFixed(3).replace(/^0/, '');
const diff = (t: TeamRow) =>
    t.standing.points_for === null || t.standing.points_against === null
        ? '–'
        : (t.standing.points_for - t.standing.points_against).toLocaleString(
              'en-US',
              { signDisplay: 'exceptZero' },
          );
</script>

<template>
    <Head :title="title">
        <meta
            name="description"
            :content="`${league.name} standings by division, with each team's seed if the season ended today and what it has clinched.`"
        />
    </Head>
    <SiteLayout :meta="meta">
        <h1 class="mb-2 text-xl font-bold">{{ title }}</h1>
        <p v-if="!meta">No standings yet.</p>
        <template v-else>
            <p class="mb-2">
                As of {{ meta.as_of }}, under the league's tiebreakers. "Seed
                now" is the seed if the season ended today; "Conf." ranks the
                conference the same way.
            </p>

            <section
                v-for="conf in conferences"
                :key="conf.name"
                class="mb-6 overflow-x-auto"
            >
                <h2 class="text-lg font-bold">{{ conf.name }}</h2>
                <table class="border-collapse">
                    <thead>
                        <tr>
                            <th class="border px-2 text-left">Team</th>
                            <th class="border px-2">Record</th>
                            <th class="border px-2">Pct</th>
                            <th class="border px-2">Division</th>
                            <th class="border px-2">Conference</th>
                            <th class="border px-2">Points for</th>
                            <th class="border px-2">Points against</th>
                            <th class="border px-2">Diff</th>
                            <th class="border px-2">Conf.</th>
                            <th class="border px-2">Seed now</th>
                            <th class="border px-2 text-left">Status</th>
                        </tr>
                    </thead>
                    <tbody
                        v-for="division in conf.divisions"
                        :key="division.name"
                    >
                        <tr>
                            <th
                                colspan="11"
                                class="border bg-gray-100 px-2 text-left"
                            >
                                {{ division.name }}
                            </th>
                        </tr>
                        <tr v-for="t in division.teams" :key="t.id">
                            <td class="border px-2">
                                <Link
                                    :href="`/${league.code}/${t.slug}`"
                                    class="underline"
                                    >{{ t.name }}</Link
                                >
                            </td>
                            <td class="border px-2 text-right">
                                {{ record(t.record) }}
                            </td>
                            <td class="border px-2 text-right">
                                {{ pctText(t.standing.win_pct) }}
                            </td>
                            <td class="border px-2 text-right">
                                {{
                                    t.standing.division_record
                                        ? record(t.standing.division_record)
                                        : '–'
                                }}
                            </td>
                            <td class="border px-2 text-right">
                                {{
                                    t.standing.conference_record
                                        ? record(t.standing.conference_record)
                                        : '–'
                                }}
                            </td>
                            <td class="border px-2 text-right">
                                {{ t.standing.points_for ?? '–' }}
                            </td>
                            <td class="border px-2 text-right">
                                {{ t.standing.points_against ?? '–' }}
                            </td>
                            <td class="border px-2 text-right">
                                {{ diff(t) }}
                            </td>
                            <td class="border px-2 text-right">
                                {{ t.standing.conference_rank }}
                            </td>
                            <td class="border px-2 text-right">
                                {{ t.seed_now ?? '–' }}
                            </td>
                            <td class="border px-2">
                                {{ clinchLabel(t.clinch) ?? '' }}
                            </td>
                        </tr>
                    </tbody>
                </table>
            </section>
            <p>
                <Link :href="`/${league.code}`" class="underline"
                    >Playoff odds</Link
                >;
                <Link :href="`/${league.code}/seeds`" class="underline"
                    >Seed probabilities</Link
                >
            </p>
        </template>
    </SiteLayout>
</template>
