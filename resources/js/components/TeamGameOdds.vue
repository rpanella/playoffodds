<script setup lang="ts">
import { Link } from '@inertiajs/vue3';
import { pct } from '@/lib/format';
import { pointsWithError, TARGET_LABELS } from '@/types/gameOdds';
import type {
    GameEffect,
    GameInfo,
    Swing,
    TeamGameOdds,
} from '@/types/gameOdds';

defineProps<{
    leagueCode: string;
    teamName: string;
    odds: NonNullable<TeamGameOdds>;
}>();

const matchup = (g: GameInfo) =>
    `${g.away_team.abbreviation} ${g.neutral ? 'vs' : '@'} ${g.home_team.abbreviation}`;
const where = (g: { at_home: boolean; neutral: boolean }) =>
    g.neutral ? 'vs (neutral)' : g.at_home ? 'vs' : '@';
type Measured = GameEffect & { swing: Swing };
/** The team's odds at the game's key target if each side wins, away first. */
const sideOdds = (g: Measured) => [
    g.if_away?.[g.swing.target],
    g.if_home?.[g.swing.target],
];
const mattering = (games: GameEffect[]) =>
    games.filter((g): g is Measured => g.swing?.matters === true);
/** Measured, and under a point or within the noise. */
const negligible = (games: GameEffect[]) =>
    games.filter((g) => g.swing !== null && !g.swing.matters);
/** Too few simulations with one of the results to say anything. */
const unmeasured = (games: GameEffect[]) =>
    games.filter((g) => g.swing === null);
</script>

<template>
    <div>
        <h2 class="text-lg font-bold">
            Who to root for this week<span v-if="odds.week">
                (week {{ odds.week }})</span
            >
        </h2>
        <p class="mb-1">
            Every game this week by how much it moves the {{ teamName }}' odds,
            for whichever of playoffs, division or No. 1 seed it moves
            most<template v-if="odds.rooting.some((g) => g.forced)"
                >, each game played both ways on the same simulated
                seasons</template
            >.
        </p>
        <table
            v-if="mattering(odds.rooting).length"
            class="mb-1 border-collapse"
        >
            <thead>
                <tr>
                    <th class="border px-2 text-left">Game</th>
                    <th class="border px-2 text-left">Root for</th>
                    <th class="border px-2">Odds</th>
                    <th class="border px-2">If away wins</th>
                    <th class="border px-2">If home wins</th>
                    <th class="border px-2">Swing</th>
                </tr>
            </thead>
            <tbody>
                <tr v-for="g in mattering(odds.rooting)" :key="g.id">
                    <td class="border px-2">
                        {{ matchup(g) }}
                        <span class="text-gray-600">{{ g.kickoff }}</span>
                    </td>
                    <td class="border px-2">
                        <strong v-if="g.own">Win</strong>
                        <Link
                            v-else-if="g.root_for"
                            :href="`/${leagueCode}/${g.root_for.slug}`"
                            class="underline"
                            >{{ g.root_for.name }}</Link
                        >
                    </td>
                    <td class="border px-2">
                        {{ TARGET_LABELS[g.swing.target] }}
                    </td>
                    <td
                        v-for="(p, i) in sideOdds(g)"
                        :key="i"
                        class="border px-2 text-right"
                    >
                        {{ pct(p) }}
                    </td>
                    <td class="border px-2 text-right">
                        {{ pointsWithError(g.swing) }}
                    </td>
                </tr>
            </tbody>
        </table>
        <p v-if="negligible(odds.rooting).length">
            Barely matters (under a point, or within the simulations' noise):
            {{ negligible(odds.rooting).map(matchup).join(', ') }}.
        </p>
        <p v-if="unmeasured(odds.rooting).length">
            Too few simulations with one of the results to say:
            {{ unmeasured(odds.rooting).map(matchup).join(', ') }}.
        </p>
        <div class="mb-4" />

        <h2 class="text-lg font-bold">What each game left is worth</h2>
        <p class="mb-1">
            The {{ teamName }}' odds if they win or lose each remaining game, as
            things stand today.
        </p>
        <div class="mb-4 overflow-x-auto">
            <table class="border-collapse">
                <thead>
                    <tr>
                        <th class="border px-2" rowspan="2">Week</th>
                        <th class="border px-2 text-left" rowspan="2">
                            Opponent
                        </th>
                        <th class="border px-2" rowspan="2">Win chance</th>
                        <th class="border px-2" colspan="2">Playoffs</th>
                        <th class="border px-2" colspan="2">Division</th>
                        <th class="border px-2" colspan="2">No. 1 seed</th>
                        <th class="border px-2" rowspan="2">Swing</th>
                    </tr>
                    <tr>
                        <template v-for="t in 3" :key="t">
                            <th class="border px-2 font-normal">Win</th>
                            <th class="border px-2 font-normal">Lose</th>
                        </template>
                    </tr>
                </thead>
                <tbody>
                    <tr v-for="g in odds.schedule" :key="g.id">
                        <td class="border px-2 text-right">{{ g.week }}</td>
                        <td class="border px-2">
                            {{ where(g) }}
                            <Link
                                :href="`/${leagueCode}/${g.opponent.slug}`"
                                class="underline"
                                >{{ g.opponent.name }}</Link
                            >
                        </td>
                        <td class="border px-2 text-right">
                            {{ pct(g.p_win) }}
                        </td>
                        <template
                            v-for="t in [
                                'playoffs',
                                'division',
                                'top_seed',
                            ] as const"
                            :key="t"
                        >
                            <td class="border px-2 text-right">
                                {{ pct(g.win?.[t]) }}
                            </td>
                            <td class="border px-2 text-right">
                                {{ pct(g.lose?.[t]) }}
                            </td>
                        </template>
                        <td class="border px-2 text-right">
                            <template v-if="g.swing?.matters"
                                >{{ pointsWithError(g.swing) }}
                                {{ TARGET_LABELS[g.swing.target] }}</template
                            >
                            <span v-else-if="g.swing" class="text-gray-600"
                                >barely matters</span
                            >
                            <span v-else class="text-gray-600"
                                >too few simulations</span
                            >
                        </td>
                    </tr>
                </tbody>
            </table>
        </div>

        <template v-if="odds.others.length">
            <h2 class="text-lg font-bold">Other big games after this week</h2>
            <table class="mb-4 border-collapse">
                <thead>
                    <tr>
                        <th class="border px-2">Week</th>
                        <th class="border px-2 text-left">Game</th>
                        <th class="border px-2 text-left">Root for</th>
                        <th class="border px-2">Swing</th>
                    </tr>
                </thead>
                <tbody>
                    <tr v-for="g in odds.others" :key="g.id">
                        <td class="border px-2 text-right">{{ g.week }}</td>
                        <td class="border px-2">{{ matchup(g) }}</td>
                        <td class="border px-2">
                            <Link
                                v-if="g.root_for"
                                :href="`/${leagueCode}/${g.root_for.slug}`"
                                class="underline"
                                >{{ g.root_for.name }}</Link
                            >
                        </td>
                        <td class="border px-2 text-right">
                            {{ pointsWithError(g.swing) }}
                            {{ TARGET_LABELS[g.swing.target] }}
                        </td>
                    </tr>
                </tbody>
            </table>
        </template>
    </div>
</template>
