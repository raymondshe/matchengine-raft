<template>
  <view class="shop-business">
    <view class="shop-head">
      <text class="h3">营业管理</text>
      <text v-if="data" class="shop-state" :class="{ open: data.mode === 'open' }">{{
        businessStates[data.mode]
      }}</text>
    </view>
    <template v-if="data">
      <text class="small block">{{
        data.processing
          ? '正在分批暂停广告并退回未售库存'
          : data.mode === 'break'
            ? '提前恢复可保留广告排序和库存'
            : data.mode === 'closed'
              ? '开门后可在「我的广告」逐条上线'
              : '上架广告 ' + data.onlineAds + ' 条 · 出售库存 ' + data.inventoryUSDT + ' USDT'
      }}</text>
      <text v-if="data.dueMs && data.mode !== 'closed'" class="tiny muted block"
        >{{ data.mode === 'break' ? '休息截止' : '本次打烊' }}　{{
          businessTime(data.dueMs, zone, data.dueOffsetMinutes)
        }}</text
      >
      <text v-if="data.schedule" class="tiny muted block">{{ data.schedule.zone }} · 按周自动打烊</text>
      <view class="shop-actions">
        <button
          v-for="a in actions"
          :key="a"
          class="chip"
          :class="'shop-' + a"
          :disabled="locked"
          @click="choose(a)"
        >
          {{ businessActions[a] }}
        </button>
        <button class="text-btn shop-schedule" :disabled="locked" @click="editHours">营业时间</button>
        <button class="text-btn shop-history" @click="history">营业记录</button>
      </view>
    </template>
    <text v-if="problem || message" role="status" class="small block">{{ problem || message }}</text>
    <button v-if="!data || problem" class="text-btn" @click="read()">刷新营业状态</button>
    <view v-if="pending" class="summary-box shop-pending">
      <text class="small block">正在核对「{{ businessActions[pending.body.action] }}」回执</text>
      <button class="chip" :disabled="busy" @click="lookup">查询原操作</button>
      <button v-if="unseen" class="chip" :disabled="busy" @click="retry">用原编号重试</button>
    </view>
    <text v-if="sendError" class="small down block">{{ sendError }}</text>
    <Sheet
      v-if="panel"
      :title="panel === 'hours' ? '每周营业时间' : panel === 'review' ? '确认营业设置' : '营业记录'"
      @close="panel = ''"
    >
      <view v-if="panel === 'hours'" class="shop-hours">
        <view class="shop-actions"
          ><button class="chip" :class="{ selected: !form.enabled }" @click="form.enabled = false">
            手动营业</button
          ><button
            class="chip shop-weekly"
            :class="{ selected: form.enabled }"
            @click="form.enabled = true"
          >
            按周自动打烊
          </button></view
        >
        <template v-if="form.enabled">
          <text class="small strong">营业时区</text>
          <picker
            :range="zoneChoices"
            :value="customZone ? businessZones.length : businessZones.indexOf(form.zone)"
            @change="selectZone"
            ><view class="zone-option">{{ customZone ? '自定义时区' : form.zone }} ›</view></picker
          >
          <input
            v-if="customZone"
            v-model="form.zone"
            class="field shop-zone"
            aria-label="IANA 营业时区"
            placeholder="Asia/Shanghai"
            maxlength="64"
          />
          <view v-for="(day, i) in form.days" :key="i" class="shop-day">
            <button
              class="chip"
              :class="{ selected: day.enabled }"
              :aria-pressed="day.enabled"
              @click="day.enabled = !day.enabled"
            >
              {{ weekdays[i] }} {{ day.enabled ? '营业' : '休息' }}
            </button>
            <template v-if="day.enabled"
              ><input
                v-model="day.start"
                maxlength="5"
                :aria-label="weekdays[i] + '开门时间'"
                placeholder="09:00" /><text>至</text
              ><input
                v-model="day.end"
                maxlength="5"
                :aria-label="weekdays[i] + '打烊时间'"
                placeholder="18:00"
            /></template>
          </view>
          <text class="tiny muted"
            >结束时间早于开始时间表示跨午夜。到点后广告暂停，下一营业时段需手动开门并上线广告。</text
          >
        </template>
        <text v-else class="small">由商家手动选择休息或打烊。</text>
        <text v-if="formError" class="small down">{{ formError }}</text>
        <button class="btn primary shop-review" @click="reviewHours">核对营业时间</button>
      </view>
      <view v-else-if="panel === 'review' && review" class="shop-review-box">
        <text class="strong block">{{ businessActions[review.action] }}</text>
        <template v-if="review.action === 'schedule' && review.schedule">
          <text class="small block">{{ review.schedule.zone }}</text>
          <text v-for="(s, i) in review.schedule.days" :key="i" class="small block"
            >{{ weekdays[i] }}　{{ businessSpan(s) }}</text
          >
        </template>
        <text v-if="review.action === 'schedule' && !review.schedule" class="small block"
          >切换为手动营业</text
        >
        <text class="small block">{{ help[review.action] }}</text>
        <text v-if="['close', 'schedule'].includes(review.action)" class="tiny muted block"
          >当前上架 {{ data?.onlineAds }} 条，未售出售库存
          {{ data?.inventoryUSDT }} USDT。下架时按实际剩余量退回，进行中的订单继续履约。</text
        >
        <button class="btn primary shop-confirm" :disabled="busy" @click="confirm">
          确认{{ businessActions[review.action] }}
        </button>
      </view>
      <view v-else-if="panel === 'history'">
        <view v-for="e in items" :key="e.revision" class="shop-event">
          <text class="strong">{{ businessActions[e.action] }} · {{ businessStates[e.mode] }}</text>
          <text class="tiny muted block"
            >{{ businessTime(e.atMs, e.schedule?.zone, e.atOffsetMinutes) }} · 版本 {{ e.revision }}</text
          >
          <text class="small block">已暂停 {{ e.pausedAds }} 条，退回 {{ e.releasedUSDT }} USDT</text>
          <text v-if="e.dueMs" class="tiny muted block"
            >截止 {{ businessTime(e.dueMs, e.schedule?.zone, e.dueOffsetMinutes) }}</text
          >
        </view>
        <text v-if="!items.length" class="small">暂无营业变更</text>
        <button v-if="next" class="text-btn" :disabled="reading" @click="read(next)">更早记录</button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { token, request, merchantBusinessReceipt } from '../../services/platform.js'
import { useConditionCommand } from '../../services/conditionCommand.js'
import {
  businessStates,
  businessActions,
  weekdays,
  businessZones,
  businessSpan,
  scheduleDraft,
  scheduleTerms,
  sameSchedule,
  businessTime,
  validBusiness,
  businessAck
} from '../../utils/merchantBusiness.js'
const props = defineProps({ owner: String, frozen: Boolean, eligible: Boolean }),
  emit = defineEmits(['updated', 'state'])
const visible = useChartVisibility(),
  data = shallowRef(null),
  items = shallowRef([]),
  next = ref(null),
  reading = ref(false),
  problem = ref(''),
  message = ref(''),
  panel = ref(''),
  form = ref(scheduleDraft(null)),
  review = shallowRef(null),
  formError = ref(''),
  draftRevision = ref('')
const customZone = ref(false)
const zoneChoices = [...businessZones, '自定义时区']
function selectZone(e) {
  const selected = businessZones[Number(e.detail.value)]
  customZone.value = !selected
  if (selected) form.value.zone = selected
}
const zone = computed(() => data.value?.schedule?.zone || 'Asia/Shanghai')
const actions = computed(() =>
  data.value?.mode === 'open'
    ? ['break', 'close']
    : data.value?.mode === 'break'
      ? [...(props.eligible ? ['resume'] : []), 'close']
      : props.eligible
        ? ['open']
        : []
)
const help = {
  break: '所有广告即时从大厅和快捷报价隐藏。截止前恢复可保留排序和未售库存。到期自动打烊。',
  resume: '恢复当前上架广告，买家可重新获取报价。',
  close: '停止新订单，分批暂停本店全部上架广告。',
  open: '进入营业状态，再从「我的广告」选择要上线的广告。',
  schedule: '保存后按所选时区执行。若当前处于休息时段，将立即打烊。'
}
const {
  pending,
  busy,
  error: sendError,
  unseen,
  submit,
  lookup,
  retry
} = useConditionCommand(
  computed(() => props.owner),
  computed(() => ['c2c-business']),
  (item) => {
    panel.value = ''
    message.value = businessActions[item.businessEvent.action] + '已生效'
    read()
    emit('updated')
  },
  merchantBusinessReceipt,
  (item, body) => businessAck(item, body, props.owner)
)
const locked = computed(
  () => props.frozen || !data.value || data.value.processing || !!pending.value || busy.value
)
let version = 0,
  timer
async function read(cursor) {
  if (!visible.value || !props.owner || !token.value) return
  const seq = ++version
  clearTimeout(timer)
  reading.value = true
  try {
    const r = await request(
      '/c2c/merchant/business?limit=12' + (cursor ? '&before=' + encodeURIComponent(cursor) : '')
    )
    if (seq !== version) return
    if (!validBusiness(r, props.owner)) throw Error('营业记录与当前商家不符')
    const previous = data.value
    data.value = r
    problem.value = ''
    if (cursor) items.value = [...items.value, ...r.items]
    else items.value = r.items
    next.value = r.next
    if (previous && previous.processing && !r.processing) emit('updated')
    emit('state', { owner: props.owner, revision: r.revision, mode: r.mode, processing: r.processing })
  } catch (e) {
    if (seq === version) problem.value = e.message
  } finally {
    if (seq === version) {
      reading.value = false
      if (visible.value && panel.value !== 'history') {
        const until =
          data.value?.dueMs == null ? 12000 : Math.max(400, data.value.dueMs - data.value.serverTime)
        timer = setTimeout(() => read(), data.value?.processing ? 650 : Math.min(12000, until))
      }
    }
  }
}
function choose(action) {
  if (!locked.value) {
    review.value = { kind: 'c2c_business', action, expected: data.value.revision }
    panel.value = 'review'
  }
}
function editHours() {
  if (locked.value) return
  form.value = scheduleDraft(data.value.schedule)
  customZone.value = !businessZones.includes(form.value.zone)
  draftRevision.value = data.value.revision
  formError.value = ''
  panel.value = 'hours'
}
function reviewHours() {
  try {
    if (!data.value || draftRevision.value !== data.value.revision)
      throw Error('营业状态已变化，请重新打开设置')
    const schedule = scheduleTerms(form.value)
    if (sameSchedule(schedule, data.value.schedule)) throw Error('营业时段没有变化')
    review.value = { kind: 'c2c_business', action: 'schedule', expected: draftRevision.value, schedule }
    panel.value = 'review'
  } catch (e) {
    formError.value = e.message
  }
}
async function confirm() {
  if (!review.value || busy.value) return
  if (locked.value || review.value.expected !== data.value.revision) {
    panel.value = ''
    problem.value = '营业状态已变化，请重新核对'
    return
  }
  const original = review.value
  panel.value = ''
  await submit(original)
  if (sendError.value && !pending.value) read()
}
function history() {
  panel.value = 'history'
  clearTimeout(timer)
  read()
}
watch(panel, (n, old) => {
  if (old === 'history' && n !== 'history') read()
})
watch(
  [() => props.owner, token, visible],
  () => {
    version++
    clearTimeout(timer)
    data.value = null
    items.value = []
    review.value = null
    panel.value = ''
    problem.value = ''
    message.value = ''
    emit('state', null)
    read()
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(() => {
  version++
  clearTimeout(timer)
})
</script>
<style scoped>
.shop-business {
  padding: 15px 0;
  border-top: 1px solid var(--line);
  background: #fff;
}
.shop-head,
.shop-actions,
.shop-day {
  display: flex;
  align-items: center;
  gap: 8px;
}
.shop-head {
  justify-content: space-between;
  margin-bottom: 6px;
}
.shop-actions {
  flex-wrap: wrap;
  margin-top: 9px;
}
.shop-state {
  font-size: 12px;
  color: #5b666e;
}
.shop-state.open {
  color: #13725e;
}
.shop-hours,
.shop-review-box {
  display: grid;
  gap: 9px;
}
.zone-option,
.shop-day input,
.shop-hours .field {
  border: 1px solid #dfe4e7;
  background: #fff;
  border-radius: 6px;
  padding: 6px 8px;
}
.shop-zone,
.shop-day input {
  box-sizing: border-box;
  height: 34px;
  line-height: 34px;
  padding: 0 8px;
}
.shop-hours .shop-zone {
  padding: 0 8px;
}
.shop-day input {
  min-width: 0;
  flex: 1;
  text-align: center;
  font-variant-numeric: tabular-nums;
}
.shop-day .selected,
.shop-actions .selected {
  background: #fff3c9;
  color: #654d0a;
}
.shop-day .chip {
  min-width: 80px;
}
.shop-event {
  padding: 9px 0;
  border-bottom: 1px solid var(--line);
  font-size: 13px;
}
</style>
