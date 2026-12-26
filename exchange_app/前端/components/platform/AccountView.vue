<template>
  <AuthBox v-if="!token" />
  <view v-else-if="profile" class="panel pad">
    <view class="section-head">
      <view>
        <text class="h2">{{ profile.user.nick }}</text>
        <text class="small muted">登录邮箱 {{ profile.user.login }}</text>
      </view>
      <text class="badge">{{ profile.user.frozen ? '资金已冻结' : '交易账户' }}</text>
    </view>
    <view v-for="s in links" :key="s[0]" class="list-row">
      <text>{{ s[0] }}</text>
      <button class="text-btn" @click="s[1] === 'support' ? contact() : livePage(s[1], s[1] === 'p2p' ? {mode:'merchant'} : {})">
        进入
        <Icon name="right" :size="12" />
      </button>
    </view>
    <button class="btn outline section-gap" @click="logout">退出登录</button>
  </view>
  <view v-else class="panel pad">
    {{ syncError || '正在读取平台账户…' }}
    <button class="text-btn" @click="refresh">刷新</button>
  </view>
  <view class="panel pad section-gap">
    <view class="row-between">
      <view>
        <text class="h3">练习账户</text>
        <text class="screen-note">原有模拟余额和练习记录保存在本机。</text>
      </view>
      <button class="btn outline" @click="changeMode(false)">进入练习</button>
    </view>
  </view>
</template>
<script setup>
import AuthBox from './AuthBox.vue'
import Icon from '../Icon.vue'
import {
  token,
  profile,
  syncError,
  refresh,
  signOut,
  changeMode,
  livePage,
  contact
} from '../../services/platform.js'
import { toast } from '../../utils/format.js'
const links = [
  ['邮箱与登录设备', 'security'],
  ['转出保护', 'outbound'],
  ['现货网格', 'grid'],
  ['分批委托', 'scaled'],
  ['TWAP 分时委托', 'twap'],
  ['交易冷静期', 'cooling'],
  ['资产分析', 'portfolio'],
  ['账户资金', 'funds'],
  ['站内收付', 'pay'],
  ['活期赚币', 'earn'],
  ['星澜币 XLAN 权益', 'xlan'],
  ['VIP 等级与返费', 'vip'],
  ['邀请好友与返佣', 'invite'],
  ['持币空投','drops'],
  ['BNB 手续费抵扣', 'bnbFees'],
  ['U 商中心', 'p2p'],
  ['订单与流水', 'orders'],
  ['行情提醒', 'alerts'],
  ['逐仓风险通知', 'marginCalls'],
  ['联系客服', 'support']
]
async function logout() {
  try {
    await signOut()
  } catch (e) {
    toast(e.message)
  }
}
</script>
