<template>
  <view class="stack guard-inbox">
    <view class="filter">
      <button
        v-for="(name, k) in filters"
        :key="k"
        class="chip"
        :class="{ picked: k === filter && !keyId }"
        @click="choose(k)"
      >
        {{ name }}
      </button>
    </view>
    <view v-if="keyId" class="row-between small"
      ><text>流水关联的通知</text><button class="text-btn" @click="choose('all')">显示全部</button></view
    >
    <text class="small muted" v-if="settings">按仓位单独设置，平仓自动结束。账户冻结或封禁会撤销授权。</text>
    <text v-if="error || fault" class="small warning-text" role="alert">{{ error || fault }}</text>
    <template v-if="!items.length && !error">
      <text class="empty muted small">{{
        busy
          ? '正在核对记录…'
          : keyId
            ? '没有找到这笔回执'
            : settings
              ? '暂无设置。可在合约持仓中选择「合约保护」。'
              : filter === 'new'
                ? '没有未读的合约通知'
                : '暂无合约保护通知'
      }}</text>
    </template>
    <view v-for="r in items" :key="r.id" class="guard-row stack">
      <view class="row-between">
        <text class="strong"
          >{{ r.symbol }}/USDT · {{ guardSide(r) }} {{ r.leverage ? r.leverage + '×' : '' }}</text
        >
        <text
          class="tiny"
          :class="settings ? (r.active ? 'active' : 'muted') : r.read ? 'muted' : 'unread'"
          >{{ settings ? ruleStatus(r) : r.read ? '已读' : '未读' }}</text
        >
      </view>
      <template v-if="settings">
        <view class="row-between small"
          ><text>{{ guardModes[r.mode] }}</text
          ><text>{{ date(r.createdMs) }}</text></view
        >
        <template v-if="r.mode === 'auto'">
          <text class="small">累计上限 {{ r.cap }} · 保留 {{ r.keepFree }} USDT</text>
          <text class="small muted">设置时已用 {{ r.usedAtChange }} · 本仓累计 {{ r.spent }} USDT</text>
        </template>
        <text v-if="r.revokedMs" class="small muted">撤销于 {{ date(r.revokedMs) }}</text>
        <text class="tiny muted" selectable>仓位 {{ r.contract }}</text>
        <button
          class="text-btn"
          v-if="r.lotState === 'open'"
          @click="livePage('guard', { order: r.contract })"
        >
          查看当前设置 ›
        </button>
      </template>
      <template v-else>
        <view class="row-between small"
          ><text class="status" :class="{ down: r.state !== 'added' }">{{ guardStates[r.state] }}</text>
          <text class="strong">{{ r.amount === '0' ? '未追加' : '+' + r.amount + ' USDT' }}</text>
        </view>
        <text class="small"
          >标记价 {{ r.mark }} · 保证金率
          {{ r.ratioPercent === null ? '权益耗尽' : r.ratioPercent + '%' }}</text
        >
        <view class="row-between"
          ><text class="tiny muted">{{ date(r.markAt) }} 北京时间</text>
          <button class="text-btn guard-detail" @click="toggle(r)">
            {{ expanded === r.id ? '收起' : '查看回执' }}
          </button>
        </view>
        <view class="proof stack" v-if="expanded === r.id">
          <text>{{ guardModes[r.mode] }} · 持仓 {{ r.quantity }} {{ r.symbol }} · 开仓 {{ r.entry }}</text>
          <text>触发时权益 {{ r.equity }} · 维持保证金 {{ r.maintenance }}</text>
          <text>本仓保证金 {{ r.marginBefore }} → {{ r.marginAfter }} USDT</text>
          <text>本方强平价 {{ r.triggerBefore || '—' }} → {{ r.triggerAfter || '—' }}</text>
          <template v-if="r.mode === 'auto'">
            <text>可用余额 {{ r.freeBefore }} → {{ r.freeAfter }} USDT</text>
            <text>累计上限 {{ r.cap }} · 保留 {{ r.keepFree }} USDT</text>
            <text>当时已用 {{ r.spent }} · 剩余 {{ r.remaining }} USDT</text>
          </template>
          <text v-if="r.movement" selectable>合约资金流水 #{{ r.movement }}</text>
          <view v-else-if="r.state !== 'warning'" class="row-between">
            <text class="down">本次未追加保证金</text>
            <button class="text-btn" @click="livePage('orders',{section:'liquidations'})">查看强平记录 ›</button>
          </view>
          <text class="tiny muted" selectable>仓位 {{ r.contract }}</text>
          <text class="tiny muted" selectable>回执 {{ r.id }}</text>
          <view class="row-between">
            <button class="text-btn" @click="livePage('guardChart', { order: r.id })">查看触线 K 线</button>
            <button class="text-btn" @click="contactReceipt({ type: 'position_guard', id: r.id })">
              咨询此回执
            </button>
          </view>
        </view>
        <button v-if="!r.read && filter === 'new'" class="text-btn" @click="mark(r)">标为已读</button>
      </template>
    </view>
    <view class="row-between">
      <button class="chip" @click="read" :disabled="busy">刷新记录</button>
      <button v-if="trail.length" class="chip" :disabled="busy" @click="back">上一页</button>
      <button v-if="next" class="chip" :disabled="busy" @click="forward">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { ref, computed, watch } from 'vue'
import {
  request,
  command,
  token,
  profile,
  refresh,
  livePage,
  contactReceipt
} from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { chartDate } from '../../utils/chart.js'
import { guardModes, guardSide, guardStates, validPage } from '../../utils/positionGuard.js'
const props = defineProps({ reference: String })
const date = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
const ruleStatus = (r) =>
  r.revokedMs
    ? '已撤销'
    : r.active
      ? '生效中'
      : r.mode === 'off'
        ? '已关闭'
        : r.lotState === 'open'
          ? '已更改'
          : '已平仓'
const filters = { all: '全部通知', new: '未读', active: '生效中', rules: '设置记录' }
const keyId = ref(props.reference || ''),
  filter = ref('all'),
  expanded = ref(''),
  fault = ref(''),
  working = ref('')
const visible = useChartVisibility(),
  owner = computed(() => profile.value?.user.id)
const settings = computed(() => ['active', 'rules'].includes(filter.value))
const scope = computed(() =>
  !visible.value || !owner.value
    ? ''
    : '/positions/guard/' +
      (settings.value ? 'settings' : 'history') +
      (keyId.value
        ? '?id=' + encodeURIComponent(keyId.value)
        : filter.value === 'new'
          ? '?unread=true'
          : filter.value === 'active'
            ? '?active=true'
            : '')
)
const { items, busy, read, error, trail, next, back, forward } = useExitPages(scope, {
  token,
  request,
  interval: 7000,
  revision: computed(() => profile.value?.accountStream?.cursor?.risk),
  validate: (r) =>
    validPage(r, owner.value, {
      reference: keyId.value,
      settings: settings.value,
      active: filter.value === 'active',
      unread: filter.value === 'new'
    })
})
function choose(k) {
  keyId.value = ''
  filter.value = k
}
watch([scope, token, owner, trail], () => {
  expanded.value = ''
  fault.value = ''
  working.value = ''
})
function toggle(r) {
  if (expanded.value === r.id) {
    expanded.value = ''
    return
  }
  expanded.value = r.id
  if (!r.read && filter.value !== 'new') mark(r)
}
async function mark(r) {
  if (working.value || r.owner !== owner.value) return
  const session = token.value
  working.value = r.id
  fault.value = ''
  try {
    const a = await command({ kind: 'read_position_guard', id: r.id })
    if (session !== token.value || working.value !== r.id) return
    if (a.owner !== owner.value || a.id !== r.id || a.seq !== r.seq) throw Error('通知已读回执不符')
    await Promise.all([read(), refresh(false)])
  } catch (e) {
    if (token.value === session && working.value === r.id) fault.value = e.message
  } finally {
    if (session === token.value && working.value === r.id) working.value = ''
  }
}
</script>
<style scoped>
.guard-inbox {
  gap: 10px;
  overflow-wrap: anywhere;
}
.filter {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}
.filter .chip {
  padding: 6px 10px;
  font-size: 12px;
}
.filter .picked {
  color: #202630;
  background: #fff1bf;
  font-weight: 600;
}
.empty {
  padding: 26px 4px;
  text-align: center;
}
.guard-row,
.proof {
  gap: 8px;
}
.guard-row {
  border-bottom: 1px solid #eef0f3;
  padding: 10px 0 13px;
}
.guard-row .text-btn {
  font-size: 12px;
  align-self: flex-start;
  line-height: 1.5;
}
.unread {
  color: #b26a00;
  font-weight: 600;
}
.active {
  color: #087758;
}
.proof {
  font-size: 12px;
  line-height: 1.45;
  background: #f6f7f9;
  border-radius: 6px;
  padding: 11px;
}
</style>
