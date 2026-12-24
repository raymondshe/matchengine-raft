<template>
  <button class="protection-hint" @click="livePage('outbound', { asset: asset || 'USDT' })">
    <Icon name="shield" :size="16" />
    <text class="hint-title">转出保护</text>
    <text class="hint-detail">{{ message }}</text>
    <Icon name="right" :size="13" />
  </button>
</template>
<script setup>
import { computed } from 'vue'
import Icon from '../Icon.vue'
import { token, request, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { validSummary, root, time } from '../../utils/outbound.js'
const props = defineProps({ owner: String, asset: String })
const visible = useChartVisibility()
const scope = computed(() =>
  visible.value && props.owner ? root + '?uid=' + encodeURIComponent(props.owner) : ''
)
const { page, error } = useExitPages(scope, {
  token,
  request,
  interval: 30000,
  validate: (r) => r.owner === props.owner && validSummary(r.summary, props.owner, r.serverNow)
})
const message = computed(() => {
  const s = page.value?.summary
  if (error.value) return '前往核对限额'
  if (!s) return '查看限额'
  if (s.lockedUntil) return '锁定至 ' + time(s.lockedUntil).slice(5, 16) + ' 北京'
  const coin = s.assets.find((a) => a.asset === props.asset)
  if (coin?.remaining != null) return '剩余 ' + coin.remaining + ' ' + coin.asset
  const count = s.assets.filter((a) => a.limit !== null).length
  return !props.asset && count ? count + ' 个币种已设限额' : '设置 24 小时限额'
})
</script>
<style scoped>
.protection-hint {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  text-align: left;
  border-radius: 6px;
  margin: 6px 0 9px;
  padding: 10px 8px;
  background: #f7f8fa;
  color: #22272f;
  font-size: 12px;
  line-height: 1.4;
}
.hint-title {
  flex: none;
  font-weight: 600;
}
.hint-detail {
  margin-left: auto;
  text-align: right;
  color: #606976;
  overflow-wrap: anywhere;
  min-width: 0;
}
</style>
