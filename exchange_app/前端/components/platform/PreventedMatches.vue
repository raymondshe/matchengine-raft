<template>
  <view class="stp-records">
    <view v-for="e in items" :key="e.id" class="stp-record">
      <view class="row-between"
        ><text class="strong">{{ e.symbol }}/USDT · {{ preventionNames[e.mode] }}</text
        ><text class="tiny muted">#{{ e.seq }}</text></view
      >
      <text class="small block"
        >{{ chartDate(e.createdMs, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS') }} 北京时间</text
      >
      <text class="small block">相遇价 {{ e.price }} USDT · 相遇数量 {{ e.overlap }} {{ e.symbol }}</text>
      <view v-for="role in roles" :key="role.key" class="stp-leg">
        <text class="strong"
          >{{ role.label }} · {{ walletName(e[role.key].wallet) }} ·
          {{ e[role.key].side === 'buy' ? '买入' : '卖出' }}</text
        >
        <text class="small block"
          >到期 {{ e[role.key].prevented }} · 处理后余量 {{ e[role.key].after }} {{ e.symbol }}</text
        >
        <text class="small block"
          >解冻 {{ e[role.key].released }} {{ e[role.key].asset
          }}<template v-if="e[role.key].loanReceipt">
            · 已还 {{ e[role.key].repaid }} {{ e[role.key].asset }}</template
          ></text
        >
        <text class="tiny muted block" selectable>{{ e[role.key].id }}</text>
      </view>
      <button class="text-btn stp-chart-link" @click="livePage('preventionChart', { order: e.id })">
        回看防护时刻 K 线
      </button>
      <text v-if="e.oco" class="small block">同组条件另外解冻 {{ e.oco.released }} {{ e.maker.asset }}</text>
      <text v-if="e.oco?.repaid!=null" class="small block" selectable>其中归还借款 {{ e.oco.repaid }} {{ e.maker.asset }}{{ e.oco.loanReceipt?' · '+e.oco.loanReceipt:'' }}</text>
    </view>
    <text v-if="!busy && !error && !items.length" class="small muted">暂无自成交保护记录</text>
    <text v-if="error" class="small down">{{ error }}</text>
    <view class="actions"
      ><button v-if="trail.length" class="chip" @click="back">上一页</button
      ><button class="chip" :disabled="busy" @click="read">刷新保护记录</button
      ><button v-if="next" class="chip" @click="forward">下一页</button></view
    >
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { profile, request, token, walletName, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { chartDate } from '../../utils/chart.js'
import { preventionNames, validPrevention } from '../../utils/selfTrade.js'
const p = defineProps({ order: { type: String, default: '' } })
const roles = [
  { key: 'taker', label: '新单' },
  { key: 'maker', label: '原挂单' }
]
const visible = useChartVisibility()
const path = computed(() =>
  visible.value && profile.value?.user?.id
    ? '/orders/prevented-matches' + (p.order ? '?order=' + encodeURIComponent(p.order) : '')
    : ''
)
const { items, busy, error, trail, next, back, forward, read } = useExitPages(path, {
  request,
  token,
  validate: (r) =>
    r.owner === profile.value?.user?.id &&
    r.scope === 'mine' &&
    r.order === (p.order || null) &&
    r.items.every((e) => validPrevention(e, r.owner, p.order))
})
</script>
<style scoped>
.stp-record {
  padding: 12px 0;
  border-bottom: 1px solid var(--line);
}
.stp-leg {
  padding: 7px 10px;
  margin: 6px 0;
  background: #f6f7f8;
  border-radius: 6px;
  font-size: 12px;
}
.stp-records {
  overflow-wrap: anywhere;
}
.stp-record .tiny {
  font-size: 10px;
}
</style>
