<template>
  <view class="figures" :class="{ trial: !!item.trial, compact: !item.trial && !lot }">
    <view class="row head">
      <text>{{ lot ? '逐仓风险' : '风险指标' }}</text
      ><text>当前</text><text v-if="item.trial">试算</text>
    </view>
    <view v-for="field in fields" :key="field.key" class="row" :class="'measure-' + field.key">
      <text>{{ field.label }}</text>
      <text v-for="(m, i) in columns" :key="i" :class="color(m, field.key)">{{ value(m, field.key) }}</text>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { exposureSigned, exposureLevel } from '../../../shared/security/exposure.js'
const props = defineProps({ item: Object, lot: Boolean, summary: Boolean })
const columns = computed(() => (props.item.trial ? [props.item.live, props.item.trial] : [props.item.live]))
const labels = {
  price: '标记价',
  notional: '名义价值',
  net: '净敞口',
  maintenance: '维持保证金',
  pnl: '浮动盈亏',
  equity: '风险权益',
  ratio: '维持保证金率',
  level: '风险等级',
  warning: '预警笔数',
  critical: '本人触线',
  paired: '对手触线'
}
const fields = computed(() =>
  (props.lot
    ? ['price', 'pnl', 'equity', 'maintenance', 'ratio', 'level', 'paired']
    : props.summary
      ? ['notional', 'net', 'maintenance', 'warning', 'critical', 'paired']
      : ['price', 'notional', 'pnl', 'warning', 'critical', 'paired']
  ).map((key) => ({ key, label: labels[key] }))
)
function value(m, k) {
  if (k === 'net' || k === 'pnl') return exposureSigned(m[k])
  if (k === 'level') return exposureLevel[m.level]
  if (k === 'ratio') return m.ratio === null ? '权益非正' : m.ratio + '%'
  if (k === 'paired' && props.lot) return m.paired ? '已触线' : '未触线'
  return m[k]
}
function color(m, k) {
  if (['net', 'pnl'].includes(k)) return m[k] === '0' ? '' : m[k].startsWith('-') ? 'down' : 'up'
  if (k === 'level' || k === 'ratio') return m.level
  if (['warning', 'critical', 'paired'].includes(k) && m[k]) return k
  return ''
}
</script>
<style scoped>
.figures {
  background: #f8f9fa;
  border-radius: 6px;
  padding: 7px 9px;
  display: grid;
  gap: 4px;
  font-size: 12px;
}
.row {
  display: grid;
  grid-template-columns: minmax(86px, 1fr) minmax(0, 1.5fr);
  gap: 6px;
  text-align: right;
  overflow-wrap: anywhere;
  font-weight: 550;
}
.trial .row {
  grid-template-columns: minmax(76px, 0.95fr) repeat(2, minmax(0, 1fr));
}
.head,
.row text:first-child {
  color: #656f7e;
  font-weight: 400;
}
.row text:first-child {
  text-align: left;
}
.head {
  font-size: 11px;
  padding-bottom: 4px;
  border-bottom: 1px solid #e8ebef;
}
.trial .head text:last-child,
.warning {
  color: #8c6100;
  font-weight: 600;
}
.paired,
.critical {
  color: #d53353;
  font-weight: 600;
}
.normal {
  color: #08865d;
}
.compact {
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 9px 6px;
  padding: 10px;
}
.compact .row.head {
  display: none;
}
.compact .row {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  text-align: left;
  gap: 1px;
  font-size: 13px;
}
.compact .row text:first-child {
  font-size: 11px;
}
.compact .row:nth-child(3n) {
  align-items: center;
  text-align: center;
}
.compact .row:nth-child(3n + 1) {
  align-items: flex-end;
  text-align: right;
}
.compact .row text {
  max-width: 100%;
}
</style>
