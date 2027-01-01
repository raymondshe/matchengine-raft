<template>
  <view class="app-shell">
    <view class="topbar">
      <view class="top-inner" :class="{ 'secondary-bar': secondary }">
        <button class="brand desktop-brand" aria-label="回到首页" @click="switchTab('home')">
          <image :src="liveMode?'/static/platform.svg':'/static/brand.svg'" mode="aspectFit" />
          <text>{{liveMode?'交易所 PRO':'BINANCE'}}</text>
        </button>
        <button v-if="secondary" class="icon-btn mobile-only" aria-label="返回" @click="(backAction || back)()">
          <Icon name="back" />
        </button>
        <button
          v-else
          class="mobile-brand mobile-only"
          aria-label="账户中心"
          @click="go('account/index')"
        >
          <image :src="liveMode?'/static/platform.svg':'/static/brand.svg'" mode="aspectFit" />
        </button>
        <text v-if="secondary" class="mobile-title mobile-only">{{ secondary }}</text>
        <view class="navlinks">
          <button
            v-for="t in tabs"
            :key="t.id"
            :class="['toplink', { on: active === t.id }]"
            @click="switchTab(t.id)"
          >
            {{ t.title }}
          </button>
        </view>
        <view class="bar-tools">
          <button
            :class="['header-search', { compact: secondary }]"
            aria-label="搜索币种"
            @click="overlay = 'search'"
          >
            <Icon name="search" :size="16" />
            <text>搜索币种</text>
            <text class="keycap">⌘ K</text>
          </button>
          <button v-if="liveMode && token" class="icon-btn notification open-notices" :aria-label="bell.label" @click="livePage('alerts',{section:bell.section})">
            <Icon name="bell" color="#333a45" /><view v-if="bell.dot" class="unread-dot" />
          </button>
          <button class="icon-btn notification" :aria-label="liveMode?'联系客服':'通知中心'" @click="openInbox">
            <Icon :name="liveMode?'chat':'bell'" color="#333a45" />
            <view v-if="liveMode?profile?.supportUnread:unread" class="unread-dot" />
          </button>
          <button class="profile-btn" aria-label="账户中心" @click="go('account/index')">
            <Icon name="user" :size="16" color="#6d5316" />
            <text>{{liveMode?(token?'平台账户':'登录'):'模拟盘'}}</text>
          </button>
        </view>
      </view>
    </view>
    <view class="shell-body"><view v-if="liveMode && (serverMode==='c2c-sandbox'||profile?.sandbox)" class="sandbox-banner">隔离联调 · 本环境全部资产为测试余额</view><slot /></view>
    <view v-if="!secondary" class="bottomnav">
      <button
        v-for="t in tabs"
        :key="t.id"
        :class="['bottomitem', { on: active === t.id }]"
        @click="switchTab(t.id)"
      >
        <Icon :name="t.icon" :size="21" :color="active === t.id ? '#b48706' : '#76808f'" />
        <text>{{ t.title }}</text>
      </button>
    </view>
    <view v-if="notice" class="toast-msg" role="status" aria-live="polite">
      <Icon name="info" :size="16" color="#ad8618" />
      <text>{{ notice }}</text>
    </view>
    <SearchSheet v-if="overlay === 'search'" @close="overlay = ''" @select="pick" />
    <Sheet v-if="overlay === 'inbox'" title="通知中心" @close="overlay = ''">
      <view v-for="a in fired" :key="a.id" class="list-row">
        <view>
          <text class="strong">{{ a.symbol }} 价格提醒</text>
          <text class="small muted block">
            {{ a.above ? '达到或高于' : '达到或低于' }} {{ a.target }} · 报价 {{ a.actual }}
          </text>
        </view>
        <text class="tiny muted">{{ stamp(a.firedAt) }}</text>
      </view>
      <view class="label">账户动态</view>
      <view v-for="item in account.flows.slice(0, 20)" :key="item.id" class="list-row">
        <view>
          <text class="strong">{{ item.type }}</text>
          <text class="muted small block">{{ item.detail }}</text>
        </view>
        <view class="align-r">
          <text class="numeric">{{ qty(item.amount) }} {{ item.asset }}</text>
          <text class="tiny muted block">{{ stamp(item.at) }}</text>
        </view>
      </view>
      <Empty
        v-if="!account.flows.length && !fired.length"
        title="暂无账户通知"
        note="交易和资金变动会记录在这里"
        icon="bell"
      />
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, onMounted, onBeforeUnmount } from 'vue'
import Icon from './Icon.vue'
import Sheet from './Sheet.vue'
import SearchSheet from './SearchSheet.vue'
import Empty from './Empty.vue'
import { tabs, go, main, back, detail } from '../utils/navigation.js'
import { account, action } from '../services/account.js'
import {liveMode,token,profile,contact,livePage,serverMode} from '../services/platform.js'
import { qty, stamp, notice } from '../utils/format.js'
import { notificationEntry } from '../utils/noticeState.js'
const bell = computed(()=>notificationEntry(profile.value))
const props = defineProps({ active: String, secondary: String, backAction: Function })
const emit = defineEmits(['tab'])
const overlay = ref('')
const fired = computed(() =>
  account.value.alerts.filter((a) => a.firedAt).sort((a, b) => b.firedAt - a.firedAt)
)
const unread = computed(
  () => Math.max(account.value.flows[0]?.at || 0, fired.value[0]?.firedAt || 0) > account.value.readAt
)
function openInbox() {
  if(liveMode.value){contact();return}
  overlay.value = 'inbox'
  if (unread.value)
    action((a) => {
      a.readAt = Date.now()
    })
}
function switchTab(id) {
  overlay.value = ''
  if (props.secondary) main(id)
  else emit('tab', id)
}
function pick(symbol) {
  overlay.value = ''
  detail(symbol)
}
function keyboard(e) {
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
    e.preventDefault()
    overlay.value = overlay.value === 'search' ? '' : 'search'
  }
  if (e.key === 'Escape') overlay.value = ''
}
onMounted(() => {
  if (typeof window !== 'undefined') window.addEventListener('keydown', keyboard)
})
onBeforeUnmount(() => {
  if (typeof window !== 'undefined') window.removeEventListener('keydown', keyboard)
})
</script>
<style scoped>
.sandbox-banner{padding:7px 16px;background:#fff5d5;color:#6b5416;text-align:center;font-size:12px}
.toast-msg {
  position: fixed;
  pointer-events: none;
  left: 50%;
  bottom: 100px;
  transform: translateX(-50%);
  z-index: 1200;
  display: flex;
  align-items: center;
  gap: 8px;
  border: 1px solid #e2e4e8;
  background: #fff;
  color: #282d35;
  box-shadow: 0 4px 20px #1e23291c;
  padding: 10px 16px;
  border-radius: 9px;
  font-size: 13px;
  max-width: 85vw;
  width: max-content;
}
.topbar {
  position: sticky;
  top: 0;
  z-index: 50;
  background: #fff;
  border-bottom: 1px solid var(--line);
  padding-top: var(--status-bar-height, 0px);
}
.top-inner {
  max-width: 1600px;
  box-sizing: border-box;
  margin: auto;
  height: 65px;
  display: flex;
  align-items: center;
  gap: 31px;
  padding: 0 3%;
}
.brand,
.mobile-brand,
.profile-btn,
.header-search,
.toplink,
.bottomitem {
  display: flex;
  align-items: center;
}
.brand {
  gap: 7px;
  color: #dca806;
  font-size: 23px;
  font-weight: 800;
  letter-spacing: 0.5px;
  font-family: Arial, sans-serif;
}
.brand image {
  width: 27px;
  height: 27px;
}
.navlinks {
  display: flex;
  align-self: stretch;
  gap: 27px;
}
.toplink {
  height: 100%;
  position: relative;
  color: #616976;
  font-size: 14px;
  font-weight: 600;
  padding: 0 2px;
}
.toplink.on,
.toplink:hover {
  color: var(--ink);
}
.toplink.on:after {
  content: '';
  position: absolute;
  left: 2px;
  right: 2px;
  bottom: 0;
  height: 3px;
  background: var(--yellow);
  border-radius: 2px;
}
.bar-tools {
  display: flex;
  align-items: center;
  gap: 14px;
  margin-left: auto;
}
.header-search {
  background: var(--soft);
  border-radius: 8px;
  color: var(--muted);
  height: 32px;
  gap: 8px;
  padding: 0 12px;
  font-size: 12px;
  text-align: left;
  min-width: 148px;
}
.keycap {
  margin-left: auto;
  line-height: 16px;
  font-size: 10px;
  padding: 0 4px;
  border: 1px solid #dfe2e6;
  border-radius: 4px;
}
.profile-btn {
  border: 1px solid #ebdfba;
  border-radius: 8px;
  gap: 6px;
  color: #795e14;
  background: #fffbef;
  font-size: 12px;
  padding: 6px 10px;
}
.notification {
  position: relative;
}
.unread-dot {
  width: 6px;
  height: 6px;
  position: absolute;
  top: 5px;
  right: 6px;
  background: #f0b90b;
  border: 1px solid white;
  border-radius: 50%;
}
.bottomnav,
.mobile-only {
  display: none;
}
@media (max-width: 900px) {
  .navlinks {
    gap: 18px;
  }
  .top-inner {
    gap: 24px;
  }
  .header-search {
    min-width: 116px;
  }
  .bar-tools {
    gap: 8px;
  }
}
@media (max-width: 720px) {
  .desktop-brand,
  .navlinks,
  .keycap {
    display: none;
  }
  .topbar {
    position: sticky;
  }
  .top-inner {
    padding: 0 var(--mobile-inset);
    padding-left: max(var(--mobile-inset), env(safe-area-inset-left, 0px));
    padding-right: max(var(--mobile-inset), env(safe-area-inset-right, 0px));
    gap: 10px;
    height: 53px;
  }
  .mobile-only {
    display: flex;
  }
  .mobile-brand {
    width: 30px;
    height: 32px;
    justify-content: flex-start;
  }
  .mobile-brand image {
    width: 26px;
    height: 26px;
  }
  .bar-tools {
    flex: 1;
    gap: 9px;
  }
  .mobile-title {
    font-weight: 650;
    font-size: 16px;
    white-space: nowrap;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .secondary-bar .bar-tools { flex: none; }
  .header-search {
    flex: 1;
    height: 31px;
    min-width: 0;
  }
  .header-search.compact {
    flex: none;
    margin-left: auto;
    padding: 6px;
    background: white;
  }
  .header-search.compact text {
    display: none;
  }
  .profile-btn {
    font-size: 11px;
    gap: 3px;
    padding: 5px 7px;
  }
  .bottomnav {
    position: fixed;
    bottom: 0;
    left: 0;
    right: 0;
    background: white;
    border-top: 1px solid var(--line);
    display: flex;
    justify-content: space-around;
    padding: 6px 0 calc(6px + env(safe-area-inset-bottom, 0px));
    z-index: 51;
  }
  .bottomitem {
    flex: 1;
    min-width: 0;
    gap: 3px;
    flex-direction: column;
    justify-content: center;
    color: var(--muted);
    font-size: 10px;
    font-weight: 550;
    min-height: 38px;
  }
  .bottomitem.on {
    color: #332e20;
  }
  .shell-body {
    padding-bottom: calc(63px + env(safe-area-inset-bottom, 0px));
  }
}
@media (max-width: 359px) {
  .top-inner { gap: 5px; }
  .bar-tools { gap: 4px; }
}
</style>
