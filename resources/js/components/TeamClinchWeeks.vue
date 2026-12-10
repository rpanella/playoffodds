<script setup lang="ts">
import { computed } from 'vue';
import { CLINCH_WEEK_LABELS, wholePct } from '@/types/clinchWeeks';
import type { ClinchWeekTarget, TeamClinchWeeks } from '@/types/clinchWeeks';

const props = defineProps<{
    teamName: string;
    clinch: NonNullable<TeamClinchWeeks>;
}>();

const weeks = computed(
    () => props.clinch.targets[0]?.weeks.map((w) => w.week) ?? [],
);
const DONE: Record<ClinchWeekTarget, string> = {
    playoffs: 'clinched a playoff spot',
    division: 'clinched the division',
    top_seed: 'clinched the No. 1 seed',
    eliminated: 'been eliminated from the playoffs',
};
</script>

<template>
    <div>
        <h2 class="text-lg font-bold">When they clinch</h2>
        <p class="mb-1">
            In {{ clinch.sims.toLocaleString() }} simulated seasons, the chance
            the {{ teamName }} first clinch each in that week's games, and have
            it by the end of that week. What's already clinched or known to be
            out of reach isn't listed.<template v-if="clinch.as_of">
                As of {{ clinch.as_of }}; the odds have updated since.</template
            >
        </p>
        <p
            v-if="
                !clinch.targets.length &&
                !clinch.unseen.length &&
                !clinch.unknown.length
            "
            class="mb-4"
        >
            Nothing left to clinch or lose.
        </p>
        <p v-if="clinch.already.length" class="mb-1">
            The {{ teamName }} have already
            {{ clinch.already.map((t) => DONE[t]).join(' and ') }}, as this
            table's own check proved; the clinching status above shows it once
            its check confirms it.
        </p>
        <p v-if="clinch.unknown.length" class="mb-1">
            Whether these are already settled couldn't be worked out in time, so
            they aren't shown:
            {{
                clinch.unknown
                    .map((t) => CLINCH_WEEK_LABELS[t].toLowerCase())
                    .join('; ')
            }}.
        </p>
        <p v-if="clinch.late" class="mb-1">
            A few proofs ran out of time, so a few chances may sit a week or
            more late.
        </p>
        <p v-if="clinch.unseen.length" class="mb-1">
            In none of the simulated seasons<template v-if="!clinch.statuses">
                (some may already be out of reach)</template
            >:
            {{
                clinch.unseen
                    .map((t) => CLINCH_WEEK_LABELS[t].toLowerCase())
                    .join('; ')
            }}.
        </p>
        <div v-if="clinch.targets.length" class="mb-4 overflow-x-auto">
            <table class="border-collapse">
                <thead>
                    <tr>
                        <th class="border px-2"></th>
                        <th
                            v-for="w in weeks"
                            :key="w"
                            class="border px-2 font-normal"
                        >
                            Week {{ w }}
                        </th>
                        <th class="border px-2 font-normal">In all</th>
                    </tr>
                </thead>
                <tbody>
                    <template v-for="t in clinch.targets" :key="t.target">
                        <tr>
                            <th class="border px-2 text-left font-normal">
                                {{ CLINCH_WEEK_LABELS[t.target] }}, that week
                            </th>
                            <td
                                v-for="w in t.weeks"
                                :key="w.week"
                                class="border px-2 text-right"
                            >
                                {{ wholePct(w.p) }}
                            </td>
                            <td class="border px-2 text-right" rowspan="2">
                                {{ wholePct(t.total) }}
                            </td>
                        </tr>
                        <tr>
                            <th
                                class="border px-2 text-left font-normal text-gray-600"
                            >
                                by then
                            </th>
                            <td
                                v-for="w in t.weeks"
                                :key="w.week"
                                class="border px-2 text-right text-gray-600"
                            >
                                {{ wholePct(w.by) }}
                            </td>
                        </tr>
                    </template>
                </tbody>
            </table>
        </div>
    </div>
</template>
