<template>
  <view class="vip-view">
    <text v-if="error" class="small down" role="alert">{{ error }}</text>
    <view v-if="!page" class="panel pad line"
      ><text>{{ busy ? '正在读取会员权益…' : '读取失败' }}</text
      ><button class="text-btn" :disabled="busy" @click="read">重试</button></view
    >
    <template v-else>
      <view class="panel pad summary">
        <view class="line">
          <view class="vip-ident"
            ><view class="mark">V</view><text class="vip-level">VIP {{ progress.level }}</text
            ><text class="flag">{{
              active
                ? progress.level
                  ? '返费中'
                  : '累计中'
                : page.policy.revision === '0'
                  ? '未开启'
                  : '已暂停'
            }}</text></view
          >
          <button class="text-btn rules" @click="showRules = true">等级规则 ›</button>
        </view>
        <view class="line current"
          ><text class="muted">当前手续费返还比例</text
          ><text class="rate">{{ active ? percent : 0 }}<text class="pc">%</text></text></view
        >
        <text class="small muted block">{{
          !active
            ? page.policy.revision === '0'
              ? '平台开启返费后，收费成交才开始计入。'
              : '暂停期间不新增有效成交额，已成交的待结算返费仍会到账。'
            : progress.level
              ? '按每笔实际净手续费返还至资金账户。'
              : '达到 VIP 1 后，下一笔收费成交开始返费。'
        }}</text>
        <view v-if="progress.level < 5" class="line section-gap">
          <text class="strong">距离 VIP {{ progress.level + 1 }}</text
          ><text class="small">返费 {{ vipLevels[progress.level + 1].percent }}%</text>
        </view>
        <text v-if="remaining.length" class="tiny muted block"
          >近 30 天任一市场达标，同时满足 XLAN 持有量</text
        >
        <template v-if="remaining.length">
          <view v-for="p in remaining" :key="p.key" class="progress">
            <view class="line small">
              <text>{{ p.label }}</text>
              <view class="num"
                ><text class="strong">{{ p.value }}</text
                ><text class="muted"> / {{ p.total }} {{ p.unit }}</text></view
              >
            </view>
            <view class="track"
              ><view :class="['bar', { done: p.rest === '0' }]" :style="{ width: p.percent + '%' }"
            /></view>
            <text class="block tiny muted">{{
              p.rest === '0' ? '已达标' : '还差 ' + p.rest + ' ' + p.unit
            }}</text>
          </view>
        </template>
        <view v-else class="section-gap"
          ><text class="strong">已达到最高等级</text
          ><text class="small muted block"
            >现货及逐仓 {{ progress.spot }} USDT · 永续 {{ progress.perp }} USDT · 持有
            {{ progress.xlan }} XLAN</text
          ></view
        >
        <view class="line small">
          <text class="muted">持有 XLAN 无需锁仓</text
          ><button class="text-btn" @click="livePage('xlan')">平台币权益 ›</button>
        </view>
        <text v-if="progress.expires" class="tiny muted block"
          >{{ stamp(progress.expires.atMs) }} 起首笔 {{ progress.expires.volume }} USDT 不再计入</text
        >
      </view>
      <view class="panel pad">
        <view class="line"
          ><text class="h3">累计返费</text
          ><button class="text-btn small" @click="livePage('orders', { section: 'flows' })">
            资金流水 ›
          </button></view
        >
        <view v-if="page.summary.totals.length" class="rebates">
          <view v-for="a in page.summary.totals" :key="a.asset">
            <view class="vip-ident small muted"><Coin :code="a.asset" :size="15" />{{ a.asset }}</view>
            <text class="block numeric strong">{{ a.amount }}</text>
          </view>
        </view>
        <text v-else class="small muted">暂无返费到账</text>
      </view>
      <view class="panel pad history">
        <view class="line">
          <text class="h3">{{ reference ? '指定凭证' : '成交与返费' }}</text>
          <button v-if="reference" class="text-btn" @click="reference = ''">全部记录</button>
          <button
            v-else
            :class="['text-btn', 'vip-credits', { muted: !credits }]"
            :aria-pressed="credits"
            @click="credits = !credits"
          >
            {{ credits ? '✓ ' : '' }}只看已返费
          </button>
        </view>
        <view v-if="!reference" class="vip-tabs">
          <button
            v-for="(name, key) in vipMarkets"
            :key="key"
            :class="['vip-tab', { on: key === market }]"
            @click="market = key"
          >
            {{ name }}
          </button>
        </view>
        <view v-for="r in items" :key="r.id" class="vip-row" role="button" @click="selected = r.id">
          <view class="line">
            <view class="vip-ident"
              ><text class="strong">{{ r.symbol }}/USDT</text
              ><text class="flag">{{ vipMarkets[vipMarket(r)] }}</text></view
            >
            <text :class="['numeric', 'strong', { up: r.state === 'credited' }]"
              >{{ r.state === 'credited' ? '+' + r.amount + ' ' + r.asset : vipStates[r.state] }} ›</text
            >
          </view>
          <view class="line tiny muted"
            ><text>{{ stamp(r.matchedMs) }}</text
            ><text>VIP {{ r.level }} · {{ r.volume }} USDT</text></view
          >
        </view>
        <text v-if="!items.length" class="small block muted empty">{{
          reference ? '未找到本人凭证' : '暂无符合条件的成交'
        }}</text>
        <view v-if="next || trail.length" class="line">
          <button class="text-btn" :disabled="busy || !trail.length" @click="back">上一页</button>
          <text class="small">第 {{ trail.length + 1 }} 页</text>
          <button class="text-btn" :disabled="busy || !next" @click="forward">下一页</button>
        </view>
      </view>
    </template>
    <Sheet v-if="showRules" title="VIP 等级规则" @close="showRules = false">
      <view class="vip-rules">
        <text class="muted small">成交额单位为 USDT。现货包含逐仓，永续单独计算。</text>
        <view class="tiers tiny muted"
          ><text>等级</text><text>现货</text><text>永续</text><text>XLAN</text><text>返费</text></view
        >
        <view
          v-for="l in vipLevels"
          :key="l.level"
          :class="['tiers', 'numeric', { reached: l.level === progress?.level }]"
        >
          <text>VIP {{ l.level }}</text
          ><text>{{ l.spot }}</text
          ><text>{{ l.perp }}</text
          ><text>{{ l.xlan }}</text
          ><text>{{ l.percent }}%</text>
        </view>
        <text
          >现货与永续达标任一项，再满足 XLAN 持有量，即可获得对应等级。XLAN 只看成交前余额，不额外扣除。</text
        >
        <text
          >只计返费开启期间有实收手续费的站内成交。每笔按此前 30
          天的成交额定级，本笔从下一笔起计入。持有量下降或旧成交到期可能导致降级。</text
        >
        <text
          >先扣除 XLAN 抵扣返还，或等待 BNB
          抵扣结果。按净手续费乘返费比例，向下取到八位小数，同币种转至资金账户。资金费、利息和已免收部分不计。</text
        >
        <text class="small muted">以上为本站规则。时间使用北京时间。</text>
      </view>
    </Sheet>
    <Sheet v-if="record" title="VIP 返费凭证" @close="selected = ''">
      <view class="vip-receipt">
        <view class="line"
          ><text class="h3">{{ record.symbol }}/USDT · {{ vipMarkets[vipMarket(record)] }}</text
          ><text class="flag">{{ vipStates[record.state] }}</text></view
        >
        <view class="credit">
          <text class="small muted">资金账户到账</text>
          <text class="block strong num">{{
            record.amount != null ? record.amount + ' ' + record.asset : '等待确认'
          }}</text>
          <text class="small muted"
            >{{ record.settledMs ? stamp(record.settledMs) : '按抵扣后的实收手续费计算'
            }}{{ record.movement ? ' · 流水 #' + record.movement : '' }}</text
          >
        </view>
        <view class="line"
          ><text>本笔等级</text
          ><text class="strong">VIP {{ record.level }} · 返 {{ record.percent }}%</text></view
        >
        <view class="line"
          ><text>计入成交额</text
          ><text>{{ record.volume }} USDT · {{ record.maker ? '挂单' : '吃单' }}</text></view
        >
        <view v-if="record.xlanOffset !== '0'" class="line"
          ><text>XLAN 已返还</text><text>{{ record.xlanOffset }} {{ record.asset }}</text></view
        >
        <view v-if="record.bnb" class="line"
          ><text>BNB 抵扣</text
          ><text>{{
            record.bnb === 'applied' ? '已抵扣' : record.bnb === 'pending' ? '结算中' : '按原币收取'
          }}</text></view
        >
        <view v-if="record.asset" class="line"
          ><text>计返净手续费</text><text>{{ record.basis }} {{ record.asset }}</text></view
        >
        <view class="prior">
          <text class="strong">成交前等级依据</text>
          <view class="line"
            ><text>近 30 天现货及逐仓</text><text>{{ record.spot }} USDT</text></view
          >
          <view class="line"
            ><text>近 30 天永续</text><text>{{ record.perp }} USDT</text></view
          >
          <view class="line"
            ><text>当时持有</text><text>{{ record.xlan }} XLAN</text></view
          >
        </view>
        <text class="block tiny muted"
          >成交 #{{ record.fill }} · {{ stamp(record.matchedMs) }} · 规则版本 {{ record.revision }}</text
        >
        <text class="block tiny muted">凭证 {{ record.id }}</text>
        <button
          v-if="record.movement"
          class="btn primary wide vip-transfer"
          :disabled="profile?.user?.frozen"
          @click="
            livePage('funds', {
              mode: 'transfer',
              section: 'vip',
              order: record.id,
              to: 'spot',
              asset: record.asset
            })
          "
        >
          划入现货账户
        </button>
        <view class="line">
          <button class="text-btn vip-fill" @click="showFill(record)">查看原成交</button>
          <button
            v-if="record.xlanReceipt"
            class="text-btn"
            @click="livePage('xlan', { order: record.xlanReceipt })"
          >
            XLAN 凭证
          </button>
          <button class="text-btn vip-support" @click="ask(record)">咨询客服</button>
        </view>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed } from 'vue'
import Sheet from '../Sheet.vue'
import Coin from '../Coin.vue'
import { chartDate } from '../../utils/chartTime.js'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { request, token, profile, livePage, contactReceipt } from '../../services/platform.js'
import { vipLevels, vipStates, vipMarket, vipMarkets, vipProgress, validVipPage } from '../../utils/vip.js'
const props = defineProps({ owner: String, reference: String })
const owner = props.owner,
  market = ref('all'),
  credits = ref(false),
  reference = ref(props.reference || ''),
  selected = ref(''),
  showRules = ref(false)
const stamp = (n) => chartDate(n, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
const visible = useChartVisibility()
const filters = computed(() => ({ market: market.value, credits: credits.value, reference: reference.value }))
const scope = computed(() => {
  if (!visible.value || profile.value?.user?.id !== owner) return ''
  const f = filters.value
  return (
    '/fees/vip?scope=mine' +
    (f.reference ? '&reference=' + encodeURIComponent(f.reference) : '') +
    (f.market !== 'all' ? '&market=' + f.market : '') +
    (f.credits ? '&credits=true' : '')
  )
})
const { items, page, trail, next, error, busy, read, forward, back } = useExitPages(scope, {
  token,
  request,
  validate: (r) => validVipPage(r, owner, filters.value),
  interval: (p) => (p?.items.some((r) => r.state === 'pending') ? 2500 : 20000)
})
const progress = computed(() => page.value?.summary.progress)
const remaining = computed(() => (progress.value ? vipProgress(progress.value) : []))
const percent = computed(() => vipLevels[progress.value.level].percent)
const active = computed(() => page.value?.policy.active)
const record = computed(() => items.value.find((r) => r.id === selected.value))
const showFill = (r) =>
  livePage('orders', { section: 'executions', order: r.order, symbol: r.symbol, mode: vipMarket(r) })
const ask = (r) =>
  contactReceipt(r.state === 'pending' ? { type: 'order', id: r.order } : { type: 'vip', id: r.id })
</script>
<style scoped>
.vip-view,
.vip-rules,
.vip-receipt,
.prior {
  display: grid;
  gap: 9px;
  grid-template-columns: minmax(0, 1fr);
  font-size: 13px;
  line-height: 1.55;
  overflow-wrap: anywhere;
  min-width: 0;
  font-variant-numeric: tabular-nums;
}
.line,
.vip-ident {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.line {
  justify-content: space-between;
  flex-wrap: wrap;
}
.line > text:last-child,
.num {
  text-align: right;
}
.line .text-btn {
  margin: 0;
  padding: 0;
  min-height: 30px;
  font-size: 12px;
}
.vip-ident {
  gap: 5px;
}
.mark {
  border-radius: 6px;
  background: #fcd535;
  color: #1e2329;
  width: 23px;
  font-size: 16px;
  line-height: 23px;
  text-align: center;
  font-weight: 900;
  font-style: italic;
}
.vip-level {
  font-size: 21px;
  font-weight: 700;
}
.rate {
  font-size: 26px;
  font-weight: 700;
  line-height: 1.25;
}
.pc {
  font-size: 16px;
}
.flag {
  background: #f5f6f8;
  border-radius: 4px;
  color: #535d6c;
  padding: 1px 5px;
  font-size: 11px;
}
.current {
  margin-top: 10px;
}
.progress {
  margin: 9px 0;
}
.track,
.bar {
  height: 5px;
  border-radius: 3px;
  background: #eff1f4;
  margin: 5px 0;
  overflow: hidden;
}
.bar {
  margin: 0;
  background: #f3bd10;
}
.done {
  background: #16986a;
}
.rebates {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px;
  margin-top: 6px;
  font-size: 15px;
}
.vip-tabs {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 3px;
  padding: 3px;
  background: #f5f6f8;
  border-radius: 6px;
  margin: 8px 0;
}
.vip-tab {
  display: flex;
  justify-content: center;
  align-items: center;
  text-align: center;
  font-size: 13px;
  border: 1px solid transparent;
  background: transparent;
  border-radius: 5px;
  color: #5e6673;
  margin: 0;
  padding: 0;
  line-height: 29px;
}
.vip-tab:after {
  border: none;
}
.on {
  color: #181a20;
  font-weight: 650;
  background: white;
  border-color: #e6b632;
}
.vip-row {
  border-bottom: 1px solid #edf0f2;
  padding: 11px 0;
  cursor: pointer;
}
.vip-row:last-child {
  border-bottom: none;
  padding-bottom: 0;
}
.vip-row .tiny {
  margin-top: 5px;
}
.empty {
  text-align: center;
  padding: 17px;
}
.tiers {
  display: grid;
  grid-template-columns: 1fr 1.4fr 1.6fr 1fr 0.9fr;
  align-items: center;
  gap: 3px;
  text-align: right;
  font-size: 12px;
  line-height: 1.65;
}
.tiers > text:first-child {
  text-align: left;
}
.reached {
  font-weight: 700;
  color: #9a6b00;
  background: #fff8e4;
  border-radius: 4px;
}
.credit,
.prior {
  background: #f6f7f9;
  padding: 10px;
  border-radius: 6px;
}
.credit .num {
  font-size: 21px;
  text-align: left;
}
.prior {
  font-size: 12px;
  gap: 4px;
}
@media (max-width: 360px) {
  .tiers {
    font-size: 10.5px;
  }
  .line {
    gap: 4px;
  }
}
</style>
