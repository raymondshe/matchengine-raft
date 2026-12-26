<template>
  <AppShell secondary="客服中心">
    <view v-if="!token" class="page"><AuthBox /></view>
    <view v-else class="page chat-page">
      <view class="page-head">
        <text class="h1">客服中心</text>
        <button class="btn primary" @click="creating = true">新建会话</button>
      </view>
      <text v-if="error" class="warning-text">{{ error }}</text>
      <view :class="['chat-layout', { opened: !!selected }]">
        <view class="panel conversations">
          <view class="section-head">
            <text class="h3">我的会话</text>
            <text class="small muted">第 {{ trail.length + 1 }} 页</text>
          </view>
          <view class="support-lanes"
            ><button
              v-for="(name, k) in supportLanes"
              :key="k"
              :class="['chip', { on: lane === k }]"
              :aria-pressed="lane === k"
              @click="filter(k)"
            >
              {{ name }}
            </button></view
          >
          <button
            v-for="t in list"
            :key="t.id"
            :class="['thread', { chosen: selected === t.id }]"
            :aria-label="'打开会话 ' + t.subject"
            @click="choose(t.id)"
          >
            <view class="avatar"><Icon name="chat" color="#8a6813" /></view>
            <view class="grow">
              <view class="thread-meta">
                <text class="strong thread-subject">{{ t.subject }}</text>
                <text class="tiny muted thread-time">{{ short(t.updated) }}</text>
              </view>
              <view class="thread-meta">
                <text class="excerpt">{{ t.latest }}</text>
                <text v-if="t.unread" class="count">{{ t.unread }}</text>
              </view>
            </view>
          </button>
          <view v-if="trail.length || next" class="support-pages">
            <button class="chip" :disabled="reading || !trail.length" @click="pageTo(trail.slice(0, -1))">
              上一页会话
            </button>
            <button class="chip" :disabled="reading || !next" @click="pageTo([...trail, next])">
              下一页会话
            </button>
          </view>
          <Empty
            v-if="!list.length && !reading"
            title="暂无客服会话"
            note="可就充值、订单或账户问题联系平台客服"
            icon="chat"
          />
        </view>
        <view class="panel room">
          <template v-if="selected">
            <view class="room-head">
              <button class="text-btn" @click="leave">会话列表</button>
              <view class="grow">
                <text class="h3">{{ thread?.subject || '客服会话' }}</text>
                <text class="tiny muted">
                  <template v-if="thread?.agent">{{ thread.agent_name || '客服已接入' }} · </template>
                  <template v-else-if="state === 'open'">待客服接入 · </template>
                  {{ state === 'closed' ? '已结束' : state === 'open' ? '处理中' : '读取中' }}
                </text>
              </view>
              <button v-if="caseReceipt" class="text-btn case-card-open" @click="receiptOpen = true">
                {{ receiptNames[caseReceipt.key.type] }}
              </button>
              <button v-if="thread?.linked" class="text-btn" @click="orderReceipt = thread.linked">
                订单回执
              </button>
              <button v-if="state === 'open' && quality?.room !== selected" class="chip" @click="finish = true">结束</button>
            </view>
            <scroll-view class="log" scroll-y :scroll-into-view="anchor">
              <view class="log-inner">
                <button v-if="more" class="text-btn older" @click="older">查看更早消息</button>
                <view v-for="(m, i) in messages" :key="m.cursor" :id="'msg-' + m.cursor">
                  <text v-if="i === 0 || m.created - messages[i - 1].created >= 300" class="time">
                    {{ when(m.created) }}
                  </text>
                  <view :class="['message', { mine: m.sender === profile?.user.id }]">
                    <view class="mini-avatar">{{ m.sender === profile?.user.id ? '我' : '服' }}</view>
                    <view class="bubble-wrap">
                      <text class="tiny muted">{{ m.nick }}</text>
                      <template v-if="m.image">
                        <button v-if="thumbnail(m,photoTime)" class="chat-image" aria-label="查看聊天图片" @click="photos?.show(m)">
                          <image :src="thumbnail(m,photoTime)" mode="aspectFit" :style="thumbSize(m.image)" />
                        </button>
                        <text v-else class="bubble muted small">{{photoCaption(m,photoTime)}}</text>
                      </template>
                      <text v-else class="bubble" selectable>{{ m.body }}</text>
                      <text v-if="m.sender === owner" class="tiny muted message-seen">{{
                        confirmedThrough(m.cursor, peerSeen) ? '客服已读' : '已发送'
                      }}</text>
                    </view>
                  </view>
                </view>
                <view id="support-log-end" class="support-log-end" />
              </view>
            </scroll-view>
            <button v-if="newBelow" class="text-btn support-new" @click="goLatest">查看新消息</button>
            <SupportPhotos v-if="owner && thread && !protectedChat" ref="photos" :key="owner+selected" :ticket="selected" :owner="owner"
              :messages="messages" :can-send="state==='open'" :clock="photoTime"
              @overlay="photoOverlay=$event" @busy="photoBusy=$event" @changed="update"/>
            <SupportQuality v-if="quality && owner && token" ref="qualityPanel" :key="owner+selected+'quality'"
              :q="quality" :ticket="selected" :owner="owner" :last="messages[messages.length-1]?.cursor"
              :locked="busy || photoBusy" @overlay="qualityOverlay=$event" @choose="choose" @changed="update" @review="reviewLatest" />
            <view v-if="state === 'open'" class="composer">
              <button v-if="thread && !protectedChat" class="chat-attach" aria-label="选择图片" :disabled="busy||photoBusy" @click="photos?.choose()">
                <Icon name="photo" :size="23"/>
              </button>
              <input
                v-model="draft"
                maxlength="3000"
                placeholder="输入消息"
                confirm-type="send"
                @confirm="send"
              />
              <button class="btn primary" :disabled="busy || photoBusy || !draft.trim()" @click="send">发送</button>
            </view>
          </template>
          <Empty v-else title="选择会话查看消息" icon="chat" />
        </view>
      </view>
    </view>
    <SupportRecordPicker v-if="picking && token && owner" @close="picking = false" @select="pickReceipt" />
    <SupportReceiptStart
      v-if="receiptDraft && owner && token"
      :receipt="receiptDraft"
      @close="receiptDraft = null"
      @open="choose"
    />
    <Sheet v-if="receiptOpen && caseReceipt && token" title="关联业务凭证" @close="receiptOpen = false">
      <SupportReceipt :card="caseReceipt" />
      <template v-if="caseReceipt.key.type === 'order'">
        <button class="chip case-fills" @click="showFills = !showFills">
          {{ showFills ? '收起逐笔成交' : '查看委托逐笔成交' }}
        </button>
        <OrderFills v-if="showFills" :order-id="caseReceipt.key.id" :allow-support="false" />
      </template>
    </Sheet>
    <Sheet v-if="orderReceipt && profile && token" title="C2C 订单回执" @close="orderReceipt = ''"
      ><C2cOrderReceipt :id="orderReceipt" :owner="profile.user.id"
    /></Sheet>
    <Sheet v-if="creating" title="新建客服会话" @close="creating = false">
      <button
        class="chip pick-support-record"
        @click="openPicker"
      >
        选择业务回执
      </button>
      <view class="form-row">
        <text class="label">问题类型</text>
        <SelectBox v-model="subject" :options="subjects" />
      </view>
      <view class="form-row">
        <text class="label">问题描述</text>
        <textarea
          v-model="first"
          class="description"
          maxlength="3000"
          placeholder="描述问题，可附订单号或交易哈希"
        />
      </view>
      <button class="btn primary wide" :disabled="busy || !first.trim()" @click="create">联系客服</button>
    </Sheet>
    <Sheet v-if="finish" title="结束本次会话" @close="finish = false">
      <text class="form-tip">消息记录将保留，可以重新发起客服会话。</text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="closeRoom">确认结束</button>
    </Sheet>
  </AppShell>
</template>
<script setup>
import { ref, computed, nextTick, watch } from 'vue'
import { onLoad, onShow, onHide, onUnload, onBackPress } from '@dcloudio/uni-app'
import AppShell from '../../components/AppShell.vue'
import SelectBox from '../../components/platform/SelectBox.vue'
import AuthBox from '../../components/platform/AuthBox.vue'
import Sheet from '../../components/Sheet.vue'
import Icon from '../../components/Icon.vue'
import C2cOrderReceipt from '../../components/platform/C2cOrderReceipt.vue'
import SupportQuality from '../../components/platform/SupportQuality.vue'
import SupportPhotos from '../../components/platform/SupportPhotos.vue'
import {thumbnail,photoCaption,fitPhoto} from '../../../shared/security/support-photos.js'
import SupportReceipt from '../../components/platform/SupportReceipt.vue'
import SupportRecordPicker from '../../components/platform/SupportRecordPicker.vue'
import OrderFills from '../../components/chart/OrderFills.vue'
import SupportReceiptStart from '../../components/platform/SupportReceiptStart.vue'
import Empty from '../../components/Empty.vue'
import { token, profile, refresh, supportCommand, request, when, runBusy } from '../../services/platform.js'
import {
  messageEndVisible,
  confirmedThrough,
  receiptFromRoute,
  supportLanes,
  validInbox,
  receiptNames
} from '../../utils/support.js'
import { chartDate } from '../../utils/chart.js'
import { toast } from '../../utils/format.js'
const quality=ref(null),qualityPanel=ref(null),qualityOverlay=ref(false)
const photos=ref(null),photoTime=ref(Date.now()),photoOverlay=ref(false),photoBusy=ref(false),protectedChat=ref(false)
function thumbSize(p){
  const {width,height}=fitPhoto(p.width,p.height,166,176)
  return {width:Math.max(80,width)+'px',height:Math.max(64,height)+'px'}
}
const picking = ref(false),
  showFills = ref(false)
function openPicker() {
  creating.value = false
  picking.value = true
}
function pickReceipt(key) {
  picking.value = false
  receiptDraft.value = key
}
function receiptOverlaySource() {
  return receiptOpen.value ? caseReceipt.value?.key?.id : ''
}
const subjects = ['账户与安全', '充值与划转', 'C2C 买币', '交易订单', '其他问题']
const subject = ref(subjects[0]),
  list = ref([]),
  selected = ref(''),
  thread = ref(null)
const lane = ref('all'),
  trail = ref([]),
  next = ref(''),
  reading = ref(false)
const draft = ref(''),
  first = ref(''),
  creating = ref(false),
  finish = ref(false),
  busy = ref(false),
  error = ref('')
const messages = ref([]),
  more = ref(false),
  state = ref('open'),
  anchor = ref(''),
  olderBusy = ref(false)
const orderReceipt = ref(''),
  caseReceipt = ref(null),
  receiptOpen = ref(false),
  receiptDraft = ref(null),
  peerSeen = ref('0')
const owner = computed(() => profile.value?.user?.id)
let timer,
  active = false,
  version = 0,
  polling = 0
watch(receiptOverlaySource, () => {
  showFills.value = false
})
const newBelow = ref(false)
function uncovered() {
  return (
    active &&
    !(typeof document !== 'undefined' && document.hidden) &&
    !photoOverlay.value &&
    !qualityOverlay.value &&
    !receiptOpen.value &&
    !orderReceipt.value &&
    !creating.value &&
    !finish.value &&
    !receiptDraft.value &&
    !picking.value
  )
}
function tailVisible(seq) {
  if (!seq || !uncovered() || olderBusy.value) return Promise.resolve(false)
  return new Promise((resolve) => {
    const q = uni.createSelectorQuery()
    q.select('.chat-page .log').boundingClientRect()
    q.select('#msg-' + seq).boundingClientRect()
    q.exec((rects) => {
      const [log, bubble] = rects || []
      resolve(messageEndVisible(log, bubble, uni.getSystemInfoSync().windowHeight))
    })
  })
}
async function reviewLatest() {
  const v = version, last = messages.value[messages.value.length - 1]?.cursor
  if (draft.value.trim()) return toast('请先发送或清空回访草稿')
  const visible = await tailVisible(last)
  if (v !== version || !uncovered()) return
  if (!visible || last !== messages.value[messages.value.length - 1]?.cursor) {
    await goLatest()
    return toast('请先查看最新消息，再确认结果')
  }
  newBelow.value = false
  qualityPanel.value?.show()
}
async function goLatest() {
  const v = version
  newBelow.value = false
  anchor.value = ''
  await nextTick()
  if (v === version && uncovered()) anchor.value = 'support-log-end'
}
function short(t) {
  const ts = t * 1000,
    day = chartDate(ts, 'Asia/Shanghai', 'YYYY-MM-DD'),
    current = Date.now()
  if (day === chartDate(current, 'Asia/Shanghai', 'YYYY-MM-DD'))
    return chartDate(ts, 'Asia/Shanghai', 'HH:mm')
  if (day === chartDate(current - 86400000, 'Asia/Shanghai', 'YYYY-MM-DD'))
    return '昨天 ' + chartDate(ts, 'Asia/Shanghai', 'HH:mm')
  return day
}
function resetRoom(id = '') {
  photoOverlay.value=photoBusy.value=protectedChat.value=false
  newBelow.value = false
  version++
  selected.value = id
  thread.value = null
  messages.value = []
  draft.value = ''
  anchor.value = ''
  more.value = false
  state.value = ''
  peerSeen.value = '0'
  quality.value = null
  qualityOverlay.value = false
  caseReceipt.value = null
  receiptOpen.value = false
  orderReceipt.value = ''
  finish.value = false
  olderBusy.value = false
  error.value = ''
}
function choose(id) {
  receiptDraft.value = null
  if (selected.value !== id) resetRoom(id)
  update()
}
function leave() {
  resetRoom()
  update()
}
function pageTo(cursors) {
  version++
  trail.value = cursors
  next.value = ''
  list.value = []
  error.value = ''
  update()
}
function filter(value) {
  if (lane.value === value) return
  lane.value = value
  pageTo([])
}
function applyUnread(uid, flag) {
  if (typeof flag === 'boolean' && profile.value?.user?.id === uid && profile.value.supportUnread !== flag) {
    profile.value = { ...profile.value, supportUnread: flag }
  }
}
async function update() {
  const id = selected.value,
    user = owner.value,
    session = token.value,
    v = version
  if (!active || !user || !session || polling === v + 1) return
  polling = v + 1
  reading.value = true
  const current = () => v === version && active && session === token.value && user === owner.value
  try {
    const before = trail.value[trail.value.length - 1]
    const path =
      '/tickets/inbox?scope=mine&limit=20&lane=' +
      lane.value +
      (before ? '&before=' + encodeURIComponent(before) : '') +
      (id ? '&include=' + encodeURIComponent(id) : '')
    const page = await request(path)
    if (!current()) return
    if (!validInbox(page, user, lane.value, id)) throw Error('会话列表与当前账户不符')
    applyUnread(user, page.supportUnread)
    list.value = page.items
    next.value = page.next || ''
    const summary = page.selected
    if (id && !summary) {
      resetRoom()
      error.value = '此会话已不可查看'
      return
    }
    if (id) {
      const last = messages.value[messages.value.length - 1]?.cursor
      const r = await request(
        '/tickets/' + encodeURIComponent(id) + '/messages' + (last ? '?after=' + last : '')
      )
      if (!current()) return
      if (r.owner !== user || r.ticket !== id || r.needsClaim || !Array.isArray(r.messages))
        throw Error('会话内容与当前账户不符')
      thread.value = {
        ...summary,
        agent: r.agent,
        agent_name: r.agentName ?? (r.agent === summary.agent ? summary.agent_name : null)
      }
      protectedChat.value=!!r.protection
      state.value = r.state
      caseReceipt.value = r.caseReceipt
      quality.value = r.serviceQuality || null
      peerSeen.value = r.peerReadThrough
      if (!last) more.value = r.messages.length === 100
      if (r.messages.length) {
        const follow = !last || (await tailVisible(last))
        if (!current()) return
        const exists = new Set(messages.value.map((m) => m.cursor))
        messages.value.push(...r.messages.filter((m) => !exists.has(m.cursor)))
        await nextTick()
        if (!current()) return
        if (follow && uncovered()) await goLatest()
        else newBelow.value = true
      }
      const end = messages.value[messages.value.length - 1]?.cursor
      if (
        end &&
        (thread.value.unread > 0 || !confirmedThrough(end, r.seenThrough)) &&
        (await tailVisible(end)) &&
        current() &&
        uncovered()
      ) {
        const ack = await request('/tickets/' + encodeURIComponent(id) + '/read', 'POST', { seq: end })
        if (!current()) return
        if (ack.owner === user) applyUnread(user, ack.supportUnread)
        newBelow.value = false
        if (end === thread.value.last_cursor) thread.value.unread = 0
        const item = list.value.find((t) => t.id === id)
        if (item && end === item.last_cursor) item.unread = 0
      }
    }
    error.value = ''
  } catch (e) {
    if (current()) error.value = e.message
  } finally {
    if (polling === v + 1) {
      polling = 0
      reading.value = false
    }
  }
}
async function older() {
  const id = selected.value,
    v = version,
    old = messages.value[0]?.cursor
  if (!old || olderBusy.value) return
  olderBusy.value = true
  try {
    const r = await request('/tickets/' + encodeURIComponent(id) + '/messages?before=' + old)
    if (v !== version || !active || r.owner !== owner.value || r.ticket !== id) return
    const exists = new Set(messages.value.map((m) => m.cursor))
    messages.value = [...r.messages.filter((m) => !exists.has(m.cursor)), ...messages.value]
    more.value = r.messages.length === 100
    await nextTick()
    if (v === version) anchor.value = 'msg-' + old
  } catch (e) {
    if (v === version) error.value = e.message
  } finally {
    if (v === version) olderBusy.value = false
  }
}
const create = () =>
  runBusy(busy, async () => {
    const session = token.value
    const r = await supportCommand({ kind: 'ticket', subject: subject.value, body: first.value.trim() })
    if (session !== token.value) return
    first.value = ''
    creating.value = false
    choose(r.id)
  })
const send = () =>
  runBusy(busy, async () => {
    const id = selected.value,
      text = draft.value.trim(),
      v = version
    if (!id || !text || photoBusy.value) return
    await supportCommand({ kind: 'message', id, body: text })
    if (v === version) {
      if (draft.value.trim() === text) draft.value = ''
      await update()
    }
  })
const closeRoom = () =>
  runBusy(busy, async () => {
    const id = selected.value,
      v = version
    await supportCommand({ kind: 'end_ticket', id })
    if (v === version) {
      finish.value = false
      await update()
    }
  })
onLoad((o) => {
  if (o?.id) selected.value = o.id
  receiptDraft.value = receiptFromRoute(o)
})
onShow(() => {
  active = true
  refresh()
  update()
  clearInterval(timer)
  photoTime.value=Date.now()
  photos.value?.restore()
  timer = setInterval(()=>{photoTime.value=Date.now();update()},1900)
})
function stop() {
  photos.value?.close()
  active = false
  version++
  clearInterval(timer)
  olderBusy.value = false
}
onHide(stop)
onUnload(stop)
watch(
  [token, owner],
  ([session, uid], [prior, oldUid]) => {
    if ((prior && prior !== session) || (oldUid && oldUid !== uid)) {
      resetRoom()
      list.value = []
      next.value = ''
      trail.value = []
      receiptDraft.value = null
      creating.value = false
      picking.value = false
      first.value = ''
    }
    update()
  },
  { flush: 'sync' }
)
onBackPress((e) => {
  if(e.from==='backbutton'&&qualityPanel.value?.close())return true
  if(e.from==='backbutton'&&photos.value?.close())return true
  if (e.from === 'backbutton' && picking.value) {
    picking.value = false
    return true
  }
  if (e.from === 'backbutton' && (receiptOpen.value || receiptDraft.value)) {
    receiptOpen.value = false
    receiptDraft.value = null
    return true
  }
  if (e.from === 'backbutton' && selected.value) {
    leave()
    return true
  }
})
</script>
<style scoped>
.support-log-end {
  height: 1px;
}
.support-new {
  align-self: center;
  margin: 3px 0;
}
.support-lanes,
.support-pages {
  display: flex;
  align-items: center;
  gap: 7px;
  margin: 5px 0 9px;
}
.support-pages {
  justify-content: space-between;
}
.message-seen {
  margin-top: 3px;
}

.chat-layout {
  display: grid;
  grid-template-columns: 300px minmax(0, 1fr);
  height: calc(100dvh - 186px);
  min-height: 380px;
  gap: 12px;
}
.conversations {
  overflow: auto;
  padding: 16px 10px;
}
.conversations .section-head {
  padding: 0 8px;
}
.thread {
  display: grid;
  grid-template-columns: 34px minmax(0, 1fr);
  align-items: center;
  gap: 9px;
  padding: 12px 7px;
  min-height: 55px;
  border-radius: 5px;
  width: 100%;
  text-align: left;
}
.thread-meta { display: grid; grid-template-columns: minmax(0,1fr) auto; align-items: baseline; gap: 8px; }
.thread-meta + .thread-meta { margin-top: 2px; }
.thread-subject { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.thread-time { white-space: nowrap; font-variant-numeric: tabular-nums; }
.thread-meta .count { justify-self: end; }
.thread.chosen {
  background: #fff9df;
}
.avatar,
.mini-avatar {
  display: grid;
  place-items: center;
  background: #f6f2e2;
  border-radius: 7px;
  width: 34px;
  height: 34px;
  flex: none;
}
.excerpt {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted);
  font-size: 12px;
}
.count {
  background: #d8475d;
  color: white;
  border-radius: 8px;
  font-size: 10px;
  padding: 0 5px;
}
.room {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}
.room-head,
.composer {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 13px 15px;
}
.room-head {
  border-bottom: 1px solid var(--line);
}
.room-head .h3 { overflow-wrap: anywhere; }
.log {
  flex: 1;
  height: 0;
  min-height: 0;
  background: #fafbfc;
}
.log-inner {
  padding: 12px;
}
.message {
  display: flex;
  align-items: flex-start;
  gap: 7px;
  margin: 11px 0;
}
.message.mine {
  flex-direction: row-reverse;
}
.mini-avatar {
  width: 28px;
  height: 28px;
  font-size: 12px;
}
.bubble-wrap {
  max-width: 76%;
  display: flex;
  flex-direction: column;
  align-items: flex-start;
}
.mine .bubble-wrap {
  align-items: flex-end;
}
.bubble {
  display: block;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  background: white;
  border: 1px solid var(--line);
  border-radius: 9px;
  padding: 9px 12px;
  margin-top: 2px;
}
.mine .bubble {
  background: #fff5c5;
  border-color: #ede0a6;
}
.time,
.older {
  display: block;
  text-align: center;
  color: var(--muted);
  font-size: 11px;
  margin: 9px auto;
}
.chat-image{display:block;padding:0;overflow:hidden;margin-top:3px;border:1px solid #e0e4e9;border-radius:7px;background:white}
.chat-image image{display:block}
.chat-attach{display:flex;align-items:center;justify-content:center;width:34px;min-height:40px;flex:none}
.composer {
  gap:7px;
  padding:10px 11px;
  border-top: 1px solid var(--line);
  padding-bottom: calc(10px + env(safe-area-inset-bottom, 0px));
}
.composer input,
.description {
  flex: 1;
  min-width: 0;
  background: var(--soft);
  border-radius: 8px;
  padding: 10px;
}
.description {
  width: 100%;
  min-height: 90px;
}
.room > .empty {
  margin: auto;
}
@media (max-width: 720px) {
  .chat-page {
    padding-block: 10px;
  }
  .chat-layout {
    display: block;
    height: calc(100dvh - 134px - var(--status-bar-height, 0px));
    min-height: 300px;
  }
  .chat-layout .room {
    display: none;
  }
  .chat-layout.opened .room {
    display: flex;
    height: 100%;
  }
  .chat-layout.opened .conversations {
    display: none;
  }
  .chat-page > .page-head {
    margin-bottom: 8px;
  }
  .room-head {
    padding: 9px;
  }
  .chat-layout .conversations {
    max-height: 100%;
  }
}
</style>
