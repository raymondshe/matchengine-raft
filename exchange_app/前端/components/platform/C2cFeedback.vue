<template>
  <view class="feedback-panel stack">
    <template v-if="mode === 'order'">
      <view v-if="detail" class="feedback-editor stack">
        <text v-if="detail.mine?.state === 'removed'" class="small"
          >平台已移除本单评价。{{ detail.mine.decision }}</text
        >
        <text v-else-if="!detail.eligible && !detail.mine" class="small muted"
          >订单成交或进入托管申诉后可评价对方。</text
        >
        <template v-else>
          <view class="feedback-options"
            ><button
              v-for="(label, key) in ratings"
              :key="key"
              :class="['chip', { on: draft.rating === key }]"
              :aria-pressed="draft.rating === key"
              @click="pickRating(key)"
            >
              {{ label }}
            </button></view
          >
          <view class="feedback-options"
            ><button
              v-for="(label, key) in feedbackTags[draft.rating]"
              :key="key"
              :class="['chip', { on: draft.tags.includes(key) }]"
              @click="tag(key)"
            >
              {{ label }}
            </button></view
          >
          <view class="field">
            <textarea
              v-model="draft.text"
              class="feedback-text"
              maxlength="500"
              auto-height
              :placeholder="
                draft.rating === 'negative' ? '请用至少 10 个字描述交易经过' : '描述本次交易体验（选填）'
              "
            />
          </view>
          <text class="tiny muted">评价会公开展示，请勿填写支付账号、流水号或联系方式。</text>
          <view class="feedback-options"
            ><button :class="['chip', { on: draft.anonymous }]" @click="draft.anonymous = true">
              匿名评价</button
            ><button :class="['chip', { on: !draft.anonymous }]" @click="draft.anonymous = false">
              显示昵称
            </button></view
          >
          <text v-if="detail.mine?.reply" class="small">对方回复 · {{ detail.mine.reply }}</text>
          <text v-if="detail.mine?.state === 'deleted'" class="small muted"
            >这条评价已删除，可重新发布。</text
          >
          <view class="feedback-options">
            <button class="btn primary" :disabled="busy" @click="publish">
              {{ detail.mine?.state === 'visible' ? '保存修改' : '发布评价' }}
            </button>
            <button
              v-if="detail.mine?.state === 'visible'"
              class="btn outline"
              :disabled="busy"
              @click="removeOwn"
            >
              {{ deleting ? '确认删除本条评价' : '删除评价' }}
            </button>
            <button v-if="deleting" class="text-btn" @click="deleting = false">取消删除</button>
          </view>
        </template>
      </view>
    </template>
    <template v-else>
      <view v-if="mode === 'received'" class="feedback-options">
        <button class="chip" :class="{ on: !appeals }" @click="appeals = false">收到的评价</button>
        <button class="chip" :class="{ on: appeals }" @click="appeals = true">我的复核申请</button>
      </view>
      <template v-if="!appeals">
        <view v-if="score" class="section-head feedback-score"
          ><text class="h3">{{ scoreLabel(score) }}</text
          ><text class="small muted">好评 {{ score.positive }} · 差评 {{ score.negative }}</text></view
        >
        <view class="feedback-options"
          ><button
            v-for="(label, key) in filters"
            :key="key"
            :class="['chip', { on: filter === key }]"
            @click="filter = key"
          >
            {{ label }}
          </button></view
        >
        <view v-for="r in rows" :key="r.id" class="feedback-card">
          <view class="section-head"
            ><text class="strong">{{ r.anonymous ? '匿名用户' : r.nickname }}</text
            ><text class="small" :class="r.rating === 'positive' ? 'up' : 'down'">{{
              ratings[r.rating]
            }}</text></view
          >
          <text class="tiny muted">{{ r.day }}</text>
          <view v-if="r.tags.length" class="feedback-options"
            ><text v-for="t in r.tags" :key="t" class="tiny tag">{{
              feedbackTags[r.rating][t]
            }}</text></view
          >
          <text v-if="r.text" class="small block feedback-body" selectable>{{ r.text }}</text>
          <text v-if="r.reply" class="small block feedback-response" selectable
            >交易对方回复 · {{ r.reply }}</text
          >
          <template v-if="mode === 'received'">
            <view class="feedback-options"
              ><button class="text-btn" @click="start(r, 'reply')">
                {{ r.reply ? '修改回复' : '回复评价' }}
              </button>
              <button v-if="!r.appealState" class="text-btn" @click="start(r, 'appeal')">申请复核</button>
              <button v-else-if="r.ticket" class="text-btn" @click="$emit('contact', r.ticket)">
                {{ feedbackCases[r.appealState] }} · 联系客服
              </button></view
            >
            <view v-if="editing === r.id" class="stack feedback-action">
              <view class="field">
                <textarea
                  v-model="note"
                  maxlength="500"
                  auto-height
                  :placeholder="
                    action === 'reply'
                      ? '填写公开回复，清空可移除已有回复'
                      : '向客服说明申请移除本版评价的原因'
                  "
                />
              </view>
              <view class="feedback-options"
                ><button class="btn primary" :disabled="busy" @click="submitAction(r)">
                  {{ action === 'reply' ? '保存回复' : '提交复核申请' }}</button
                ><button class="chip" @click="editing = ''">取消</button></view
              >
            </view>
          </template>
        </view>
      </template>
      <template v-else>
        <view v-for="r in rows" :key="r.appeal" class="feedback-card">
          <view class="section-head"
            ><text class="strong">评价复核 #{{ r.appeal }}</text
            ><text class="small">{{ feedbackCases[r.state] }}</text></view
          >
          <text class="small block">{{ ratings[r.rating] }} · {{ r.text || '仅评分' }}</text
          ><text class="small block">申请说明 · {{ r.reason }}</text>
          <text v-if="r.decision" class="small block">处理意见 · {{ r.decision }}</text>
          <view class="feedback-options"
            ><button v-for="(id, i) in r.evidence" :key="id" class="chip" @click="showFile(r, id)">
              查看凭证 {{ i + 1 }}
            </button>
            <button
              v-if="r.state === 'open' && r.evidence.length < 6"
              class="chip"
              :disabled="busy"
              @click="upload(r)"
            >
              上传复核凭证
            </button>
            <button class="text-btn" @click="$emit('contact', r.ticket)">查看客服会话</button></view
          >
          <view v-if="picture?.appeal === r.appeal"
            ><image :src="picture.src" mode="widthFix" class="feedback-image" /><button
              class="text-btn"
              @click="picture = null"
            >
              收起图片
            </button></view
          >
        </view>
      </template>
      <text v-if="!busy && !error && !rows.length" class="small muted">{{
        appeals ? '暂无复核申请' : '暂无符合条件的评价'
      }}</text>
      <button v-if="next" class="chip" :disabled="busy" @click="load(true)">查看更早记录</button>
    </template>
    <text v-if="busy" class="small muted" role="status">正在核对…</text>
    <text v-if="notice" role="status" class="small">{{ notice }}</text>
    <text v-if="error" role="alert" class="small down">{{ error }}</text>
    <button v-if="!busy" class="text-btn feedback-refresh" @click="load(false)">
      刷新{{ appeals ? '复核记录' : '评价' }}
    </button>
  </view>
</template>
<script setup>
import { ref, watch, onScopeDispose } from 'vue'
import { chooseEvidence } from '../../services/c2cEvidence.js'
import { request, command, token, uploadFeedbackEvidence } from '../../services/platform.js'
import {
  feedbackTags,
  feedbackCases,
  ratingTerms,
  scoreLabel,
  feedbackDraft,
  validFeedback,
  validFeedbackCase,
  feedbackAck
} from '../../utils/c2cFeedback.js'
const p = defineProps({ mode: String, target: String, owner: String })
const emit = defineEmits(['changed', 'contact'])
const ratings = { positive: '好评', negative: '差评' },
  filters = { all: '全部', ...ratings }
const filter = ref('all'),
  appeals = ref(false),
  score = ref(null),
  rows = ref([]),
  next = ref(null),
  detail = ref(null),
  draft = ref(feedbackDraft())
const picture = ref(null)
const busy = ref(false),
  error = ref(''),
  notice = ref(''),
  editing = ref(''),
  action = ref(''),
  note = ref(''),
  deleting = ref(false)
let version = 0
function pickRating(value) {
  if (draft.value.rating !== value) {
    draft.value.rating = value
    draft.value.tags = []
  }
}
function tag(key) {
  const list = draft.value.tags
  if (list.includes(key)) draft.value.tags = list.filter((t) => t !== key)
  else if (list.length < 3) draft.value.tags = [...list, key]
  else error.value = '最多可选三个标签'
}
async function load(more = false) {
  const current = ++version
  error.value = ''
  busy.value = true
  try {
    if (p.mode === 'order') {
      const r = await request('/c2c/feedback/orders/' + encodeURIComponent(p.target))
      if (current !== version) return
      if (
        r.owner !== p.owner ||
        r.order !== p.target ||
        typeof r.eligible !== 'boolean' ||
        (r.mine !== null && !validFeedback(r.mine, true))
      )
        throw Error('评价与本次订单或账户不符')
      detail.value = r
      draft.value = feedbackDraft(r.mine)
    } else {
      const own = p.mode === 'received'
      const path = appeals.value
        ? '/c2c/feedback/appeals'
        : own
          ? '/c2c/feedback/received'
          : '/c2c/feedback/profiles/' + encodeURIComponent(p.target)
      const cursor = more ? next.value : null
      const page = await request(
        path +
          '?limit=15' +
          (cursor ? '&before=' + encodeURIComponent(cursor) : '') +
          (!appeals.value && filter.value !== 'all' ? '&rating=' + filter.value : '')
      )
      if (current !== version) return
      if (
        page.owner !== (own ? p.owner : null) ||
        !Array.isArray(page.items) ||
        (appeals.value
          ? page.scope !== 'mine' || !page.items.every(validFeedbackCase)
          : page.subject !== (own ? p.owner : p.target) ||
            page.rating !== (filter.value === 'all' ? null : filter.value) ||
            !scoreLabel(page.score) ||
            !page.items.every((r) => validFeedback(r, own)))
      )
        throw Error('评价列表与当前查询不符')
      score.value = page.score
      rows.value = more ? [...rows.value, ...page.items] : page.items
      next.value = page.next
    }
  } catch (e) {
    if (current === version) error.value = e.message
  } finally {
    if (current === version) busy.value = false
  }
}
watch(
  () => [p.mode, p.target, p.owner, token.value, appeals.value, filter.value],
  () => {
    picture.value = null
    detail.value = null
    rows.value = []
    score.value = null
    next.value = null
    editing.value = ''
    deleting.value = false
    notice.value = ''
    load()
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(() => {
  version++
})
async function save(key, body, id, success) {
  if (busy.value) return
  const current = version
  busy.value = true
  error.value = ''
  notice.value = ''
  try {
    const r = await command({ kind: 'c2c_feedback_' + key, ...body })
    if (current !== version) return
    if (!feedbackAck(r, key, p.owner, id, body.expected))
      throw Error('评价回执与当前操作不符，请刷新核对')
    editing.value = ''
    deleting.value = false
    notice.value = success
    emit('changed')
    await load()
  } catch (e) {
    if (current === version) error.value = e.message
  } finally {
    if (current === version) busy.value = false
  }
}
async function showFile(r, id) {
  const current = version
  try {
    const file = await request('/c2c/feedback/appeals/' + r.appeal + '/evidence/' + id)
    if (version !== current) return
    if (
      file.owner !== p.owner ||
      file.appeal !== r.appeal ||
      file.id !== id ||
      file.mime !== 'image/jpeg'
    )
      throw Error('图片与本案不符')
    picture.value = { appeal: r.appeal, src: 'data:image/jpeg;base64,' + file.base64 }
  } catch (e) {
    if (current === version) error.value = e.message
  }
}
async function upload(r) {
  if (busy.value) return
  const current = version
  try {
    error.value = ''
    busy.value = true
    const file = await chooseEvidence()
    if (!file || current !== version) return
    const ack = await uploadFeedbackEvidence(r.appeal, file)
    if (current !== version) return
    if (ack.owner !== p.owner || ack.appeal !== r.appeal) throw Error('上传回执与当前申请不符')
    await load()
  } catch (e) {
    if (current === version) error.value = e.message
  } finally {
    if (current === version) busy.value = false
  }
}
function publish() {
  try {
    const mine = detail.value.mine
    save(
      'write',
      { order: p.target, expected: mine?.expected || '0', ...ratingTerms(draft.value) },
      mine?.id,
      '评价已发布'
    )
  } catch (e) {
    error.value = e.message
  }
}
function removeOwn() {
  if (!deleting.value) {
    deleting.value = true
    return
  }
  const mine = detail.value.mine
  save('delete', { order: p.target, expected: mine.expected }, mine.id, '评价已删除')
}
function start(r, key) {
  editing.value = r.id
  action.value = key
  note.value = key === 'reply' ? r.reply || '' : ''
  notice.value = ''
  error.value = ''
}
function submitAction(r) {
  const text = note.value.trim(),
    key = action.value
  if (!text && (key === 'appeal' || !r.reply)) {
    error.value = '请填写内容'
    return
  }
  save(
    key,
    { feedback: r.id, expected: r.expected, ...(key === 'appeal' ? { reason: text } : { text }) },
    r.id,
    key === 'appeal' ? '已创建客服复核会话' : '回复已保存'
  )
}
</script>
<style scoped>
.feedback-panel,
.feedback-editor,
.feedback-action,
.feedback-card {
  display: grid;
  gap: 10px;
}
.feedback-image {
  width: 100%;
  max-width: 430px;
}
.feedback-options {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  align-items: center;
}
.feedback-options .on {
  background: #fff1c6;
  color: #493a0b;
  border-color: #ebc457;
}
.feedback-card {
  border-top: 1px solid #e7eaee;
  padding: 12px 0;
  overflow-wrap: anywhere;
}
.feedback-response {
  border-left: 2px solid #e2e5e8;
  padding-left: 9px;
}
.feedback-body,
.feedback-response {
  white-space: pre-wrap;
}
.tag {
  background: #f4f5f7;
  padding: 3px 7px;
  border-radius: 4px;
}
.feedback-refresh {
  justify-self: start;
}
</style>
