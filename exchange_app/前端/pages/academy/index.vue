<template>
  <PageFrame title="交易学院" wide>
    <view v-if="current" class="panel article">
      <button class="text-btn" @click="current = null">
        <Icon name="left" :size="13" />
        全部课程
      </button>
      <view class="article-top">
        <view class="row gap8">
          <Icon :name="current.icon" color="#aa8615" />
          <text class="small muted">{{ current.time }}</text>
        </view>
        <button class="text-btn" @click="bookmark(current.id)">
          <Icon
            name="star"
            :size="16"
            :filled="account.bookmarks.includes(current.id)"
            :color="account.bookmarks.includes(current.id) ? '#d7ac26' : '#818998'"
          />
          {{ account.bookmarks.includes(current.id) ? '已收藏' : '收藏' }}
        </button>
      </view>
      <text class="h1">{{ current.title }}</text>
      <text class="muted block section-gap">{{ current.subtitle }}</text>
      <view v-for="s in current.sections" :key="s[0]" class="lesson-section">
        <text class="h3">{{ s[0] }}</text>
        <text>{{ s[1] }}</text>
      </view>
      <button class="btn primary section-gap" @click="practice">
        {{ current.id === 'candles' ? '打开 BTC K 线' : '前往模拟练习' }}
        <Icon name="arrow" :size="14" />
      </button>
    </view>
    <view v-else>
      <view class="academy-banner panel">
        <image src="/static/academy.webp" mode="aspectFill" />
        <view>
          <text class="label">入门课程</text>
          <text class="h1">交易基础</text>
        </view>
      </view>
      <view class="tabs section-gap">
        <button :class="['tab', { on: !saved }]" @click="saved = false">全部课程</button>
        <button :class="['tab', { on: saved }]" @click="saved = true">我的收藏</button>
      </view>
      <view class="lesson-grid">
        <button v-for="l in filtered" :key="l.id" class="panel pad card-link" @click="current = l">
          <view class="row-between">
            <Icon :name="l.icon" color="#9b7d20" />
            <text class="small muted">{{ l.time }}</text>
          </view>
          <text class="h3 section-gap">{{ l.title }}</text>
          <text class="small muted">{{ l.subtitle }}</text>
        </button>
      </view>
      <Empty v-if="!filtered.length" title="还没有收藏的课程" icon="book" />
    </view>
  </PageFrame>
</template>
<script setup>
import { ref, computed } from 'vue'
import { onLoad } from '@dcloudio/uni-app'
import PageFrame from '../../components/PageFrame.vue'
import Icon from '../../components/Icon.vue'
import Empty from '../../components/Empty.vue'
import { account, action } from '../../services/account.js'
import { lessons } from '../../data/lessons.js'
import { detail, main } from '../../utils/navigation.js'
const current = ref(null),
  saved = ref(false)
onLoad((o) => {
  current.value = lessons.find((l) => l.id === o?.lesson) || null
})
const filtered = computed(() =>
  lessons.filter((l) => !saved.value || account.value.bookmarks.includes(l.id))
)
const bookmark = (id) =>
  action((a) => {
    a.bookmarks = a.bookmarks.includes(id) ? a.bookmarks.filter((k) => k !== id) : [...a.bookmarks, id]
  })
function practice() {
  const id = current.value.id
  if (id === 'candles') detail('BTCUSDT')
  else main({ orders: 'trade', futures: 'futures', wallet: 'assets' }[id])
}
</script>
<style scoped>
.academy-banner {
  height: 164px;
  overflow: hidden;
  position: relative;
  display: flex;
  align-items: center;
  padding: 25px;
}
.academy-banner image {
  position: absolute;
  inset: 0;
  height: 100%;
  width: 100%;
}
.academy-banner > view {
  z-index: 1;
}
.academy-banner .h1 {
  margin-top: 7px;
}
.lesson-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 12px;
  margin-top: 12px;
}
.article {
  padding: 28px;
  max-width: 820px;
  margin: auto;
}
.article-top {
  display: flex;
  justify-content: space-between;
  margin: 22px 0 12px;
}
.lesson-section {
  margin-top: 24px;
}
.lesson-section > text:last-child {
  display: block;
  line-height: 1.9;
  color: #525b67;
  margin-top: 7px;
}
.lesson-grid .section-gap {
  margin-top: 12px;
}
@media (max-width: 720px) {
  .article {
    padding: 16px;
  }
  .lesson-grid {
    gap: 8px;
  }
  .academy-banner {
    height: 112px;
  }
}
</style>
