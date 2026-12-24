<template>
  <view class="stack guard">
    <view class="panel pad stack">
      <view class="row-between">
        <text class="strong">{{
          s ? s.symbol + '/USDT · ' + guardSide(s) + (s.leverage ? ' ' + s.leverage + '×' : '') : '逐仓合约'
        }}</text>
        <button class="text-btn" :disabled="busy" @click="load(false)">刷新仓位</button>
      </view>
      <template v-if="s">
        <view class="stats">
          <view
            ><text>保证金率</text
            ><text :class="['num', { down: s.risk && s.risk.level !== 'normal' }]">{{
              s.risk ? (s.risk.ratioPercent === null ? '权益耗尽' : s.risk.ratioPercent + '%') : '—'
            }}</text></view
          >
          <view
            ><text>仓位权益</text><text class="num">{{ s.risk?.equity ?? '—' }}</text></view
          >
          <view
            ><text>维持保证金</text><text class="num">{{ s.risk?.maintenance ?? '—' }}</text></view
          >
          <view
            ><text>标记价</text><text class="num">{{ s.mark?.fresh ? s.mark.price : '—' }}</text></view
          >
          <view
            ><text>预警价</text><text class="num">{{ s.warningPrice || '—' }}</text></view
          >
          <view
            ><text>本方强平价</text><text class="num">{{ s.ownTrigger || '—' }}</text></view
          >
        </view>
        <view class="tiny muted row-between"
          ><text>持仓 {{ s.quantity }} {{ s.symbol }} · 开仓 {{ s.entry }}</text
          ><text>单位 USDT</text></view
        >
        <text class="tiny muted" v-if="s.mark?.atMs">标记价采样 {{ clock(s.mark.atMs) }} · 北京时间</text>
        <text class="tiny muted" selectable>仓位 {{ s.contract }}</text>
        <text class="tiny muted">保证金率 = 维持保证金 ÷ 权益，达到 100% 时触线。</text>
        <text v-if="s.blocked" class="small warning-text">{{ s.blocked }}</text>
      </template>
      <text v-else-if="busy" class="muted small">正在核对持仓和授权…</text>
      <text v-if="error" class="warning-text small" role="alert">{{ error }}</text>
      <text v-if="notice" class="guard-notice small" role="status">{{ notice }}</text>
    </view>
    <view v-if="s" class="panel pad stack">
      <view class="row-between">
        <text class="strong">本仓保护</text>
        <text class="small muted"
          >当前{{ s.policy.revoked ? '已撤销' : ' · ' + guardModes[s.policy.mode] }}</text
        >
      </view>
      <view v-if="s.policy.mode === 'auto' || s.policy.spent !== '0'" class="row-between small">
        <text>累计已追加 {{ s.policy.spent }}</text
        ><text>剩余额度 {{ s.policy.remaining }} USDT</text>
      </view>
      <text v-if="s.policy.revoked" class="warning-text small"
        >账户受限时已撤销保护，解除限制后需重新开启。</text
      >
      <view v-if="!review" class="choices">
        <button
          v-for="(label, m) in guardModes"
          :key="m"
          :class="['choice', { picked: mode === m }]"
          :disabled="busy || !!review || (m === 'auto' && !s.leverage)"
          @click="choose(m)"
        >
          {{ label }}
        </button>
      </view>
      <text v-if="mode === 'off'" class="small muted"
        >关闭后，本仓不再提醒或自动追加。已追加的保证金仍留在仓位中。</text
      >
      <text v-else class="small muted"
        >仓位权益降至标记价值的 1% 时发站内预警。维持线为 0.5%，跳空时可能直接触线。{{
          mode === 'alert' ? '仅提醒不会动用余额。' : ''
        }}</text
      >
      <template v-if="mode === 'auto'">
        <view v-if="!review" class="fields">
          <view
            ><text class="small">累计上限（USDT）</text
            ><input
              v-model="cap"
              type="digit"
              class="guard-cap"
              aria-label="累计追加上限"
              placeholder="请输入上限"
              :disabled="!!review || busy"
              maxlength="22"
              @input="error = ''"
          /></view>
          <view
            ><text class="small">保留余额（USDT）</text
            ><input
              v-model="keep"
              type="digit"
              class="guard-keep"
              aria-label="合约保留余额"
              placeholder="请输入余额"
              :disabled="!!review || busy"
              maxlength="22"
              @input="error = ''"
          /></view>
        </view>
        <view class="row-between small"
          ><text>合约可用</text><text>{{ s.free }} USDT</text></view
        >
        <text class="small muted"
          >不预扣。触线且权益为正时，从合约可用余额补至当前杠杆要求的初始保证金。额度有限时，能脱离维持线才追加。</text
        >
        <text class="small muted"
          >额度按本仓累计，重新开启不清零。保留余额仅限本授权。部分平仓后继续生效，新仓不继承。</text
        >
      </template>
      <view v-if="review" class="review stack">
        <text class="strong">{{ s.symbol }} {{ guardSide(s) }} · {{ guardModes[mode] }}</text>
        <template v-if="mode === 'auto'">
          <text>累计上限 {{ review.body.cap }}，保留 {{ review.body.keepFree }} USDT</text>
          <text>剩余额度 {{ review.room }}，按当前余额最多可追加 {{ review.funds }} USDT</text>
          <text class="down">追加的保证金也可能全部亏损。余额不足、价格跳空或行情过期仍可能强平。</text>
        </template>
        <text v-else>确认后不会再为本仓自动追加保证金。</text>
      </view>
      <view class="confirm-row">
        <button class="chip" v-if="review" :disabled="busy" @click="edit">返回修改</button>
        <button
          class="btn primary guard-submit"
          :disabled="busy || !changed || (!!s.blocked && mode !== 'off')"
          @click="submit"
        >
          {{ busy ? '正在核对…' : review ? '确认' + guardModes[mode] : '核对设置' }}
        </button>
      </view>
    </view>
    <button class="text-btn history" @click="livePage('alerts', { section: 'guard' })">
      查看合约保护记录 ›
    </button>
  </view>
</template>
<script setup>
import { ref, shallowRef, computed, watch, onScopeDispose } from 'vue'
import { request, token, profile, command, refresh, livePage } from '../../services/platform.js'
import { guardModes, guardSide, uuid, proposal, validAck, validSnapshot } from '../../utils/positionGuard.js'
import { chartDate } from '../../utils/chart.js'
import { useChartVisibility } from '../chart/navigation.js'

const props = defineProps({ contract: String, owner: String }),
  visible = useChartVisibility()
const s = shallowRef(null),
  mode = ref('off'),
  cap = ref(''),
  keep = ref('0'),
  busy = ref(false),
  error = ref(''),
  notice = ref(''),
  review = shallowRef(null)
const clock = (t) => chartDate(t, 'Asia/Shanghai', 'MM-DD HH:mm:ss')
const changed = computed(
  () =>
    s.value &&
    (mode.value !== s.value.policy.mode ||
      (mode.value === 'auto' && (cap.value !== s.value.policy.cap || keep.value !== s.value.policy.keepFree)))
)
let version = 0,
  timer
function choose(m) {
  mode.value = m
  error.value = ''
  notice.value = ''
}
function edit() {
  review.value = null
  error.value = ''
}
function current(v) {
  return version === v && visible.value && profile.value?.user?.id === props.owner && !!token.value
}
function schedule() {
  clearTimeout(timer)
  timer = setTimeout(() => load(true), 7000)
}
async function load(quiet, feedback = '') {
  if (!visible.value || !token.value || busy.value || !props.owner) return
  const v = ++version
  clearTimeout(timer)
  if (!quiet) {
    busy.value = true
    error.value = ''
    review.value = null
    notice.value = feedback
  }
  try {
    if (!uuid(props.contract)) throw Error('仓位编号无效')
    const r = await request('/positions/guard?contract=' + encodeURIComponent(props.contract))
    if (!current(v)) return
    if (!validSnapshot(r, props.owner, props.contract)) throw Error('保护设置与当前持仓不符，请刷新')
    const reset = !quiet || s.value?.policy.stamp !== r.policy.stamp
    if (reset) {
      if (quiet && s.value) notice.value = '仓位或授权已更新，请重新核对'
      mode.value = r.policy.mode
      cap.value = r.policy.mode === 'auto' ? r.policy.cap : ''
      keep.value = r.policy.keepFree
      review.value = null
      error.value = ''
    } else if (review.value && (r.free !== s.value.free || r.blocked !== s.value.blocked)) {
      review.value = null
      notice.value = '可用余额或仓位状态变化，请重新核对'
    }
    s.value = r
  } catch (e) {
    if (current(v)) {
      s.value = null
      review.value = null
      error.value = e.message
    }
  } finally {
    if (current(v)) {
      busy.value = false
      if (s.value) schedule()
    }
  }
}
async function submit() {
  const snap = s.value
  if (!snap || busy.value || !current(version)) return
  error.value = ''
  notice.value = ''
  if (!review.value) {
    try {
      review.value = proposal(snap, mode.value, cap.value, keep.value)
    } catch (e) {
      error.value = e.message
    }
    return
  }
  const v = ++version,
    body = review.value.body
  clearTimeout(timer)
  busy.value = true
  let result
  try {
    const r = await command(body)
    if (!current(v)) return
    if (!validAck(r, body, snap)) throw Error('设置回执未通过核对')
    result = '设置已保存 · ' + guardModes[r.mode]
  } catch (e) {
    result = e.status && e.status < 500 ? e.message : '提交结果待核对，请以重新读取的设置为准'
  } finally {
    if (current(v)) {
      busy.value = false
      review.value = null
      await load(false, result)
      refresh(false).catch(() => {})
    }
  }
}
watch(
  [visible, token, () => props.owner, () => props.contract],
  () => {
    version++
    clearTimeout(timer)
    s.value = null
    busy.value = false
    review.value = null
    notice.value = ''
    error.value = ''
    load(false)
  },
  { immediate: true }
)
onScopeDispose(() => {
  version++
  clearTimeout(timer)
})
</script>
<style scoped>
.guard {
  gap: 10px;
  padding-bottom: 18px;
  overflow-wrap: anywhere;
}
.guard .stack {
  gap: 9px;
}
.stats,
.choices,
.fields {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 12px 6px;
}
.stats {
  color: #737d8d;
  font-size: 12px;
}
.stats .num {
  display: block;
  color: #1e2329;
  font-size: 15px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  margin-top: 4px;
}
.stats .num.down {
  color: #c83252;
}
.choices {
  background: #f4f5f7;
  padding: 3px;
  border-radius: 6px;
  gap: 3px;
}
.choice {
  padding: 9px 0;
  line-height: 1.3;
  font-size: 13px;
  color: #616a78;
  text-align: center;
  min-width: 0;
}
.choice.picked {
  background: white;
  color: #1e2329;
  box-shadow: 0 1px 3px #10182820;
  border-radius: 4px;
  font-weight: 600;
}
.fields {
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px;
}
.fields input {
  margin-top: 5px;
  padding: 0 9px;
  background: #f5f6f8;
  border-radius: 5px;
  height: 40px;
  font-size: 15px;
  min-width: 0;
}
.review {
  background: #fff9e6;
  font-size: 13px;
  padding: 12px;
  border-radius: 6px;
}
.confirm-row {
  display: flex;
  gap: 8px;
}
.confirm-row .btn {
  flex: 1;
  justify-content: center;
}
.guard-notice {
  color: #835900;
}
.history {
  padding: 8px 0;
  text-align: center;
}
.guard .small,
.guard .tiny,
.review {
  line-height: 1.5;
}
@media (max-width: 355px) {
  .stats {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .fields .small {
    font-size: 12px;
  }
}
</style>
