<template>
  <view class="panel pad alerts-center">
    <view class="tabs main-alert-tabs">
      <button v-for="(label,id) in categories" :key="id" :class="['tab','alerts-'+id,{on: category===id}]"
        :aria-pressed="category===id" @click="tab=id">
        {{label}}<text v-if="badges[id]" class="notice-pin" aria-label="有未读通知" />
      </button>
    </view>
    <AccountNotices v-if="category==='funds' || category==='trades'" :key="tab" :lane="tab" :owner="profile.user.id" />
    <MarginCallInbox v-else-if="tab==='margin'" />
    <PositionGuardInbox v-else-if="tab==='guard'" :reference="p.reference" />
    <template v-else>
    <view class="row gap8 alert-subtabs">
      <button v-for="(label,id) in priceTabs" :key="id" :class="['chip',{on:tab===id}]" @click="tab=id">{{label}}</button>
    </view>
    <view class="row-between small">
      <text>{{ filter ? alertSources[source] + ' · ' + symbol : '全部交易对' }}</text>
      <button v-if="filter" class="text-btn" @click="filter = false">显示全部</button>
      <button
        v-if="tab === 'events' && page?.unread && !trail.length && items.length && !filter"
        class="text-btn"
        @click="clearUnread"
      >
        全部已读
      </button>
    </view>
    <view v-for="r in items" :key="r.seq" class="alert-row">
      <view class="row-between"
        ><text class="strong">{{ r.symbol }}</text
        ><text class="small">{{
          tab === 'events' ? (r.read ? '已读' : '未读') : alertStates[r.state]
        }}</text></view
      >
      <text class="small"
        >{{ alertConditionText(r) }} · {{ alertSources[r.source] }} · {{ periodName[r.interval] }}</text
      >
      <template v-if="tab === 'events'">
        <text class="small numeric"
          >触发价 {{ r.price }} {{ alertQuoteUnit(r.symbol) }} · {{ date(r.atMs) }}</text
        >
        <button class="text-btn" @click="review(r)">查看触发 K 线</button>
      </template>
      <template v-else>
        <text class="tiny muted"
          >{{ alertFrequencies[r.frequency] }} · 已触发 {{ r.fireCount }} 次 · 到期
          {{ date(r.expiresMs) }}</text
        >
        <button v-if="r.state === 'active'" class="text-btn" :disabled="working" @click="cancel(r)">
          {{ pending === r.id ? '确认取消' : '取消提醒' }}
        </button>
      </template>
    </view>
    <text v-if="!items.length && !error" class="small muted">{{ busy ? '正在读取…' : '暂无记录' }}</text>
    <text v-if="error || actionError" class="down small">{{ error || actionError }}</text>
    <view class="row-between">
      <button class="chip" :disabled="busy" @click="read">刷新</button>
      <button v-if="trail.length" class="chip" :disabled="busy" @click="back">上一页</button>
      <button v-if="next" class="chip" :disabled="busy" @click="forward">下一页</button>
    </view>
    </template>
  </view>
</template>
<script setup>
import AccountNotices from './AccountNotices.vue'
import {showUnread} from '../../utils/noticeState.js'
import PositionGuardInbox from './PositionGuardInbox.vue'
import MarginCallInbox from './MarginCallInbox.vue'
import { computed, ref, watch } from 'vue'
import { request, token, profile, refresh, command, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import {
  validRule,
  validAlertEvent,
  alertSources,
  alertStates,
  alertConditionText,
  alertFrequencies,
  alertQuoteUnit
} from '../../utils/priceAlerts.js'
import { periodName, chartDate } from '../../utils/chart.js'
const p = defineProps({ section: String, source: String, symbol: String, reference:String })
const priceTabs = { events:'行情触发', active:'监测中', history:'已结束' }
const tabs={...priceTabs,margin:'逐仓风险',guard:'合约保护',funds:'资金',trades:'成交'}
const badges=computed(()=>{
  const r=profile.value,s=r?.accountStream?.notices
  return {events:r?.alertUnread,margin:r?.marginCallUnread,guard:r?.positionGuardUnread,funds:showUnread(s?.funds),trades:showUnread(s?.trades)}
})
const categories=computed(()=>profile.value?.accountStream?.notices ?
  {funds:'资金',trades:'成交',events:'行情',margin:'逐仓风险',guard:'合约保护'} :
  {events:'行情',margin:'逐仓风险',guard:'合约保护'})
const category=computed(()=>Object.prototype.hasOwnProperty.call(priceTabs,tab.value)?'events':tab.value)
const tab = ref(Object.prototype.hasOwnProperty.call(tabs, p.section) ? p.section : 'events'),
  filter = ref(!!alertSources[p.source] && !!p.symbol)
const date = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
const visible = useChartVisibility(),
  pending = ref(''),
  actionError = ref(''),
  working = ref(false)
const path = computed(() =>
  visible.value
    && category.value==='events' ? (tab.value === 'events' ? '/price-alerts/events?' : '/price-alerts?state=' + tab.value + '&') +
      (filter.value
        ? 'source=' + encodeURIComponent(p.source) + '&symbol=' + encodeURIComponent(p.symbol)
        : '')
    : ''
)
const { page, items, busy, error, next, trail, back, forward, read } = useExitPages(path, {
  request,
  token,
  interval: 5000,
  validate: (r) =>
    r.owner === profile.value?.user.id && r.items.every(tab.value === 'events' ? validAlertEvent : validRule)
})
watch([path, token], () => {
  pending.value = ''
  actionError.value = ''
})
async function act(body) {
  if (working.value) return false
  const session = token.value
  working.value = true
  actionError.value = ''
  try {
    await command(body)
    if (session !== token.value) return false
    await Promise.all([read(), refresh(false)])
    return true
  } catch (e) {
    if (session === token.value) actionError.value = e.message
    return false
  } finally {
    working.value = false
  }
}
async function cancel(r) {
  if (pending.value !== r.id) {
    pending.value = r.id
    return
  }
  await act({ kind: 'cancel_price_alert', id: r.id })
  pending.value = ''
}
function clearUnread() {
  if (items.value[0]) act({ kind: 'read_price_alerts', through: items.value[0].seq })
}
async function review(r) {
  if (r.read || (await act({ kind: 'read_price_alert', seq: r.seq })))
    livePage('alertReview', { order: r.seq })
}
</script>
<style scoped>
.alerts-center .tabs{display:flex;gap:5px;justify-content:space-between;flex-wrap:nowrap}
.alerts-center .main-alert-tabs .tab{position:relative;overflow:visible;padding:9px 2px;font-size:14px}
.notice-pin{display:block;position:absolute;background:#ef4444;width:6px;height:6px;top:4px;right:-2px;border-radius:50%}
.alert-subtabs{margin:2px 0 4px}
@media(max-width:367px){.alerts-center .main-alert-tabs .tab{font-size:12px}}
.alerts-center{grid-template-columns:minmax(0,1fr)}
.alerts-center .tab{padding:8px 1px;font-size:12px;flex:none;white-space:nowrap}
.alerts-center,
.alert-row {
  display: grid;
  gap: 8px;
}
.alert-row {
  padding: 12px 0;
  border-bottom: 1px solid var(--line);
}
.alert-row .text-btn {
  justify-self: end;
}
.alert-row text {
  overflow-wrap: anywhere;
}
</style>
