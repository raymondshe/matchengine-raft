<template>
  <view v-if="pending && !busy" class="await-ack">
    <text class="small">一张图片待核对</text>
    <button class="text-btn small photo-resolve" @click="resolve">核对发送结果</button>
  </view>
  <view v-if="issue && !overlay" class="await-ack">
    <text class="small warning-text">{{ issue }}</text>
    <button class="text-btn small" @click="issue = ''">知道了</button>
  </view>
  <Sheet v-if="editing" title="遮挡隐私" @close="cancelEditing">
    <ChatPhotoMask :source="editing" @apply="masked" @cancel="cancelEditing" />
    <text v-if="issue" class="small down">{{ issue }}</text>
  </Sheet>
  <Sheet v-else-if="preview" title="发送图片" @close="close">
    <view class="outgoing">
      <image
        class="send-preview"
        :src="preview"
        mode="aspectFit"
        aria-label="待发送图片"
        @error="loadFailure"
      />
      <view class="mask-state">
        <text class="small muted">{{ edited ? '已在本机遮挡' : '请检查截图中的敏感信息' }}</text>
        <button class="text-btn photo-edit" :disabled="busy || !file" @click="edit">
          {{ edited ? '继续遮挡' : '遮挡隐私' }}
        </button>
      </view>
      <text class="small">{{ photoRule }}</text>
      <text class="tiny muted">{{ photoLimit }}</text>
      <text v-if="issue" class="small down">{{ issue }}</text>
      <view class="two-buttons">
        <button class="btn outline photo-choose-again" :disabled="busy" @click="choose">重选</button>
        <button class="btn primary photo-send" :disabled="busy || !canSend || !file" @click="send">
          {{ busy ? '正在发送…' : '确认发送' }}
        </button>
      </view>
    </view>
  </Sheet>
  <view v-if="current" class="photo-zoom" role="dialog" aria-label="聊天图片">
    <view class="photo-title">
      <view class="author">
        <text class="strong">{{ current.nick }}</text>
        <text class="tiny muted block">{{ when(current.created) }}</text>
      </view>
      <text class="small">{{ index + 1 }} / {{ images.length }}</text>
      <button class="photo-close" aria-label="关闭图片" @click="close"><Icon name="close" /></button>
    </view>
    <scroll-view class="image-space" scroll-x scroll-y :key="current.cursor + '-' + zoom">
      <view class="image-wrap" :style="wrapStyle">
        <view v-if="!src" class="center">
          <text class="small block">{{ issue || '正在读取图片…' }}</text>
          <button v-if="issue" class="text-btn" @click="show(current)">重试</button>
        </view>
        <image
          v-else
          class="photo-full"
          aria-label="聊天大图"
          :style="sizeStyle"
          :src="src"
          mode="aspectFit"
          @click="zoom = zoom === 1 ? 2 : 1"
        />
      </view>
    </scroll-view>
    <text class="tiny muted expiry">可查看至 {{ when(current.image.expires) }}</text>
    <view class="toolbar">
      <button class="photo-prev" aria-label="上一张" :disabled="index <= 0" @click="show(images[index - 1])">
        <Icon name="left" />
      </button>
      <button class="photo-out" aria-label="缩小" :disabled="zoom <= 1" @click="zoom--">−</button>
      <button class="photo-fit" aria-label="适应屏幕" @click="zoom = 1">
        {{ zoom === 1 ? '适应屏幕' : zoom + '×' }}
      </button>
      <button class="photo-in" aria-label="放大" :disabled="zoom >= 4" @click="zoom++">＋</button>
      <button
        class="photo-next"
        aria-label="下一张"
        :disabled="index >= images.length - 1"
        @click="show(images[index + 1])"
      >
        <Icon name="right" />
      </button>
    </view>
  </view>
</template>
<script setup>
import { computed, shallowRef, ref, watch, onBeforeUnmount } from 'vue'
import {
  photoPath,
  photoLimit,
  photoRule,
  thumbnail,
  fullPhoto,
  fitPhoto,
  photoRequests
} from '../../../shared/security/support-photos.js'
import {
  request,
  token,
  profile,
  platformApiOrigin,
  newKey,
  when,
  uploadChatPhoto
} from '../../services/platform.js'
import { chooseEvidence } from '../../services/c2cEvidence.js'
import Icon from '../Icon.vue'
import { jpegPayload } from '../../../shared/security/photo-mask.js'
import ChatPhotoMask from './ChatPhotoMask.vue'
import Sheet from '../Sheet.vue'
const props = defineProps({ ticket: String, owner: String, canSend: Boolean, messages: Array, clock: Number })
const emit = defineEmits(['changed', 'overlay', 'busy'])
const { owner, ticket } = props
const session = token.value
const slot = 'exchange.supportPhoto.v1.' + platformApiOrigin + '.' + owner + '.' + ticket
const ops = photoRequests(owner, ticket, {
  get: () => uni.getStorageSync(slot),
  set: (k) => uni.setStorageSync(slot, k),
  remove: () => uni.removeStorageSync(slot)
})
const editing = ref(''),
  edited = ref(false)
const pending = ref(''),
  busy = ref(false),
  picking = ref(false),
  preview = ref(''),
  issue = ref(''),
  file = shallowRef(null)
const current = shallowRef(null),
  src = ref(''),
  zoom = ref(1),
  screen = shallowRef(null)
const overlay = computed(() => !!(current.value || preview.value || picking.value))
const images = computed(() =>
  props.messages.filter(
    (x) => x.image && x.image.expires * 1000 > props.clock && x.image.state === 'available'
  )
)
const index = computed(() => images.value.findIndex((x) => x.cursor === current.value?.cursor))
const box = computed(() =>
  fitPhoto(
    current.value.image.width,
    current.value.image.height,
    screen.value.width,
    screen.value.height,
    zoom.value
  )
)
const dims = (w, h) => ({ width: w + 'px', height: h + 'px' })
const sizeStyle = computed(() => dims(box.value.width, box.value.height))
const wrapStyle = computed(() =>
  dims(Math.max(screen.value.width, box.value.width), Math.max(screen.value.height, box.value.height))
)
let active = true,
  revision = 0
const live = () => active && session === token.value && owner === profile.value?.user?.id
watch(overlay, (x) => emit('overlay', x), { flush: 'sync' })
watch(busy, (x) => emit('busy', x), { flush: 'sync' })
watch(
  () => props.clock,
  (t) => {
    if (current.value?.image.expires * 1000 <= t) close()
  }
)
watch(
  () => props.canSend,
  (enabled) => {
    if (!enabled && preview.value && !busy.value) close()
  }
)
function restore() {
  try {
    pending.value = ops.pending()
  } catch (e) {
    issue.value = e.message
  }
}
restore()
function cancelEditing() {
  editing.value = ''
  issue.value = ''
}
async function edit() {
  if (!live() || busy.value || !file.value) return
  const source = preview.value
  issue.value = ''
  try {
    if (edited.value || source.startsWith('blob:')) {
      editing.value = source
      return
    }
    // #ifdef APP-PLUS
    busy.value = true
    const entry = await new Promise((ok, fail) => plus.io.resolveLocalFileSystemURL(source, ok, fail))
    const local = await new Promise((ok, fail) => entry.file(ok, fail))
    if (local.size > 4194304) throw Error('图片超过 4 MB')
    const url = await new Promise((ok, fail) => {
      const r = new plus.io.FileReader()
      r.onloadend = (e) => ok(e.target.result)
      r.onerror = fail
      r.readAsDataURL(local)
    })
    if (live() && source === preview.value && props.canSend) editing.value = url
    // #endif
    if (!editing.value) throw Error('请重新选择图片')
  } catch (e) {
    issue.value = e.message || '无法读取图片，请重选'
  } finally {
    busy.value = false
  }
}
function masked(src) {
  if (!live() || !editing.value) return
  try {
    const data = uni.base64ToArrayBuffer(jpegPayload(src))
    if (!data?.byteLength || data.byteLength > 4194304) throw Error('遮挡后图片超出大小限制，请裁剪后重试')
    release()
    preview.value = src
    edited.value = true
    file.value = data
    issue.value = ''
  } catch (e) {
    issue.value = e.message || '无法应用遮挡，请重新选择图片'
  }
}
function release() {
  edited.value = false
  editing.value = ''
  // #ifdef H5
  if (preview.value.startsWith('blob:')) URL.revokeObjectURL(preview.value)
  // #endif
  preview.value = ''
  file.value = null
}
function close() {
  if (!overlay.value) return false
  if (busy.value) return true
  revision++
  release()
  current.value = null
  src.value = issue.value = ''
  return true
}
function loadFailure() {
  file.value = null
  issue.value = '无法预览图片，请重选 JPEG 或 PNG 图片'
}
async function choose() {
  if (!live() || busy.value || !props.canSend || picking.value) return
  restore()
  if (pending.value) {
    issue.value = '请先核对上一张图片的发送结果'
    return
  }
  picking.value = true
  issue.value = ''
  try {
    const chosen = await chooseEvidence()
    if (!chosen || !live() || !props.canSend) return
    release()
    file.value = chosen
    // #ifdef H5
    if (chosen instanceof Blob) {
      if (!['image/png', 'image/jpeg'].includes(chosen.type)) throw Error('请选择 JPEG 或 PNG 图片')
      preview.value = URL.createObjectURL(chosen)
      return
    }
    // #endif
    preview.value = chosen
  } catch (e) {
    issue.value = e.message || '无法读取图片'
  } finally {
    picking.value = false
  }
}
async function commit(resolve) {
  if (busy.value || !live() || editing.value || (!resolve && (!file.value || !props.canSend))) return
  busy.value = true
  issue.value = ''
  try {
    const id = resolve
      ? await ops.resolve((k) => request(photoPath(ticket) + '/resolve', 'POST', {}, k))
      : await ops.post(newKey(), (k) =>
          edited.value
            ? request(photoPath(ticket), 'POST', file.value, k)
            : uploadChatPhoto(photoPath(ticket), file.value, k)
        )
    if (!live()) return
    release()
    if (!id) issue.value = '原请求未被受理，已作废。可以重新选择图片。'
    emit('changed')
  } catch (e) {
    if (live()) issue.value = e.message || '图片发送失败'
  } finally {
    busy.value = false
    if (live()) {
      restore()
      if (pending.value) release()
    }
  }
}
const send = () => commit(false),
  resolve = () => commit(true)
async function show(m) {
  if (!m || !live() || !thumbnail(m) || busy.value) return
  const v = ++revision
  const info = uni.getSystemInfoSync()
  screen.value = {
    width: info.windowWidth,
    height: Math.max(
      140,
      info.windowHeight - 164 - (info.safeAreaInsets?.bottom || 0) - (info.statusBarHeight || 0)
    )
  }
  current.value = m
  zoom.value = 1
  src.value = issue.value = ''
  try {
    const r = await request(photoPath(ticket) + '/' + m.cursor)
    if (live() && revision === v) src.value = fullPhoto(r, owner, ticket, m)
  } catch (e) {
    if (live() && revision === v) issue.value = e.message
  }
}
onBeforeUnmount(() => {
  active = false
  release()
  src.value = ''
  emit('overlay', false)
  emit('busy', false)
})
defineExpose({ choose, show, close, restore })
</script>
<style scoped>
.outgoing {
  display: grid;
  gap: 10px;
  grid-template-columns: minmax(0, 1fr);
  line-height: 1.6;
}
.mask-state {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 6px;
}
.two-buttons {
  display: grid;
  grid-template-columns: 1fr 2fr;
  gap: 9px;
}
.send-preview {
  width: 100%;
  height: min(38vh, 330px);
  background: #f6f7f9;
  border-radius: 7px;
}
.await-ack,
.photo-title,
.toolbar,
.image-wrap {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.await-ack {
  font-size: 13px;
  background: #fff9e8;
  padding: 7px 12px;
  flex-wrap: wrap;
}
.photo-zoom {
  position: fixed;
  inset: 0;
  z-index: 1300;
  background: #fff;
  display: flex;
  flex-direction: column;
  padding: var(--status-bar-height, 0) 0 env(safe-area-inset-bottom, 0);
}
.photo-title {
  height: 56px;
  padding: 0 12px;
}
.author {
  min-width: 0;
  flex: 1;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}
.image-space {
  flex: 1;
  min-height: 0;
  height: 0;
  background: #f3f5f8;
}
.image-wrap {
  justify-content: center;
  min-height: 100%;
  min-width: 100%;
}
.photo-full {
  display: block;
  max-width: none;
  flex: none;
}
.expiry,
.center {
  text-align: center;
}
.expiry {
  padding: 7px 0 1px;
}
.toolbar {
  padding: 0 12px;
  height: 58px;
}
.photo-zoom button {
  display: flex;
  align-items: center;
  justify-content: center;
  height: 40px;
  min-width: 38px;
  font-size: 18px;
}
.photo-zoom .photo-fit {
  font-size: 13px;
  min-width: 70px;
}
.photo-zoom button[disabled] {
  opacity: 0.32;
}
</style>
