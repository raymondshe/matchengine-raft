<template>
  <Sheet :title="onlyPairs ? '选择交易对' : '搜索'" @close="$emit('close')">
    <view class="searchbox">
      <Icon name="search" :size="18" />
      <input v-model="query" placeholder="搜索币种、交易对" :focus="true" confirm-type="search" />
    </view>
    <view v-if="!onlyPairs && matches.length" class="search-services">
      <button class="chip" v-for="s in matches" :key="s.id" @click="pickService(s.id)">
        {{ s.title }}
      </button>
    </view>
    <view class="label section-gap">{{ query ? '搜索结果' : '热门交易对' }}</view>
    <button
      v-for="row in filtered.slice(0, 30)"
      :key="row.symbol"
      class="select-row"
      @click="$emit('select', row.symbol)"
    >
      <Coin :code="row.base" :size="30" />
      <view class="grow align-l">
        <text class="strong">{{ row.base }} / {{ row.quote }}</text>
        <text class="tiny muted block">{{ coins[row.base]?.name }}</text>
      </view>
      <text class="numeric">{{ row.price==null?'—':price(row.price,row.quote) }}</text>
      <text :class="['search-change', row.change==null?'muted':tone(row.change)]">{{ row.change==null?'—':pct(row.change) }}</text>
    </button>
    <Empty
      v-if="!filtered.length && !matches.length"
      title="没有匹配的交易对"
      note="试试其他币种名称或代码"
      icon="search"
    />
  </Sheet>
</template>
<script setup>
import { ref, computed } from 'vue'
import Sheet from './Sheet.vue'
import Icon from './Icon.vue'
import Coin from './Coin.vue'
import Empty from './Empty.vue'
import { quoteList } from '../services/market.js'
import { coins } from '../data/coins.js'
import { price, pct, tone } from '../utils/format.js'
import { serviceList, openService } from '../utils/navigation.js'
const props = defineProps({ pairs:Array, onlyPairs: Boolean, allowed: Array })
const emit = defineEmits(['close', 'select'])
const query = ref('')
const filtered = computed(() => {
  const q = query.value.toLowerCase().trim().replace(/[\s/]/g, '')
  return (props.pairs || quoteList.value).filter(
    (r) =>
      (!props.allowed || props.allowed.includes(r.symbol)) &&
      (r.symbol.toLowerCase().includes(q) || coins[r.base]?.name.toLowerCase().includes(q))
  )
})
const matches = computed(() =>
  props.onlyPairs ? [] : serviceList.filter((s) => s.title.includes(query.value.trim())).slice(0, 4)
)
function pickService(id) {
  emit('close')
  openService(id)
}
</script>
<style scoped>
.search-services {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  margin-top: 12px;
}
.search-change {
  width: 66px;
  text-align: right;
  font-size: 13px;
  font-weight: 600;
}
.select-row {
  gap: 11px;
}
.section-gap {
  margin: 20px 0 5px;
}
</style>
