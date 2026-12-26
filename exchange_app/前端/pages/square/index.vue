<template>
  <PageFrame v-if="practice" title="广场" wide>
    <view class="section-head">
      <view class="tabs">
        <button
          v-for="g in ['发现', '我的笔记', '收藏']"
          :key="g"
          :class="['tab', { on: tab === g }]"
          @click="tab = g"
        >
          {{ g }}
        </button>
      </view>
      <button class="btn primary" @click="compose = true">
        <Icon name="plus" :size="14" />
        写笔记
      </button>
    </view>
    <view class="split">
      <view class="stack">
        <view v-for="p in feed" :key="p.id" class="panel pad">
          <view class="row-between">
            <view class="inline gap8">
              <view class="author-icon">
                <Icon :name="p.lesson ? 'book' : 'user'" :size="17" color="#8a7021" />
              </view>
              <view>
                <text class="strong">{{ p.lesson ? '交易学院' : account.name }}</text>
                <text class="tiny muted block">
                  {{ p.lesson ? '入门课程' : '本机笔记 · ' + stamp(p.at) }}
                </text>
              </view>
            </view>
            <button v-if="p.symbol" class="chip" @click="detail(p.symbol)">{{ p.symbol }}</button>
          </view>
          <text v-if="p.title" class="h3 section-gap">{{ p.title }}</text>
          <text class="post-body">{{ p.body }}</text>
          <button v-if="p.lesson" class="text-btn" @click="go('academy/index', { lesson: p.lesson })">
            阅读课程
            <Icon name="arrow" :size="13" />
          </button>
          <view class="post-actions">
            <button class="text-btn" @click="toggle('liked', p.id)">
              <Icon
                name="heart"
                :size="16"
                :filled="account.liked.includes(p.id)"
                :color="account.liked.includes(p.id) ? '#db5a6c' : '#7a838e'"
              />
              {{ account.liked.includes(p.id) ? '已赞' : '点赞' }}
            </button>
            <button class="text-btn" @click="openThread(p)">
              <Icon name="chat" :size="16" />
              回复 {{ account.comments.filter((c) => c.post === p.id).length || '' }}
            </button>
            <button class="text-btn" @click="toggle('savedPosts', p.id)">
              <Icon
                name="star"
                :size="16"
                :filled="account.savedPosts.includes(p.id)"
                :color="account.savedPosts.includes(p.id) ? '#d4a523' : '#7a838e'"
              />
              {{ account.savedPosts.includes(p.id) ? '已收藏' : '收藏' }}
            </button>
          </view>
        </view>
        <Empty v-if="!feed.length" :title="tab === '收藏' ? '暂无收藏' : '还没有交易笔记'" icon="chat" />
      </view>
      <view class="panel pad">
        <text class="h3">关注行情</text>
        <button v-for="s in featured" :key="s" class="list-row" @click="detail(s)">
          <view class="inline gap8">
            <Coin :code="quotes[s].base" :size="25" />
            <text class="strong">{{ quotes[s].base }}</text>
          </view>
          <text :class="tone(quotes[s].change)">{{ pct(quotes[s].change) }}</text>
        </button>
      </view>
    </view>
    <Sheet v-if="compose" title="写交易笔记" @close="compose = false">
      <textarea
        v-model="body"
        class="editor"
        maxlength="500"
        placeholder="记录你的交易观察"
        auto-height
      />
      <view class="form-row">
        <text class="label">关联交易对</text>
        <picker :range="options" @change="symbol = options[$event.detail.value]">
          <view class="pick">
            {{ symbol }}
            <Icon name="down" :size="13" />
          </view>
        </picker>
      </view>
      <text class="form-tip">笔记和回复保存在当前模拟账户。</text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="publish">保存笔记</button>
    </Sheet>
    <Sheet v-if="thread" title="回复" @close="thread = null">
      <view v-for="c in replies" :key="c.id" class="comment">
        <view class="row-between">
          <text class="strong">{{ account.name }}</text>
          <text class="tiny muted">{{ stamp(c.at) }}</text>
        </view>
        <text class="post-body">{{ c.body }}</text>
      </view>
      <Empty v-if="!replies.length" title="暂无回复" icon="chat" />
      <view class="field"><input v-model="reply" maxlength="160" placeholder="写下本机回复" /></view>
      <button class="btn primary wide section-gap" :disabled="busy" @click="comment">保存回复</button>
    </Sheet>
  </PageFrame>
</template>
<script setup>
import { ref, computed } from 'vue'
import PageFrame from '../../components/PageFrame.vue'
import Sheet from '../../components/Sheet.vue'
import Empty from '../../components/Empty.vue'
import Icon from '../../components/Icon.vue'
import Coin from '../../components/Coin.vue'
import { lessons } from '../../data/lessons.js'
import { featured } from '../../data/coins.js'
import { quotes } from '../../services/market.js'
import { account, action } from '../../services/account.js'
import { stamp, pct, tone, toast } from '../../utils/format.js'
import { go, detail, usePracticePage } from '../../utils/navigation.js'
const practice = usePracticePage('square/index')
const tab = ref('发现'),
  compose = ref(false),
  body = ref(''),
  reply = ref(''),
  thread = ref(null),
  busy = ref(false),
  symbol = ref('不关联')
const options = ['不关联', ...featured]
const editorial = lessons.map((l) => ({
  id: 'lesson-' + l.id,
  lesson: l.id,
  title: l.title,
  body: l.sections[0][1]
}))
const feed = computed(() =>
  [...account.value.posts, ...editorial].filter(
    (p) =>
      tab.value === '发现' ||
      (tab.value === '我的笔记' ? !p.lesson : account.value.savedPosts.includes(p.id))
  )
)
const replies = computed(() => account.value.comments.filter((c) => c.post === thread.value?.id))
const toggle = (key, id) =>
  action((b) => {
    b[key] = b[key].includes(id) ? b[key].filter((s) => s !== id) : [...b[key], id]
  })
async function publish() {
  if (busy.value) return
  const content = body.value.trim()
  if (!content) return toast('请填写笔记内容')
  busy.value = true
  if (
    await action((b) => {
      b.posts.unshift({
        id: 'post-' + ++b.sequence,
        at: Date.now(),
        symbol: symbol.value === '不关联' ? '' : symbol.value,
        body: content
      })
    }, '笔记已保存')
  ) {
    compose.value = false
    body.value = ''
    tab.value = '我的笔记'
  }
  busy.value = false
}
async function comment() {
  if (busy.value || !thread.value) return
  const content = reply.value.trim()
  if (!content) return toast('请填写回复')
  busy.value = true
  const post = thread.value.id
  if (
    await action((b) => {
      b.comments.push({ id: 'reply-' + ++b.sequence, at: Date.now(), post, body: content })
    }, '回复已保存')
  )
    reply.value = ''
  busy.value = false
}

function openThread(post) {
  thread.value = post
  reply.value = ''
}
</script>
<style scoped>
.author-icon {
  width: 33px;
  height: 33px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  background: #fff7dc;
}
.post-body {
  display: block;
  line-height: 1.8;
  color: #515a66;
  margin: 10px 0;
  white-space: pre-wrap;
  word-break: break-word;
}
.post-actions {
  display: flex;
  align-items: center;
  gap: 24px;
  border-top: 1px solid var(--line);
  margin-top: 15px;
  padding-top: 12px;
}
.editor {
  min-height: 88px;
  border: 1px solid #dce0e5;
  border-radius: 8px;
  padding: 10px;
  width: 100%;
  font-size: 14px;
}
.comment {
  margin-bottom: 12px;
  border-bottom: 1px solid var(--line);
}
</style>
