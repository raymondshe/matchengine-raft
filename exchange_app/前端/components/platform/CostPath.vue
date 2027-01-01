<template>
  <Sheet title="划转路径" @close="$emit('close')">
    <view class="cost-path">
      <view class="head">
        <view class="line"
          ><text>本批划入</text><text>{{ lot.initial }} {{ asset }}</text></view
        >
        <view class="line"
          ><text>带入成本</text><text>{{ amount(lot.initialCost) }}</text></view
        >
        <text class="caption">本批来自以下原始入账。各步列出整笔划转数量，可能还包含其他批次。</text>
      </view>
      <view class="source">
        <view class="line"
          ><text class="title">原始入账 · {{ basisWallet(origin.wallet) }}</text
          ><button class="text-btn origin-journal" @click="journal(origin.wallet, origin.seq)">
            流水 #{{ origin.seq }} ›
          </button></view
        >
        <view class="line"
          ><text>{{ origin.reason }}</text
          ><text>{{ origin.quantity }} {{ asset }}</text></view
        >
        <view class="line"
          ><text class="caption">{{ when(origin.created) }}</text
          ><text>{{ amount(origin.cost) }}</text></view
        >
      </view>
      <view class="line head-row"
        ><text class="title">共 {{ origin.hops }} 次划转</text
        ><text class="caption">最新在前 · 北京时间</text></view
      >
      <view v-if="error" role="alert" class="caption"
        >{{ error }}<button class="text-btn" @click="read()">重新核对</button></view
      >
      <text v-else-if="busy" class="caption">正在核对划转流水…</text>
      <view v-else-if="page">
        <view v-for="r in page.items" :key="r.seq" class="hop">
          <view class="line"
            ><text class="title">{{ basisWallet(r.from) }} → {{ basisWallet(r.to) }}</text
            ><text>{{ r.quantity }} {{ asset }}</text></view
          >
          <view class="line caption"
            ><text>{{ basisKind(r) }}</text
            ><text>{{ when(r.created) }}</text></view
          >
          <view class="line"
            ><button class="text-btn path-debit" @click="journal(r.from, r.debit)">
              划出 #{{ r.debit }} ›
            </button>
            <button class="text-btn path-credit" @click="journal(r.to, r.seq)">
              划入 #{{ r.seq }} ›
            </button></view
          >
          <text class="ref" selectable>{{ r.reference }}</text>
        </view>
        <view class="line nav" v-if="page.next || trail.length">
          <button class="chip" :disabled="!trail.length" @click="read(trail.slice(0, -1))">上一页</button
          ><text>第 {{ trail.length + 1 }} 页</text>
          <button class="chip" :disabled="!page.next" @click="read([...trail, page.next])">下一页</button>
        </view>
      </view>
    </view>
  </Sheet>
</template>
<script setup>
import { ref, computed, onScopeDispose } from 'vue'
import Decimal from 'decimal.js'
import Sheet from '../Sheet.vue'
import { basisModel, basisQuery, basisWallet, basisKind } from '../../../shared/security/spot-basis.js'
import { livePage, profile, request, token } from '../../services/platform.js'
const p = defineProps({ lot: Object, owner: String, asset: String })
defineEmits(['close'])
const model = basisModel(Decimal.clone({ precision: 90 }))
const origin = computed(() => p.lot.origin),
  page = ref(null),
  trail = ref([]),
  error = ref(''),
  busy = ref(false)
const amount = (n) => (n === null ? '成本未知' : n + ' USDT')
const when = (t) => new Date(t * 1000 + 28800000).toISOString().slice(0, 19).replace('T', ' ')
let epoch = 0
const journal = (wallet, seq) =>
  livePage('orders', {
    section: 'flows',
    mode: wallet,
    symbol: p.asset,
    movement: seq,
    order: 'route-' + seq
  })
async function read(history = []) {
  const session = token.value,
    id = ++epoch
  error.value = ''
  busy.value = true
  const q = {
    owner: p.owner,
    actor: p.owner,
    scope: 'mine',
    asset: p.asset,
    view: 'path',
    event: p.lot.rank,
    match: p.lot,
    cursor: history[history.length - 1]
  }
  try {
    const r = await request(basisQuery(q))
    if (epoch !== id || token.value !== session || profile.value?.user?.id !== p.owner) return
    if (!model.valid(r, q)) throw Error('路径与原始成本不符，请重新核对')
    page.value = r
    trail.value = history
  } catch (e) {
    if (epoch === id) error.value = e.message || '暂时无法读取划转路径'
  } finally {
    if (epoch === id) busy.value = false
  }
}
onScopeDispose(() => {
  epoch++
})
read()
</script>
<style scoped>
.cost-path {
  font-size: 13px;
  line-height: 1.55;
  color: #1e2329;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.head {
  background: #f6f7f9;
  border-radius: 7px;
  padding: 11px;
  display: grid;
  gap: 4px;
}
.line {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
}
.line > * {
  min-width: 0;
}
.line > :last-child {
  text-align: right;
}
.head .line > :last-child,
.title {
  font-weight: 630;
}
.caption,
.ref {
  font-size: 12px;
  color: #657184;
}
.source {
  display: grid;
  gap: 3px;
  margin: 10px 0 14px;
  padding-bottom: 12px;
  border-bottom: 1px solid #eceff3;
}
.head-row {
  margin-bottom: 12px;
}
.hop {
  margin-left: 4px;
  padding: 0 0 15px 13px;
  border-left: 1px solid #e4e7ed;
  position: relative;
  display: grid;
  gap: 3px;
}
.hop::before {
  content: '';
  position: absolute;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: #f0b90b;
  top: 6px;
  left: -4px;
}
.cost-path .text-btn {
  font-size: 12px;
  padding: 4px 0;
  margin: 0;
}
.ref {
  font-size: 11px;
}
.nav {
  margin-top: 8px;
}
</style>
