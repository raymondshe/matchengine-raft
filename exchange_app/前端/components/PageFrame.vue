<template>
  <AppShell :active="active" :secondary="title">
    <view :class="['page', wide ? 'narrow' : 'form-page']">
      <button class="crumb" @click="back">
        <Icon name="left" :size="13" />
        返回
      </button>
      <view class="page-head secondary-head">
        <text class="h1">{{ title }}</text>
        <slot name="action" />
      </view>
      <slot />
    </view>
  </AppShell>
</template>
<script setup>
import AppShell from './AppShell.vue'
import Icon from './Icon.vue'
import { back } from '../utils/navigation.js'
defineProps({ title: String, active: String, wide: Boolean })
</script>
