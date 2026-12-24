<template>
  <picker :range="options" @change="$emit('update:modelValue', options[$event.detail.value])">
    <view class="pick">
      <view class="inline gap8">
        <Coin :code="modelValue" :size="25" />
        <text class="strong">{{ modelValue }}</text>
        <text class="small muted">{{ coins[modelValue]?.name }}</text>
      </view>
      <Icon name="down" :size="14" />
    </view>
  </picker>
</template>
<script setup>
import Coin from './Coin.vue'
import Icon from './Icon.vue'
import { coins } from '../data/coins.js'
defineProps({ modelValue: String, options: Array })
defineEmits(['update:modelValue'])
</script>
