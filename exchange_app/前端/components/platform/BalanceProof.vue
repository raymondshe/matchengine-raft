<template>
  <view v-if="validBalanceProof(item)" class="size-proof">
    <view class="proof-heading">
      <text class="strong">原委托比例 · {{ item.percent }}%</text>
      <button :aria-expanded="expanded" @click="expanded = !expanded">
        {{ expanded ? '收起明细' : '计算明细' }}
      </button>
    </view>
    <template v-if="expanded">
      <view
        ><text>{{ closing ? '受理时可平' : '受理时可用' }}</text
        ><text>{{ item.available }} {{ item.asset }}</text></view
      >
      <view v-if="item.borrowable !== '0'"
        ><text>受理时可借</text><text>{{ item.borrowable }} {{ item.asset }}</text></view
      >
    </template>
    <view
      ><text>授权上限</text><text>{{ item.limit }} {{ item.asset }}</text></view
    >
    <view
      ><text>{{ closing ? '用于平仓' : '受理时占用' }}</text
      ><text>{{ item.used }} {{ item.asset }}</text></view
    >
    <view v-if="item.borrowed !== '0'"
      ><text>其中借款</text><text>{{ item.borrowed }} {{ item.asset }}</text></view
    >
  </view>
</template>
<script setup>
import { ref, watch } from 'vue'
import { validBalanceProof } from '../../utils/balanceSize.js'
const props = defineProps({ item: Object, closing: Boolean })
const expanded = ref(false)
watch(
  () => JSON.stringify(props.item),
  () => {
    expanded.value = false
  }
)
</script>
<style scoped>
.size-proof {
  background: #f7f8f9;
  border-radius: 6px;
  padding: 8px 10px;
  font-size: 12px;
}
.size-proof > view {
  display: flex;
  justify-content: space-between;
  gap: 6px;
  margin-top: 4px;
  color: #53616d;
}
.size-proof > view > text:last-child {
  font-variant-numeric: tabular-nums;
  text-align: right;
  overflow-wrap: anywhere;
}
.size-proof .proof-heading {
  align-items: baseline;
  margin-top: 0;
  color: var(--ink);
}
.proof-heading button {
  flex: none;
  margin: 0;
  padding: 3px 0 3px 4px;
  color: #555f6c;
  font-size: 11px;
}
</style>
