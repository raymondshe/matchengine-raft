<template>
  <view class="panel pad convert-records">
    <view class="section-head"
      ><text class="h3">{{ planFilter ? '本计划记录' : '我的兑换' }}</text
      ><button v-if="planFilter" class="text-btn" @click="planFilter = ''">全部记录</button></view
    >
    <view class="tabs"
      ><button
        v-for="t in ['流水', '计划']"
        :key="t"
        class="tab"
        :class="{ on: tab === t }"
        @click="showTab(t)"
      >
        {{ t }}
      </button></view
    >
    <view v-for="r in items" :key="r.seq || r.id" class="convert-record">
      <template v-if="tab === '计划'">
        <view class="row-between"
          ><text class="strong">{{ modes[r.mode] }}兑换 · {{ r.pair.from }} → {{ r.pair.to }}</text
          ><text class="small">{{ states[r.state] }}</text></view
        >
        <text class="small"
          >支付 {{ r.quantity }} {{ r.pair.from
          }}{{
            r.mode === 'limit' ? ' · 最低到账 ' + r.minimum + ' ' + r.pair.to : ' · ' + cadences[r.cadence]
          }}</text
        >
        <text class="tiny muted" v-if="r.state === 'active'"
          >{{ r.mode === 'limit' ? '有效至' : '下期' }} {{ time(r.dueMs) }}</text
        >
        <text class="small" v-if="reasons[r.reason]">{{ reasons[r.reason] }}</text>
        <view class="actions"
          ><button class="chip" @click="showTab('流水', r.id)">查看计划记录</button>
          <button
            v-if="['active', 'paused'].includes(r.state)"
            class="chip"
            @click="$emit('manage', r, 'cancel')"
          >
            取消计划
          </button>
          <button v-if="r.state === 'paused'" class="chip" @click="$emit('manage', r, 'resume')">
            恢复定期兑换
          </button></view
        >
      </template>
      <template v-else>
        <view class="row-between"
          ><text class="strong">{{ r.smallBatch?'小额兑换':modes[r.mode] }} · {{ actions[r.action] }}</text
          ><text class="tiny muted">{{ time(r.atMs) }}</text></view
        >
        <text class="small">{{ r.pay }} {{ r.from }} → {{ r.receive || '' }} {{ r.to }}</text>
        <text v-if="r.slotMs && r.mode === 'recurring'" class="tiny muted"
          >归属期 {{ time(r.slotMs) }}{{ r.missed ? ' · 跳过较早 ' + r.missed + ' 期' : '' }}</text
        >
        <text v-if="reasons[r.reason]" class="small">{{ reasons[r.reason] }}</text>
        <button v-if="r.fill" class="text-btn" @click="open(r.fill)">成交回执</button>
      </template>
    </view>
    <text v-if="error || detailError" class="down small block" role="alert">{{ error || detailError }}</text>
    <text v-if="!items.length && !busy && !error" class="muted small"
      >暂无兑换{{ tab === '计划' ? '计划' : '流水' }}</text
    >
    <view v-if="next || trail.length" class="row-between"
      ><button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button
      ><button class="chip" :disabled="busy || !next" @click="forward">下一页</button></view
    >
    <Sheet v-if="detail" title="闪兑成交回执" @close="clear">
      <view class="convert-proof">
        <text class="h2">+{{ detail.fill.receive }} {{ detail.fill.pair.to }}</text>
        <text class="strong">支付 {{ detail.fill.pay }} {{ detail.fill.pair.from }}</text>
        <text class="small"
          >{{ wallets[detail.fill.pair.payWallet] }} → {{ wallets[detail.fill.pair.receiveWallet] }} ·
          {{ time(detail.fill.atMs) }}</text
        >
        <text class="small"
          >1 {{ detail.fill.pair.from }} ≈ {{ rate(detail.fill.pay, detail.fill.receive) }}
          {{ detail.fill.pair.to }} · 报价含 {{ detail.fill.spreadBps / 100 }}% {{detail.fill.smallBatch?'服务费':'点差'}}</text
        >
        <button v-if="detail.fill.smallBatch" class="text-btn batch-link" @click="livePage('small',{order:detail.fill.smallBatch})">查看整批小额兑换 ›</button>
        <text class="tiny muted" selectable>成交 {{ detail.fill.id }}</text>
        <text v-if="detail.fill.quote" class="tiny muted" selectable>报价 {{ detail.fill.quote }}</text>
        <text v-if="detail.fill.plan" class="tiny muted" selectable>计划 {{ detail.fill.plan }}</text>
        <view v-for="m in detail.movements" :key="m.seq" class="convert-record"
          ><text class="strong small">{{ m.reason }} · {{ wallets[m.wallet] }}</text>
          <text class="small">可用变动 {{ m.free }} · 冻结变动 {{ m.held }} {{ m.asset }}</text
          ><text class="tiny muted"
            >入账后可用 {{ m.freeAfter }} · 冻结 {{ m.heldAfter }} {{ m.asset }}</text
          ></view
        >
        <button class="btn outline" @click="contactReceipt({ type: 'convert', id: detail.fill.id })">
          咨询这笔兑换
        </button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import {
  convertWallets as wallets,
  convertModes as modes,
  convertActions as actions,
  convertStates as states,
  convertReasons as reasons,
  convertCadences as cadences,
  exchangeRate as rate,
  validFill,
  validPlan
} from '../../utils/convert.js'
import { request, token, contactReceipt, when, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ owner: String, revision: Number, initialFill: String, initialPlan: String })
const emit = defineEmits(['manage', 'opened'])
const tab = ref(p.initialPlan?'计划':'流水'),
  planFilter = ref(p.initialPlan||''),
  detail = ref(null),
  detailError = ref(''),
  visible = useChartVisibility()
const time = (t) => when(t / 1000)
const url = computed(() =>
  visible.value && p.owner
    ? tab.value === '计划'
      ? '/convert/plans' + (planFilter.value ? '?plan='+encodeURIComponent(planFilter.value) : '')
      : '/convert/history' + (planFilter.value ? '?plan=' + encodeURIComponent(planFilter.value) : '')
    : ''
)
const { items, busy, error, next, trail, back, forward } = useExitPages(url, {
  token,
  request,
  interval: 6000,
  revision: () => p.revision,
  validate: (r) =>
    r.owner === p.owner &&
    r.scope === 'mine' &&
    r.items.every((x) =>
      tab.value === '计划'
        ? validPlan(x, p.owner) && (!planFilter.value || x.id===planFilter.value)
        : x.owner === p.owner && Object.prototype.hasOwnProperty.call(actions, x.action)
    )
})
let generation = 0
function showTab(name, plan = '') {
  tab.value = name
  planFilter.value = plan
}
function clear() {
  generation++
  detail.value = null
  detailError.value = ''
}
async function open(id) {
  clear()
  const v = generation,
    owner = p.owner
  try {
    const r = await request('/convert/fills/' + encodeURIComponent(id))
    if (v !== generation || !visible.value) return
    if (
      r.owner !== owner ||
      r.fill?.id !== id ||
      !validFill(r.fill, owner) ||
      r.movements?.length !== 2 ||
      !r.movements.every((m) => m.owner === owner)
    )
      throw Error('兑换流水与账户不一致')
    detail.value = r
  } catch (e) {
    if (v === generation) detailError.value = e.message
  }
}
watch([token, () => p.owner, visible], clear, { flush: 'sync' })
watch(
  () => p.initialFill,
  (id) => {
    if (id && visible.value) {
      open(id)
      emit('opened', id)
    }
  },
  { immediate: true }
)
onScopeDispose(clear)
</script>
<style scoped>
.convert-record,
.convert-proof {
  display: grid;
  gap: 7px;
}
.convert-record {
  padding: 12px 0;
  border-bottom: 1px solid var(--line);
  overflow-wrap: anywhere;
}
.convert-proof {
  gap: 12px;
}
.convert-record .text-btn {
  justify-self: start;
}
</style>
