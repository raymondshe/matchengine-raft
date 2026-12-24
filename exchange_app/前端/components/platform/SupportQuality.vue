<template>
  <view class="quality-bar">
    <view class="quality-info" @click="open">
      <text class="small">{{ q.status === 'eligible' ? '本次服务怎么样？' : qualityStatus[q.status] }}</text>
      <text class="tiny muted">{{
        q.status === 'eligible'
          ? '最后答复 · ' + q.agentName
          : q.stars + ' 星 · ' + (q.solved ? '首次已解决' : '首次未解决')
      }}</text>
    </view>
    <button
      v-if="destination"
      class="text-btn small"
      :disabled="saving || locked"
      @click="emit('choose', destination)"
    >
      {{ callback ? '原会话' : '查看回访' }}
    </button>
    <button
      :class="['btn', 'quality-open', actionable ? 'primary' : 'secondary']"
      :disabled="saving || locked"
      @click="open"
    >
      {{ q.status === 'eligible' ? '评价服务' : finalizable ? '确认结果' : '查看评价' }}
    </button>
  </view>
  <Sheet
    v-if="shown"
    :title="q.status === 'eligible' ? '评价本次服务' : finalizable ? '确认回访结果' : '服务评价'"
    @close="close"
  >
    <view v-if="q.status === 'eligible'" class="quality-form">
      <text class="small muted">最后答复人 · {{ q.agentName }}</text>
      <view class="stars">
        <button
          v-for="n in 5"
          :key="n"
          :aria-label="n + ' 星'"
          :class="{ lit: draft.stars >= n }"
          @click="draft.stars = n"
        >
          ★
        </button>
        <text class="small">{{ labels[draft.stars] }}</text>
      </view>
      <text class="h3">问题解决了吗？</text>
      <view class="choices">
        <button
          v-for="item in results"
          :key="item.label"
          :class="['chip', { picked: draft.solved === item.value }]"
          @click="chooseResult(item.value)"
        >
          {{ item.label }}
        </button>
      </view>
      <button
        v-if="draft.solved === false"
        :class="['ask-return', { picked: draft.requested }]"
        role="checkbox"
        :aria-checked="draft.requested"
        @click="draft.requested = !draft.requested"
      >
        <text class="tick">{{ draft.requested ? '✓' : '' }}</text
        >希望管理员通过站内消息回访
      </button>
      <view class="choices tags">
        <button
          v-for="(name, key) in qualityTags"
          :key="key"
          :class="['chip', { picked: draft.tag === key }]"
          @click="draft.tag = draft.tag === key ? '' : key"
        >
          {{ name }}
        </button>
      </view>
      <textarea
        v-model="draft.note"
        class="rating-note"
        maxlength="300"
        placeholder="补充说明（选填，最多 300 字）"
      />
      <text class="tiny muted">仅你和管理员可见，提交后无法修改。请勿填写密码、验证码、私钥或助记词。</text>
      <button
        class="btn primary submit-rating"
        :disabled="saving || locked || !draft.stars || draft.solved === null"
        @click="submitRating"
      >
        提交评价
      </button>
    </view>
    <view v-else class="quality-form">
      <text class="h3">{{ q.stars }} 星 · {{ q.agentName }}</text>
      <text class="small muted"
        >{{ q.solved ? '首次已解决' : '首次未解决' }}{{ q.tag ? ' · ' + qualityTags[q.tag] : '' }} ·
        {{ qualityStatus[q.status] }}</text
      >
      <text v-if="q.note" class="summary-note">{{ q.note }}</text>
      <template v-if="finalizable">
        <text v-if="stale" class="small">回访有新进展，请返回会话查看后再确认。</text>
        <template v-else>
          <text class="small"
            >{{
              callback ? '问题仍未解决时，可返回会话继续留言。' : '仍需回访时，请等待管理员发来站内消息。'
            }}确认已解决或撤回请求后，本次回访将结束。</text
          >
          <button
            class="btn primary confirm-solved"
            :disabled="saving || locked"
            @click="resolve('confirmed')"
          >
            确认已解决
          </button>
          <button class="text-btn" :disabled="saving || locked" @click="resolve('withdrawn')">
            撤回回访请求
          </button>
        </template>
      </template>
      <button class="btn secondary" :disabled="saving" @click="close">返回会话</button>
    </view>
  </Sheet>
</template>
<script setup>
import { ref, reactive, computed } from 'vue'
import Sheet from '../Sheet.vue'
import {
  ratingBody,
  confirmationBody,
  qualityTags,
  qualityStatus
} from '../../../shared/security/support-quality.js'
import { runBusy, supportCommand, profile } from '../../services/platform.js'
const props = defineProps({ q: Object, owner: String, ticket: String, last: String, locked: Boolean })
const emit = defineEmits(['overlay', 'choose', 'changed', 'review'])
const draft = reactive({ stars: 0, solved: null, requested: false, tag: '', note: '' })
const shown = ref(false),
  saving = ref(false),
  snapshot = ref('')
const callback = computed(() => props.q.room === props.ticket)
const destination = computed(() => (callback.value ? props.q.ticket : props.q.room))
const finalizable = computed(
  () => props.q.status === 'waiting' || (callback.value && props.q.status === 'contacted')
)
const actionable = computed(() => props.q.status === 'eligible' || finalizable.value)
const revision = () => [props.q.status, props.q.room, props.last, props.q.replySeq].join('|')
const stale = computed(() => snapshot.value !== revision())
const labels = ['请评分', '很不满意', '不满意', '一般', '满意', '非常满意']
const results = [
  { value: true, label: '已解决' },
  { value: false, label: '未解决' }
]
function chooseResult(solved) {
  if (draft.solved !== solved) draft.requested = false
  draft.solved = solved
}
function open() {
  if (callback.value && finalizable.value) return emit('review')
  show()
}
function show() {
  if (props.locked || saving.value || shown.value) return
  snapshot.value = revision()
  shown.value = true
  emit('overlay', true)
}
function close() {
  if (!shown.value) return false
  if (!saving.value) {
    shown.value = false
    emit('overlay', false)
  }
  return true
}
defineExpose({ close, show })
function send(make) {
  runBusy(saving, async () => {
    if (props.locked || stale.value || profile.value?.user?.id !== props.owner)
      throw Error('会话已更新，请重新打开')
    const body = make()
    const receipt = await supportCommand(body)
    if (receipt?.ticket !== body.ticket || receipt.operation !== body.kind)
      throw Error('回执未核实，请刷新会话')
    shown.value = false
    emit('overlay', false)
    emit('changed')
  })
}
const submitRating = () => send(() => ratingBody(props.q, draft))
const resolve = (action) => send(() => confirmationBody(props.q, props.ticket, props.last, action))
</script>
<style scoped>
.quality-bar,
.stars,
.choices,
.ask-return {
  display: flex;
  align-items: center;
  gap: 8px;
}
.quality-bar {
  padding: 10px 12px;
  border-top: 1px solid var(--line);
  background: white;
  flex-wrap: wrap;
}
.quality-info,
.quality-form {
  display: flex;
  flex-direction: column;
  gap: 4px;
  overflow-wrap: anywhere;
  min-width: 0;
}
.quality-info {
  flex: 1;
  cursor: pointer;
}
.quality-form {
  gap: 13px;
}
.quality-open {
  width: auto;
  padding: 0 13px;
  min-height: 34px;
  font-size: 13px;
}
.choices {
  flex-wrap: wrap;
}
.choices .chip {
  flex: 1;
  white-space: nowrap;
  min-height: 36px;
  border: 1px solid transparent;
}
.tags {
  gap: 5px;
}
.tags .chip {
  font-size: 12px;
  padding: 0 5px;
  min-height: 30px;
}
.stars {
  gap: 3px;
}
.stars button {
  font-size: 30px;
  color: #d9dee5;
  line-height: 42px;
  width: 36px;
  background: transparent;
  padding: 0;
}
.stars .lit {
  color: #e6ac00;
}
.stars text {
  margin-left: 9px;
}
.choices .picked,
.ask-return.picked {
  background: #fff9e5;
  border-color: #eabd29;
  color: #302706;
}
.ask-return,
.rating-note,
.summary-note {
  background: #f6f7f9;
  border: 1px solid transparent;
  border-radius: 6px;
  padding: 10px;
  line-height: 1.5;
  font-size: 14px;
  text-align: left;
  width: 100%;
  box-sizing: border-box;
}
.rating-note {
  height: 84px;
}
.tick {
  height: 16px;
  width: 16px;
  line-height: 16px;
  text-align: center;
  border: 1px solid #acb2bc;
  border-radius: 3px;
}
.picked .tick {
  background: #fcd535;
  border-color: #eabd29;
}
.summary-note {
  white-space: pre-wrap;
}
</style>
