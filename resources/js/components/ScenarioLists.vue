<script setup lang="ts">
import type { ScenarioList } from '@/types/odds';

defineProps<{ lists: ScenarioList[] }>();
</script>

<template>
    <div>
        <div
            v-for="list in lists"
            :key="`${list.team.slug}-${list.target}-${list.outcome}`"
            class="mb-3"
        >
            <p v-if="!list.alternatives.length">
                Whether the {{ list.team.short_name }} can {{ list.can }} this
                week couldn't be worked out in time.
            </p>
            <p v-else>
                The {{ list.team.short_name }} {{ list.heading }} with:
                <em v-if="!list.complete"
                    >(not a complete list: there may be other ways)</em
                >
            </p>
            <ol v-if="list.alternatives.length" class="ml-6 list-decimal">
                <li v-for="(alt, i) in list.alternatives" :key="i">
                    <template v-if="alt.length === 0"
                        >any results this week</template
                    >
                    <template v-for="(c, j) in alt" :key="j"
                        ><span v-if="j > 0"> + </span
                        ><span :title="c.game"
                            >{{ c.text
                            }}<template v-if="c.carried">
                                ({{ c.game }})</template
                            ></span
                        ></template
                    >
                </li>
            </ol>
            <p v-if="list.more > 0" class="ml-6">
                and {{ list.more.toLocaleString('en-US') }} more
                {{ list.more === 1 ? 'way' : 'ways' }}
            </p>
        </div>
    </div>
</template>
