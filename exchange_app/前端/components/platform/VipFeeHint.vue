<template>
  <view v-if="hint" class="vip-hint small">
    <text class="strong">VIP {{ hint.level }} · 净手续费返 {{ hint.percent }}%</text>
    <text v-if="hint.amounts" class="block">按一笔成交预计返还，{{ hint.amounts }}</text>
    <text class="tiny muted block">每笔按成交时等级和实收费另返至资金账户。</text>
  </view>
</template>
<script setup>
import { computed, shallowRef, watch } from 'vue'
import { token, request, profile } from '../../services/platform.js'
import { vipEstimate } from '../../utils/vip.js'
import { useChartVisibility } from '../chart/navigation.js'
const props = defineProps({ review: Object })
const visible = useChartVisibility(),
  reply = shallowRef(null)
const hint = computed(() => vipEstimate(reply.value, props.review?.owner, props.review, profile.value))
watch(
  [() => props.review, token, () => profile.value?.user?.id, visible],
  ([review, session, owner, shown], _, cleanup) => {
    reply.value = null
    if (!session || !shown || !review || review.owner !== owner) return
    let active = true,
      timer
    cleanup(() => {
      active = false
      clearTimeout(timer)
    })
    async function load() {
      const start = Date.now()
      try {
        const value = await request('/fees/vip/level')
        if (!active) return
        if (Date.now() - start < 10000) reply.value = value
      } catch {
        // Optional benefit. The standard fee and the full reserve remain visible.
      }
      if (active)
        timer = setTimeout(() => {
          reply.value = null
          load()
        }, 20000)
    }
    load()
  },
  { immediate: true, flush: 'sync' }
)
</script>
<style scoped>
.vip-hint {
  border-left: 3px solid #efbd10;
  background: #fff9e8;
  padding: 6px 9px;
  border-radius: 4px;
  line-height: 1.55;
  overflow-wrap: anywhere;
  margin: 6px 0;
}
</style>
