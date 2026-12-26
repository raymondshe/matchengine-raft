<template>
  <PageFrame v-if="practice" title="账户中心"><button class="btn primary section-gap" @click="changeMode(true)">返回平台账户</button>
    <view class="panel pad">
      <view class="profile">
        <view class="avatar"><Icon name="user" :size="25" color="#a37f19" /></view>
        <view class="grow">
          <text class="h2">{{ account.name }}</text>
          <text class="small muted">本机模拟账户</text>
        </view>
        <button class="chip" @click="editName">编辑</button>
      </view>
      <view class="divider" />
      <view class="list-row">
        <view class="inline gap8">
          <Icon name="sun" :size="18" />
          外观
        </view>
        <text class="small muted">Pro · 白色模式</text>
      </view>
      <view class="list-row">
        <view class="inline gap8">
          <Icon name="eye" :size="18" />
          隐藏资产估值
        </view>
        <switch :checked="account.hidden" color="#c99c14" @change="toggleHidden" />
      </view>
      <button class="list-row" @click="main('markets', { group: '自选' })">
        <view class="inline gap8">
          <Icon name="star" :size="18" />
          自选交易对
        </view>
        <view class="inline gap6 muted">
          {{ account.favorites.length }}
          <Icon name="right" :size="13" />
        </view>
      </button>
      <button class="list-row" @click="go('orders/index')">
        <view class="inline gap8">
          <Icon name="orders" :size="18" />
          订单与流水
        </view>
        <Icon name="right" :size="13" />
      </button>
      <button class="list-row" @click="go('services/index')">
        <view class="inline gap8">
          <Icon name="grid" :size="18" />
          全部服务
        </view>
        <Icon name="right" :size="13" />
      </button>
    </view>
    <view class="panel pad section-gap">
      <text class="h3">行情与账户</text>
      <text class="screen-note block section-gap">
        市场行情来自 Binance
        的公开数据接口。余额、委托、持仓和偏好保存在当前设备，资金操作均为本机模拟。未成交委托在客户端前台收到新行情时检查。
      </text>
    </view>
    <Sheet v-if="editing" title="编辑模拟账户昵称" @close="editing = false">
      <view class="field">
        <input v-model="draft" maxlength="20" placeholder="输入昵称" :focus="true" />
      </view>
      <button class="btn primary wide section-gap" @click="save">保存</button>
    </Sheet>
  </PageFrame>
</template>
<script setup>
import { ref } from 'vue'
import {changeMode} from '../../services/platform.js'
import PageFrame from '../../components/PageFrame.vue'
import Icon from '../../components/Icon.vue'
import Sheet from '../../components/Sheet.vue'
import { account, action, toggleHidden } from '../../services/account.js'
import { go, main, usePracticePage } from '../../utils/navigation.js'
import { toast } from '../../utils/format.js'
const practice = usePracticePage('account/index')
const draft = ref(''),
  editing = ref(false)
async function save() {
  const value = draft.value.trim().slice(0, 20)
  if (!value) return toast('请填写昵称')
  if (
    await action((a) => {
      a.name = value
    }, '昵称已保存')
  )
    editing.value = false
}

function editName() {
  draft.value = account.value.name
  editing.value = true
}
</script>
<style scoped>
.profile {
  display: flex;
  align-items: center;
  gap: 13px;
}
.avatar {
  width: 49px;
  height: 49px;
  background: #fff7d9;
  border-radius: 50%;
  display: flex;
  align-items: center;
  justify-content: center;
}
</style>
