<template>
  <view class="exit-coverage">
    <text class="strong block">{{ plan.coverage.parent ? '保护已随持仓换手' : '对手换手后继续保护' }}</text>
    <text class="small block"
      >{{ plan.state === 'armed' ? '本仓授权上限' : '本段授权' }}
      {{ plan.state === 'armed' ? plan.coverage.cap : plan.coverage.granted }} {{ plan.symbol
      }}<template v-if="plan.coverage.delegated !== '0'">
        · 已接续 {{ plan.coverage.delegated }} {{ plan.symbol }}</template
      ></text
    >
    <text v-if="plan.coverage.inheritedExtreme" class="tiny block muted"
      >{{ plan.side === 'long' ? '承接跟踪高点' : '承接跟踪低点' }}
      {{ plan.coverage.inheritedExtreme }} USDT</text
    >
    <button class="text-btn open-coverage" @click="open = true">查看整组保护</button>
    <Sheet v-if="open" title="换手保护记录" @close="open = false">
      <view class="coverage-history">
        <text class="tiny muted block" selectable>原授权 {{ root }}</text>
        <text v-if="loading && !items.length" class="small muted" role="status">正在读取保护记录…</text>
        <view v-for="row in items" :key="row.id" class="coverage-item">
          <view class="row-between"
            ><text class="strong">{{ row.coverage.parent ? '接续仓位' : '初始仓位' }}</text
            ><text>{{ exitStateText(row) }}</text></view
          >
          <text
            >{{ row.coverage.parent ? '承接' : '授权' }} {{ row.coverage.granted }} {{ row.symbol }} · 已接续
            {{ row.coverage.delegated }}</text
          >
          <text class="small" v-if="row.coverage.moved"
            >对手换手 {{ row.coverage.moved }} {{ row.symbol }} · 换手前仓位
            {{ row.coverage.sourceSize }}</text
          >
          <text class="small" v-if="row.coverage.inheritedExtreme"
            >接续时跟踪{{ row.side === 'long' ? '高' : '低' }}点
            {{ row.coverage.inheritedExtreme }} USDT</text
          >
          <text v-if="row.order" class="small">已成交 {{ row.order.filled }} {{ row.symbol }}</text>
          <text class="tiny muted block" selectable>仓位 {{ row.contract }}</text>
          <text class="tiny muted">{{ date(row.createdMs) }}</text>
          <button
            v-if="viewable && row.state === 'armed'"
            class="text-btn locate-coverage"
            @click="viewLot(row)"
          >
            在 K 线查看
          </button>
        </view>
        <text v-if="readError || error" class="down block" role="alert">{{ readError || error }}</text>
        <button v-if="readError" class="chip" :disabled="loading" @click="read">重新读取记录</button>
        <view v-if="next || trail.length" class="row-between">
          <button class="chip" :disabled="loading || !trail.length" @click="back">上一页</button>
          <button class="chip" :disabled="loading || !next" @click="forward">下一页</button>
        </view>
        <view v-if="pending" class="stack"
          ><text>正在核对整组撤销回执</text>
          <button class="chip" :disabled="busy" @click="lookup">查回原结果</button>
          <button v-if="unseen" class="chip" :disabled="busy" @click="retry">按原编号重试</button></view
        >
        <text v-else-if="message" class="small" role="status">{{ message }}</text>
        <template v-if="!pending && (items.some((r) => r.state === 'armed') || next || trail.length)">
          <button v-if="!confirm" class="chip cancel-coverage" @click="confirm = true">
            撤销整组待触发条件
          </button>
          <view v-else class="stack"
            ><text class="small"
              >撤销这份授权下所有待触发条件。已进入订单簿的只减仓单可在其委托回报中撤回。</text
            >
            <view class="actions"
              ><button class="chip" @click="confirm = false">返回</button
              ><button class="chip confirm-coverage" :disabled="busy" @click="cancel">
                确认整组撤销
              </button></view
            >
          </view>
        </template>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import Sheet from '../Sheet.vue'
import { useChartVisibility } from './navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { useConditionCommand } from '../../services/conditionCommand.js'
import { token, request, positionExitReceipt } from '../../services/platform.js'
import { validExitPlan, exitStateText } from '../../utils/positionExits.js'
import { zoneOffsetLabel, chartDate } from '../../utils/chart.js'
const p = defineProps({ plan: { type: Object, required: true }, zone: String, viewable: Boolean })
const emit = defineEmits(['changed', 'view-lot'])
const open = ref(false),
  confirm = ref(false),
  message = ref(''),
  visible = useChartVisibility()
const owner = computed(() => p.plan.owner),
  root = computed(() => p.plan.coverage.root)
const url = computed(() =>
  open.value && visible.value ? '/positions/exits?strategy=all&family=' + encodeURIComponent(root.value) : ''
)
const {
  items,
  busy: loading,
  error: readError,
  read,
  forward,
  back,
  next,
  trail
} = useExitPages(url, {
  token,
  request,
  interval: 5000,
  validate: (r) =>
    r.scope === 'mine' &&
    r.owner === owner.value &&
    r.family === root.value &&
    r.items.every((x) => x.owner === owner.value && validExitPlan(x) && x.coverage?.root === root.value)
})
const { pending, busy, unseen, error, submit, lookup, retry } = useConditionCommand(
  computed(() => (open.value && visible.value ? owner.value : '')),
  computed(() => ['exit-family', root.value]),
  (r) => {
    confirm.value = false
    message.value = '已撤销 ' + r.cancelled + ' 个待触发条件'
    read()
    emit('changed')
  },
  positionExitReceipt,
  (r, b) =>
    b.kind === 'cancel_position_exit' &&
    b.scope === 'family' &&
    b.id === root.value &&
    r.id === b.id &&
    r.root === root.value &&
    r.scope === 'family' &&
    Number.isSafeInteger(r.cancelled) &&
    r.cancelled >= 0
)
function viewLot(row) {
  if (row.owner !== owner.value || row.coverage?.root !== root.value || row.state !== 'armed') return
  open.value = false
  emit('view-lot', row)
}
function cancel() {
  submit({ kind: 'cancel_position_exit', id: root.value, scope: 'family' })
}
const date = (t) =>
  chartDate(t, p.zone || 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS') + (' ' + zoneOffsetLabel(t, p.zone))
watch([token, root, visible], () => {
  open.value = false
  confirm.value = false
  message.value = ''
})
watch(open, () => {
  confirm.value = false
})
</script>
<style scoped>
.exit-coverage {
  padding: 7px 0;
  font-size: 12px;
}
.coverage-history,
.coverage-item {
  display: grid;
  gap: 7px;
  min-width: 0;
  overflow-wrap: anywhere;
}
.coverage-item {
  padding: 10px 0;
  border-bottom: 1px solid var(--line);
}
</style>
