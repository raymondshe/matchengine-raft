<template>
  <PageFrame v-if="practice" title="全部服务" wide>
    <view class="services-list">
      <button v-for="s in serviceList" :key="s.id" class="panel service" @click="openService(s.id)">
        <view class="service-pic"><Icon :name="s.icon" :size="23" color="#77612a" /></view>
        <view class="grow">
          <text class="h3">{{ s.title }}</text>
          <text class="small muted">{{ s.subtitle }}</text>
        </view>
        <Icon name="right" :size="14" />
      </button>
    </view>
  </PageFrame>
</template>
<script setup>
import PageFrame from '../../components/PageFrame.vue'
import Icon from '../../components/Icon.vue'
import { serviceList, openService, usePracticePage } from '../../utils/navigation.js'
const practice = usePracticePage('services/index')
</script>
<style scoped>
.services-list {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 12px;
}
.service {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 16px;
  text-align: left;
}
.service-pic {
  width: 41px;
  height: 41px;
  background: #fbf7e9;
  border-radius: 11px;
  display: flex;
  align-items: center;
  justify-content: center;
}
@media (max-width: 600px) {
  .services-list {
    grid-template-columns: 1fr;
    gap: 8px;
  }
  .service {
    padding: 12px;
  }
}
</style>
