<template>
  <view class="limit-card">
    <view v-if="!uniform(info)" class="scope-tags">
      <view v-for="(title, k) in scopes" :key="k">
        <text class="muted tiny block">{{ title }}</text>
        <text class="strong small">{{ xlanModes[info.scopes[k]] }}</text>
      </view>
    </view>
    <view class="bar">
      <text class="small muted">今日已抵扣 · XLAN</text>
      <text class="numeric small limit-used">{{ info.budget.used }} / {{ info.dailyLimit ?? '不限' }}</text>
    </view>
    <view v-if="info.dailyLimit" class="track"><view :style="{ width: percent + '%' }" /></view>
    <view class="bar small summary">
      <text>保留 {{ info.reserve }}</text
      ><text>可用于抵扣 {{ info.budget.spendable }}</text>
    </view>
    <view v-if="info.budget.holding" class="bar small holding-summary">
      <text>持币保护 · {{ info.holdingRule === 'follow' ? '跟随' : '固定' }}</text>
      <text class="numeric">门槛 {{ info.budget.holding.floor }} XLAN</text>
    </view>
    <view class="bar">
      <button class="text-btn small limits-edit" :disabled="busy || frozen" @click="open">
        分市场与限额 ›
      </button>
      <button class="text-btn small limits-history" :disabled="busy" @click="history">设置记录 ›</button>
    </view>
    <Sheet v-if="dialog === 'edit'" title="分市场与限额" @close="close">
      <view class="editor">
        <view v-for="(title, k) in scopes" :key="k" class="scope-row">
          <text class="small strong">{{ title }}</text>
          <view class="choices">
            <button
              v-for="(name, mode) in xlanModes"
              :key="mode"
              :class="['pill', 'limits-' + k + '-' + mode, { selected: draft.scopes[k] === mode }]"
              :aria-label="title + name"
              :aria-pressed="draft.scopes[k] === mode"
              @click="draft.scopes[k] = mode"
            >
              {{ name }}
            </button>
          </view>
        </view>
        <text class="tiny muted">累积 5% 手续费或抵扣至多 20%，无法抵扣时改为累积。</text>
        <view v-if="bnb" class="tiny warn">{{ bnb }}已开启 BNB 抵扣，优先使用 BNB 规则。</view>
        <template v-if="info.holdingLevels">
          <view class="label"
            ><text class="small strong">持币保护</text
            ><text class="tiny muted">总持有 {{ info.total }} XLAN</text></view
          >
          <view class="choices policies">
            <button
              v-for="(title, key) in policies"
              :key="key"
              :class="['pill', 'holding-' + key, { selected: policy === key }]"
              :aria-pressed="policy === key"
              @click="select(key)"
            >
              {{ title }}
            </button>
          </view>
          <view v-if="policy === 'fixed'" class="choices tiers">
            <button
              v-for="(v, i) in info.holdingLevels"
              :key="v"
              :class="['pill', 'holding-vip' + (i + 1), { selected: draft.holdingRule === 'vip' + (i + 1) }]"
              :aria-label="'固定保护 ' + v + ' XLAN'"
              :aria-pressed="draft.holdingRule === 'vip' + (i + 1)"
              @click="draft.holdingRule = 'vip' + (i + 1)"
            >
              {{ v }}
            </button>
          </view>
          <view v-if="preview.holding" class="tiny muted holding-plan">
            <text class="block"
              >{{
                policy === 'follow'
                  ? '逐笔跟随已达到的最高持币档，未达 0.05 时不保护。'
                  : '总持有不超过所选门槛时，暂停自动抵扣。'
              }}VIP 还需满足交易量要求。</text
            >
            <text class="block"
              >门槛 {{ preview.holding.floor }} · 锁仓 {{ info.locked }} · 实际保留
              {{ preview.holding.keepFree }} XLAN</text
            >
          </view>
          <text v-else-if="policy === 'off'" class="tiny muted"
            >可按 VIP 持币门槛保留 XLAN，奖励池锁仓计入持有量。</text
          >
        </template>
        <view class="label"
          ><text class="small strong">保留可用余额</text
          ><text class="tiny muted">资金账户可用 {{ info.available }}</text></view
        >
        <view class="amount"
          ><input
            v-model="draft.reserve"
            aria-label="保留可用余额"
            class="limits-reserve"
            type="digit"
            placeholder="留空不保留"
            maxlength="24"
          /><text>XLAN</text></view
        >
        <view class="label"
          ><text class="small strong">每日抵扣上限</text
          ><text class="tiny muted">今日已用 {{ info.budget.used }}</text></view
        >
        <view class="amount"
          ><input
            v-model="draft.dailyLimit"
            aria-label="每日抵扣上限"
            class="limits-day"
            type="digit"
            placeholder="留空不限额"
            maxlength="24"
          /><text>XLAN</text></view
        >
        <text class="tiny muted">三个市场共用上限，每天北京时间 00:00 重置。</text>
        <view v-if="issue" class="small down">{{ issue }}</view>
        <view v-else class="bar small preview"
          ><text>按当前余额可用于抵扣</text
          ><text class="strong numeric">{{ preview.amount }} XLAN</text></view
        >
        <view class="bar">
          <button class="text-btn small limits-reset" @click="reset">全部关闭并重置</button>
          <button
            class="btn primary limits-review"
            :disabled="!preview.changed || !!issue || busy || frozen"
            @click="dialog = 'review'"
          >
            核对设置
          </button>
        </view>
      </view>
    </Sheet>
    <Sheet v-if="dialog === 'review'" title="确认抵扣规则" @close="close">
      <view class="editor">
        <view v-for="(title, k) in scopes" :key="k" class="bar small">
          <text>{{ title }}</text
          ><text>{{ xlanModes[info.scopes[k]] }} → {{ xlanModes[draft.scopes[k]] }}</text>
        </view>
        <view v-if="info.holdingLevels" class="bar small holding-review">
          <text>持币保护</text
          ><text>{{ holdingName(info.holdingRule) }} → {{ holdingName(draft.holdingRule) }}</text>
        </view>
        <view v-if="preview.holding" class="small muted"
          >本次试算的持币门槛为 {{ preview.holding.floor }} XLAN，锁仓已计入。可用余额中保留
          {{ preview.holding.keepFree }} XLAN。</view
        >
        <view class="bar small"
          ><text>保留余额</text><text>{{ info.reserve }} → {{ preview.rule.reserve }} XLAN</text></view
        >
        <view class="bar small"
          ><text>每日上限</text
          ><text>{{ info.dailyLimit ?? '不限' }} → {{ preview.rule.dailyLimit ?? '不限' }} XLAN</text></view
        >
        <view v-if="info.holdingLevels" class="bar small preview"
          ><text>当前可用于抵扣</text><text class="strong numeric">{{ preview.amount }} XLAN</text></view
        >
        <text class="small muted"
          >对下一笔成交生效，包含已挂单。修改规则不会清零今天已抵扣的 {{ info.budget.used }} XLAN。抵扣消耗的
          XLAN 将销毁。</text
        >
        <text v-if="bnb" class="small warn">{{ bnb }}优先使用 BNB 规则。</text>
        <view v-if="issue" class="small down">{{ issue }}</view>
        <view class="actions"
          ><button class="btn" @click="dialog = 'edit'">返回修改</button>
          <button class="btn primary limits-save" :disabled="busy || frozen || !!issue" @click="save">
            确认保存
          </button></view
        >
      </view>
    </Sheet>
    <Sheet v-if="dialog === 'history'" title="设置记录" @close="close">
      <text class="small muted">从变更后的下一笔成交开始执行。时间按本机时区显示。</text>
      <text v-if="!records.length" class="small block muted">尚未修改手续费设置。</text>
      <view v-for="r in records" :key="r.revision" class="change">
        <view class="bar small"
          ><text class="strong">#{{ r.revision }}{{ r.revision === info.revision ? ' · 生效中' : '' }}</text
          ><text class="tiny muted">{{ stamp(r.createdMs) }}</text></view
        >
        <view class="bar small"
          ><text v-for="(title, k) in scopes" :key="k">{{ title }} {{ xlanModes[r.scopes[k]] }}</text></view
        >
        <text class="small muted block"
          >保留 {{ r.reserve }} XLAN ·
          {{ r.dailyLimit === null ? '每日不限额' : '每日上限 ' + r.dailyLimit + ' XLAN' }}</text
        >
        <text v-if="info.holdingLevels" class="small muted block"
          >持币保护 · {{ holdingName(r.holdingRule) }}</text
        >
        <button
          v-if="!sameRules(r, info)"
          class="text-btn small limits-reuse"
          :disabled="busy || frozen"
          @click="open(r)"
        >
          按此版本修改 ›
        </button>
      </view>
      <text v-if="historyError" class="small down block">{{ historyError }}</text>
      <button v-if="next" class="text-btn limits-more" :disabled="reading" @click="more">
        {{ reading ? '核对中…' : '更早记录' }}
      </button>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, watch, onBeforeUnmount } from 'vue'
import { holdingName } from '../../../shared/security/xlan-holding.js'
import Sheet from '../Sheet.vue'
import { request } from '../../services/platform.js'
import { xlanModes } from '../../utils/xlan.js'
import { scopes, previewRules, sameRules, ruleDraft, validChanges, uniform } from '../../utils/xlanRules.js'
import { stamp } from '../../utils/format.js'
const props = defineProps({ info: Object, busy: Boolean, frozen: Boolean, bnb: String })
const emit = defineEmits(['submit'])
const dialog = ref(''),
  draft = ref(null),
  base = ref(null)
const records = ref([]),
  next = ref(null),
  reading = ref(false),
  historyError = ref('')
const policies = { off: '关闭', follow: '自动跟随', fixed: '固定门槛' }
const policy = computed(() =>
  draft.value?.holdingRule?.startsWith('vip') ? 'fixed' : draft.value?.holdingRule
)
function select(key) {
  if (key !== policy.value) draft.value.holdingRule = key === 'fixed' ? 'vip1' : key
}
const percent = computed(() =>
  Math.min(100, (100 * Number(props.info.budget.used)) / Number(props.info.dailyLimit || 1))
)
const preview = computed(() => previewRules(base.value, draft.value))
const issue = computed(() =>
  base.value?.revision !== props.info.revision ? '设置已更新，请关闭后重新核对。' : preview.value.error
)
let generation = 0
function close() {
  dialog.value = ''
  generation++
  reading.value = false
}
onBeforeUnmount(close)
watch(() => props.info.owner, close)
watch(
  () => props.info,
  (info) => {
    if (!dialog.value) return
    if (dialog.value === 'history') {
      history()
      return
    }
    if (base.value?.revision === info.revision) {
      if (
        dialog.value === 'review' &&
        (info.available !== base.value.available ||
          info.locked !== base.value.locked ||
          info.budget.used !== base.value.budget.used)
      )
        dialog.value = 'edit'
      base.value = info
    }
  }
)
function open(r) {
  close()
  base.value = props.info
  draft.value = ruleDraft(r?.scopes ? r : props.info)
  dialog.value = 'edit'
}
function reset() {
  draft.value = {
    scopes: { spot: 'off', margin: 'off', perp: 'off' },
    reserve: '0',
    dailyLimit: '',
    holdingRule: 'off'
  }
}
function save() {
  if (props.frozen || props.busy || issue.value || !preview.value.changed) return
  const { body, rule } = preview.value
  close()
  emit('submit', { owner: base.value.owner, version: base.value.revision, body, rule })
}
function history() {
  close()
  records.value = props.info.changes.items
  next.value = props.info.changes.next
  historyError.value = ''
  dialog.value = 'history'
}
async function more() {
  if (!next.value || reading.value) return
  const turn = ++generation
  const before = next.value
  reading.value = true
  historyError.value = ''
  try {
    const p = await request('/fees/xlan?changesBefore=' + before)
    if (turn !== generation) return
    if (p.owner !== props.info.owner || !validChanges(p.changes, before)) throw Error('设置记录核对失败')
    records.value = [...records.value, ...p.changes.items]
    next.value = p.changes.next
  } catch (e) {
    if (turn === generation) historyError.value = e.message
  } finally {
    if (turn === generation) reading.value = false
  }
}
</script>
<style scoped>
.limit-card {
  margin-top: 8px;
  line-height: 1.55;
  border-top: 1px solid #eceef1;
  padding-top: 9px;
}
.scope-tags {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  margin-bottom: 10px;
}
.scope-tags > view {
  text-align: center;
}
.scope-tags > view + view {
  border-left: 1px solid #eee;
}
.bar,
.label {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 4px;
}
.summary {
  margin-top: 4px;
}
.track {
  margin: 7px 0;
  background: #edf0f3;
  height: 4px;
  border-radius: 2px;
  overflow: hidden;
}
.track > view {
  height: 100%;
  background: #e9b113;
}
.text-btn,
.btn {
  margin: 0;
  min-height: 34px;
}
.editor {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 7px;
}
.scope-row,
.choices,
.actions {
  display: grid;
  align-items: center;
  gap: 6px;
}
.scope-row {
  grid-template-columns: 36px minmax(0, 1fr);
}
.choices {
  grid-template-columns: 0.8fr 1fr 1.17fr;
  padding: 3px;
  background: #f4f5f7;
  border-radius: 6px;
  gap: 1px;
}
.choices.policies {
  grid-template-columns: repeat(3, minmax(0, 1fr));
}
.choices.tiers {
  grid-template-columns: repeat(5, minmax(0, 1fr));
}
.holding-summary {
  margin-top: 3px;
  color: #536173;
}
.holding-plan {
  line-height: 1.6;
}
.pill {
  padding: 0;
  margin: 0;
  color: #586473;
  line-height: 32px;
  border: 1px solid transparent;
  border-radius: 5px;
  text-align: center;
  background: transparent;
  font-size: 13px;
}
.pill:after {
  border: none;
}
.pill.selected {
  background: white;
  color: #181a20;
  font-weight: 650;
  border-color: #edbd3b;
}
.label {
  margin-top: 3px;
}
.amount {
  display: flex;
  align-items: center;
  gap: 5px;
  background: #f4f5f7;
  border-radius: 6px;
  padding: 9px 11px;
  font-size: 14px;
  font-weight: 600;
}
.amount input {
  min-width: 0;
  flex: 1;
  font-size: 16px;
  font-weight: 500;
  height: 25px;
}
.preview,
.warn {
  padding: 9px 10px;
  background: #fff8e2;
  border-radius: 5px;
}
.change {
  border-bottom: 1px solid #edf0f2;
  padding: 12px 0;
}
.change .bar {
  margin-bottom: 5px;
}
.actions {
  grid-template-columns: 1fr 1.3fr;
  margin-top: 6px;
}
</style>
