<template>
  <view class="form-row margin-condition-options">
    <text class="label">{{ pending ? '后续条件的借还方式' : '逐仓借还方式' }}</text>
    <view class="actions"
      ><button
        v-for="(label, key) in marginEffects"
        :key="key"
        :class="['chip', { on: draft.effect === key }]"
        :aria-pressed="draft.effect === key"
        @click="draft.effect = key"
      >
        {{ label }}
      </button></view
    >
    <template v-if="canBorrow(draft.effect)">
      <text class="small block">借款上限 · {{ asset }}</text>
      <view class="field"
        ><input
          v-model="draft.maxBorrow"
          class="condition-borrow-cap"
          type="digit"
          :placeholder="pending ? '默认按后续单最大所需金额' : '默认按核对时的资金缺口'"
        /><text>{{ asset }}</text></view
      >
      <button
        class="chip"
        :aria-pressed="draft.autoRepayAtCancel"
        @click="draft.autoRepayAtCancel = !draft.autoRepayAtCancel"
      >
        {{ draft.autoRepayAtCancel ? '☑' : '□' }}　撤单时归还本组未用借款
      </button>
      <text class="tiny muted block">{{
        pending
          ? '主单全成、后续条件生效时借款并开始计息。'
          : '条件单受理时借款并开始计息，OCO 两侧共用一笔冻结。'
      }}</text>
    </template>
    <text v-if="canRepay(draft.effect)" class="tiny muted block"
      >每次成交后用扣费后的实收资产归还同币种本息。</text
    >
  </view>
</template>
<script setup>
import { marginEffects, canBorrow, canRepay } from '../../utils/marginCredit.js'
defineProps({ draft: Object, asset: String, pending: Boolean })
</script>
<style scoped>
.margin-condition-options {
  display: grid;
  gap: 7px;
}
.chip {
  justify-self: start;
  margin: 0;
}
</style>
