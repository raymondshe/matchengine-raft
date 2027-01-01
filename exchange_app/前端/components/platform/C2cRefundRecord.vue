<template>
  <view class="refund-record">
    <view class="row-between"
      ><text class="strong">¥{{ num(item.amount) }}</text
      ><text class="small">{{ refundStates[item.state] }}</text></view
    >
    <text class="tiny muted"
      >第 {{ item.revision }} 版 · {{ channelNames[item.channel] }} · {{ refundPurposes[item.purpose] }}</text
    >
    <text v-if="item.shortfallSource" class="small">案件 #{{item.shortfallSource.review}} 第 {{item.shortfallSource.revision}} 版 · 首次 ¥{{item.shortfallSource.original}} + 补款 ¥{{item.shortfallSource.supplement}}</text>
    <text class="small" selectable
      >{{item.purpose==='combined'?'两笔合计':'原收款'}} ¥{{ num(item.paidAmount)
      }}<template v-if="item.paidReference"> · {{ item.paidReference }}</template></text
    >
    <text class="small" selectable
      >卖方汇出 {{ date(item.sentAt)
      }}<template v-if="item.sentReference"> · {{ item.sentReference }}</template></text
    >
    <text v-if="item.receivedAt" class="small" selectable
      >买方实收 {{ date(item.receivedAt) }} · {{ item.receivedReference }}</text
    >
    <text v-if="item.contestReason || item.withdrawReason || item.dismissReason" class="tiny muted" selectable>{{
      [item.contestReason, item.withdrawReason, item.dismissReason].filter(Boolean).join(' · ')
    }}</text>
    <text v-if="item.settlementEvent" class="tiny muted">托管币退回流水 #{{ item.settlementEvent }}</text>
  </view>
</template>
<script setup>
import { num } from '../../utils/format.js'
import { refundStates, refundPurposes } from '../../utils/c2cRefund.js'
import { channelNames } from '../../utils/p2pQuote.js'
import { chartDate } from '../../utils/chart.js'
defineProps({ item: { type: Object, required: true } })
const date = (t) => chartDate(t * 1000, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss') + ' 北京时间'
</script>
<style scoped>
.refund-record {
  display: grid;
  gap: 5px;
  padding: 10px 0;
  border-bottom: 1px solid #edf0f2;
  overflow-wrap: anywhere;
}
</style>
