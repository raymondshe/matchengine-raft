<template>
  <view class="overlay" @click.self="$emit('close')">
    <view class="sheet" role="dialog" aria-modal="true" :aria-label="title">
      <view class="sheet-head">
        <text class="h2">{{ title }}</text>
        <button class="icon-btn" aria-label="关闭" @click="$emit('close')">
          <Icon name="close" />
        </button>
      </view>
      <view class="sheet-content"><slot /></view>
    </view>
  </view>
</template>
<script setup>
import Icon from './Icon.vue'
defineProps({ title: String })
defineEmits(['close'])
</script>
<style scoped>
.overlay {
  position: fixed;
  inset: 0;
  z-index: 1100;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  background: rgba(28, 35, 44, 0.28);
  box-sizing: border-box;
}
.sheet {
  width: 100%;
  max-width: 460px;
  max-height: 84vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  box-sizing: border-box;
  background: white;
  border: 1px solid #eceef0;
  border-radius: 10px;
  box-shadow: 0 16px 72px #20273121;
}
.sheet-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex: none;
  padding: 19px 22px 13px;
  border-bottom: 1px solid #eceef0;
}
.sheet-content {
  padding: 18px 22px 22px;
  overflow: auto;
}
.sheet-head .h2 {
  font-size: 21px;
}
@media (max-width: 680px) {
  .overlay {
    align-items: flex-end;
    padding: 0;
  }
  .sheet {
    border-radius: 12px 12px 0 0;
    max-height: 86vh;
    max-width: none;
    padding-bottom: env(safe-area-inset-bottom, 0px);
  }
  .sheet-content {
    padding: 16px 18px 22px;
  }
}
</style>
