<template>
  <view class="protection-receipt">
    <text class="h3">{{ restored ? '账户已恢复' : '账户已紧急停用' }}</text>
    <text class="small muted block">保护记录 #{{ receipt.id }} · {{ date(restored ? receipt.restoredMs : receipt.disabledMs) }} 北京时间</text>
    <text class="small block section-gap">{{ restored ? '使用新密码登录。提币和 C2C 交易可于 ' + protectionDeadlineText(receipt.outboundAfterMs) + ' 后提交。'
      : '所有原登录会话已退出。可于 ' + protectionDeadlineText(receipt.restoreAfterMs) + ' 后验证邮箱并恢复账户。' }}</text>
    <view v-if="receipt.impact" class="section-gap">
      <view v-for="item in effects" :key="item[0]" class="list-row small"><text>{{ item[0] }}</text><text>{{ item[1] }}</text></view>
      <view v-for="row in receipt.impact.returned" :key="row.asset" class="list-row small"><text>退回资金账户</text><text>{{ row.amount }} {{ row.asset }}</text></view>
    </view>
    <button v-if="owned && (receipt.impact?.escrows || receipt.impact?.withdrawalsReturned || receipt.impact?.withdrawalsInFlight)" class="text-btn section-gap" @click="expanded=!expanded">{{ expanded?'收起资金明细':'查看资金明细' }}</button>
    <view v-if="expanded" class="protection-funds">
      <view v-for="r in items" :key="r.seq" class="list-row small"><view><text class="block">{{ r.kind==='escrow'?'C2C 托管订单':'链上提币' }} · {{ r.amount }} {{ r.asset }}</text><text class="tiny muted block" selectable>{{ r.id }}</text></view>
        <view class="align-r"><text class="tiny muted block">停用时 {{ stateNames[r.before] || r.before }}</text><text>{{ stateNames[r.state] || r.state }}</text></view></view>
      <text v-if="busy || error" class="small muted block">{{ error || '正在读取资金记录…' }}</text>
      <button v-if="error" class="text-btn" @click="read">重试</button>
      <button v-if="trail.length" class="text-btn" @click="back">上一页</button>
      <button v-if="next" class="text-btn" @click="forward">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { computed,ref } from 'vue'
import { request,token,profile } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { chartDate } from '../../utils/chart.js'
import { protectionDeadlineText } from '../../utils/accountProtection.js'
const p = defineProps({ receipt: { type: Object, required: true },owned:Boolean })
const expanded=ref(false)
const stateNames={disputed:'托管中复核',paid:'已标记付款',pending:'待付款',filled:'已放币',refunded:'已退回',
  cancelled:'已撤销',review:'待审核',sign:'已出具指令',broadcast:'链上核验中',done:'已到账',declined:'已退回'}
const fundsPath=computed(()=>p.owned && expanded.value && profile.value?.user.id===p.receipt.owner
  ? '/auth/protection/funds?case='+encodeURIComponent(p.receipt.id) : '')
const {items,trail,next,error,busy,forward,back,read}=useExitPages(fundsPath,{
  token,request,validate:r=>r.owner===profile.value?.user.id && r.case===p.receipt.id && Array.isArray(r.items)
})
const restored = computed(() => p.receipt.action === 'restore')
const date = (ms) => chartDate(ms,'Asia/Shanghai','YYYY-MM-DD HH:mm:ss')
const effects = computed(() => {
  const i=p.receipt.impact
  return [['撤回或到期委托',i.orders],['撤销现货条件委托',i.spotPlans],['撤销合约止盈止损',i.positionPlans],
    ['停止闪兑计划',i.convertPlans],['停止批量平仓',i.closeBatches],['停止接单的广告',i.ads],['进入或保留复核的托管订单',i.escrows],
    ['继续风控的已有仓位',i.positions],['撤销待审提币',i.withdrawalsReturned],['继续链上核验的提币',i.withdrawalsInFlight]]
    .filter((item)=>item[1]>0)
})
</script>
