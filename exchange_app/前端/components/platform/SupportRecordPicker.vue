<template>
  <Sheet title="选择业务回执" @close="$emit('close')">
    <view class="picker-panel">
      <view class="picker-filters">
        <view class="support-groups">
          <button v-for="(_,name) in receiptGroups" :key="name"
            :class="['tab',{on:name===group}]" :aria-pressed="name===group" @click="chooseGroup(name)">{{name}}</button>
        </view>
        <view class="support-types" :style="{gridTemplateColumns:'repeat('+(Object.keys(types).length>5?3:Object.keys(types).length)+',minmax(0,1fr))'}">
          <button
            v-for="(label, key) in types"
            :key="key"
            :class="['chip', { on: type === key }]"
            :aria-pressed="type === key"
            @click="switchType(key)"
          >
            {{ label }}
          </button>
        </view>
        <view class="support-search">
          <view class="field support-reference">
            <input
              v-model="draft"
              maxlength="128"
              :placeholder="['deposit','deposit_check'].includes(type) ? '完整交易哈希' : '完整业务编号'"
              confirm-type="search"
              @confirm="apply"
            />
          </view>
          <button class="chip" @click="apply">查询</button>
          <button v-if="search" class="text-btn" @click="reset">清除</button>
        </view>
      </view>
      <view :key="type + ':' + search + ':' + trail.length" class="support-results" :aria-busy="busy">
        <text v-if="error" class="small down block"
          >{{ error }} <button class="text-btn" @click="read">重试</button></text
        >
        <text v-else-if="busy && !items.length" class="small muted block">正在读取业务回执…</text>
        <text v-else-if="!items.length" class="small muted block">{{
          search ? '没有匹配的本人回执' : type==='deposit_check'?'暂无查询记录。请先到充币页输入交易哈希，选择未到账查询。':'暂无这类业务记录'
        }}</text>
        <button
          v-for="r in items"
          :key="r.key.id + '-' + (r.key.network || '') + '-' + (r.key.index ?? '')"
          class="support-record-option"
          @click="$emit('select', r.key)"
        >
          <view class="row-between"
            ><text class="strong">{{receiptQuantity(r)}}</text
            ><text class="small">{{ supportState(type, r.state) }}</text></view
          >
          <text class="small muted block">{{ r.network || walletName(r.wallet) }} · {{ when(r.created) }}</text>
          <text class="tiny muted block support-id"
            >{{ type==='deposit_check'?r.key.id.split(':')[2]:r.key.id
            }}<template v-if="r.key.index != null">
              · {{ r.key.index === -1 ? '原生币转入' : '序号 ' + r.key.index }}</template
            ></text
          >
        </button>
        <view v-if="trail.length || next" class="support-pages">
          <button class="chip" :disabled="busy || !trail.length" @click="back">上一页回执</button
          ><button class="chip" :disabled="busy || !next" @click="forward">下一页回执</button>
        </view>
      </view>
    </view>
  </Sheet>
</template>
<script setup>
import { ref, computed } from 'vue'
import Sheet from '../Sheet.vue'
import { profile, token, request, walletName, when } from '../../services/platform.js'
import { supportState } from '../../services/supportLabels.js'
import { useExitPages } from '../../services/exitPages.js'
import {validCheckRecord} from '../../../shared/security/deposit-check.js'
import {receiptGroups,receiptQuantity} from '../../utils/support.js'
defineEmits(['close', 'select'])
const group=ref('资金')
const types=computed(()=>receiptGroups[group.value])
function chooseGroup(name){
  if(group.value===name)return
  group.value=name
  switchType(Object.keys(types.value)[0])
}
const type = ref('deposit'),
  draft = ref(''),
  search = ref('')
const scope = computed(() =>
  token.value && profile.value?.user?.id
    ? '/tickets/records?type=' +
      type.value +
      (search.value ? '&reference=' + encodeURIComponent(search.value) : '')
    : ''
)
const { items, busy, error, next, trail, read, forward, back } = useExitPages(scope, {
  token,
  request,
  validate: (r) =>
    r.owner === profile.value?.user?.id &&
    r.type === type.value &&
    r.reference === search.value &&
    Array.isArray(r.items) && r.items.every(
      (t) =>
        t.key?.type === r.type && typeof t.key.id === 'string' && (r.type==='deposit_check' ? validCheckRecord(t, search.value) : !search.value || t.key.id === search.value)
    )
})
function switchType(value) {
  if (type.value !== value) {
    draft.value = ''
    search.value = ''
    type.value = value
  }
}
function apply() {
  const value = draft.value.trim()
  if (value === search.value) read()
  else search.value = value
}
function reset() {
  draft.value = ''
  search.value = ''
}
</script>
<style scoped>
/* Keep the tab targets in place while requests replace the result list. */
.picker-panel {
  display: grid;
  grid-template: auto minmax(0, 1fr) / minmax(0, 1fr);
  height: clamp(375px, 54vh, 440px);
}
.support-results {
  overflow-y: auto;
  overscroll-behavior: contain;
}
@media (max-height: 570px) {
  .picker-panel {
    height: auto;
    display: block;
  }
  .support-results {
    min-height: 120px;
    overflow: visible;
  }
}
.support-groups,
.support-search,
.support-pages {
  display: flex;
  align-items: center;
  gap: 7px;
  margin: 6px 0 12px;
}
.support-groups{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));background:#f5f6f8;border-radius:7px;padding:3px;gap:2px}
.support-groups .tab{width:100%;font-size:14px;justify-content:center;text-align:center}
.support-groups .tab.on{background:#fff;box-shadow:0 1px 3px #13161a12}
.support-types{display:grid;gap:5px;margin:8px 0 12px}
.support-types .chip{padding:7px 0;min-width:0;justify-content:center;text-align:center;font-size:12px}
.support-reference {
  flex: 1;
  width: auto;
  min-width: 0;
  min-height: 36px;
  padding: 0 9px;
  background: var(--soft);
}
.support-record-option {
  width: 100%;
  display: block;
  padding: 11px 0;
  text-align: left;
  border-bottom: 1px solid var(--line);
  background: #fff;
}
.support-id {
  overflow-wrap: anywhere;
}
.support-pages {
  justify-content: space-between;
}
</style>
