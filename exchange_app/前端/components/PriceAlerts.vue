<template>
  <Sheet title="价格提醒" @close="$emit('close')">
    <MarketAlertEditor v-if="liveMode" v-model="draft" :source="source" :symbol="pair.symbol" interval="1h" @dismiss="$emit('close')" />
    <template v-else>
    <text class="h3">{{ pair.base }} / {{ pair.quote }}</text>
    <text class="small muted block">最新价 {{ price(pair.price, pair.quote) }}</text>
    <view class="form-row">
      <view class="tabs">
        <button :class="['tab', { on: above }]" @click="above = true">价格达到或高于</button>
        <button :class="['tab', { on: !above }]" @click="above = false">价格达到或低于</button>
      </view>
    </view>
    <view class="field">
      <input v-model="target" type="digit" placeholder="输入提醒价格" />
      <text>{{ pair.quote }}</text>
    </view>
    <text class="form-tip block section-gap">
      客户端在前台收到满足条件的新报价后，将在通知中心提醒一次。
    </text>
    <button class="btn primary wide section-gap" :disabled="busy" @click="add">创建提醒</button>
    <view v-for="a in alerts" :key="a.id" class="list-row">
      <view>
        <text>{{ a.above ? '≥' : '≤' }} {{ price(a.target, pair.quote) }}</text>
        <text class="tiny muted block">
          {{ a.firedAt ? '已触发 · ' + stamp(a.firedAt) : '等待触发' }}
        </text>
      </view>
      <button class="chip" @click="remove(a.id)">移除</button>
    </view>
    </template>
  </Sheet>
</template>
<script setup>
import { ref, computed, watch } from 'vue'
import MarketAlertEditor from './chart/MarketAlertEditor.vue'
import { liveMode } from '../services/platform.js'
import { freshAlertDraft, alertPrice } from '../utils/priceAlerts.js'
import Sheet from './Sheet.vue'
import { account, action } from '../services/account.js'
import { setAlert } from '../services/ledger.js'
import { price, stamp } from '../utils/format.js'
const props = defineProps({ pair: Object, source:{type:String,default:'spot'} })
defineEmits(['close'])
const draft=ref(freshAlertDraft(alertPrice(props.pair.price)))
watch(()=>[props.pair.symbol,props.source],()=>{draft.value=freshAlertDraft(alertPrice(props.pair.price))})
const above = ref(true),
  target = ref(''),
  busy = ref(false)
const alerts = computed(() => account.value.alerts.filter((a) => a.symbol === props.pair.symbol))
async function add() {
  if (busy.value) return
  busy.value = true
  if (await action((b) => setAlert(b, props.pair.symbol, target.value, above.value), '价格提醒已保存'))
    target.value = ''
  busy.value = false
}
const remove = (id) =>
  action((b) => {
    b.alerts = b.alerts.filter((a) => a.id !== id)
  }, '已移除提醒')
</script>
