<template>
  <PageFrame v-if="practice" title="订单与流水" wide>
    <view class="tabs top-tabs">
      <button
        v-for="(n, id) in sections"
        :key="id"
        :class="['tab', { on: section === id }]"
        @click="section = id"
      >
        {{ n }}
      </button>
    </view>
    <OrderList v-if="section !== 'flows'" :key="section" :market="section" :title="sections[section]" />
    <view v-else class="panel pad">
      <view class="section-head">
        <text class="h2">资金流水</text>
        <picker :range="filters" @change="filter = filters[$event.detail.value]">
          <view class="chip">
            {{ filter }}
            <Icon name="down" :size="12" />
          </view>
        </picker>
      </view>
      <view v-for="r in rows" :key="r.id" class="list-row">
        <view>
          <text class="strong">{{ r.type }}</text>
          <text class="small muted block">{{ walletNames[r.account] }} · {{ r.detail }}</text>
          <text class="tiny muted block">{{ stamp(r.at) }} · {{ r.id }}</text>
        </view>
        <text :class="['numeric strong', tone(r.amount)]">
          {{ r.amount > 0 ? '+' : '' }}{{ qty(r.amount) }} {{ r.asset }}
        </text>
      </view>
      <Empty v-if="!rows.length" title="暂无资金流水" icon="wallet" />
    </view>
  </PageFrame>
</template>
<script setup>
import { usePracticePage } from '../../utils/navigation.js'
import { ref, computed } from 'vue'
import { onLoad } from '@dcloudio/uni-app'
import PageFrame from '../../components/PageFrame.vue'
import OrderList from '../../components/OrderList.vue'
import Empty from '../../components/Empty.vue'
import Icon from '../../components/Icon.vue'
import { account } from '../../services/account.js'
import { accountNames } from '../../data/coins.js'
const walletNames = { ...accountNames, margin: '逐仓杠杆' }
import { qty, stamp, tone } from '../../utils/format.js'
const practice = usePracticePage('orders/index')
const sections = { spot: '现货订单', futures: '合约订单', flows: '资金流水' },
  section = ref('spot'),
  filter = ref('全部账户')
const filters = ['全部账户', ...Object.values(walletNames)]
onLoad((o) => {
  if (sections[o?.section]) section.value = o.section
})
const rows = computed(() =>
  account.value.flows.filter(
    (r) => filter.value === '全部账户' || walletNames[r.account] === filter.value
  )
)
</script>
<style scoped>
.top-tabs {
  margin: 0 0 15px;
}
</style>
