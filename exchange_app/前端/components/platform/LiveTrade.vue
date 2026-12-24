<template>
  <view class="stack">
    <TradeRequestRecovery
      v-if="data?.user?.id && (!review || hiddenReview)"
      :owner="data.user.id"
      :frozen="!!data.user.frozen"
      @resolved="recoveredRequest"
    />
    <view class="panel pad">
      <view class="section-head">
        <view>
          <text class="h2">{{ perp ? 'U 本位逐仓合约' : margin ? '逐仓杠杆交易' : '现货交易' }}</text>
          <text class="small muted">站内订单簿 · USDT 计价</text>
        </view>
        <button v-if="perp" class="text-btn pnl-link" @click="livePage('pnl')">盈亏分析</button>
        <button v-if="!margin&&!perp" class="text-btn" @click="livePage('convert')">闪兑</button>
        <TradeRules :proceeds="!perp && !margin && market?.rules?.opoAllowed===true" :trailing-filter="market?.rules?.trailingDeltaFilter" :condition-peg="market?.rules?.conditionalPegAllowed" :spot-peg="market?.rules?.pegInstructionsAllowed" :symbol="symbol" :quote-market="market?.rules?.quoteOrderQtyMarketAllowed" :fees="market?.rules?.feeSchedule" :order-lists="market?.rules?.orderLists" :order-limits="market?.rules?.openOrderLimits" :owner="data.user.id" :wallet="wallet" :market="perp ? 'futures' : margin ? 'margin' : 'spot'" />
        <button class="text-btn" @click="livePage('funds', { mode: 'transfer', to: wallet })">
          划转资金
        </button>
      </view>
      <text v-if="error" class="warning-text block">{{ error }}</text>
      <text v-if="marketHeld" class="warning-text block">已入账区块正在复核，{{ symbol }} 现货暂缓新委托。</text>
      <text v-if="unsupported" class="warning-text block">
        {{ initialSymbol }} 尚未开放本站{{ perp ? '合约' : '现货' }}。请先选择已开放的交易对。
      </text>
      <button v-if="unsupported" class="chip" @click="pick({ detail: { value: 0 } })">
        切换至 {{ symbols[0] }}/USDT
      </button>
      <view class="row gap12">
        <Coin :code="symbol" />
        <button v-if="!perp && !margin" class="spot-symbol inline gap6" aria-label="选择现货交易对" @click="marketPicker=true">
          <text class="h2">{{ symbol }} / USDT</text><Icon name="down" :size="14" />
        </button>
        <button v-else-if="margin" class="inline gap6" aria-label="选择杠杆交易对" @click="emit('choose-market')"><text class="h2">{{ symbol }} / USDT</text><Icon name="down" :size="14"/></button>
        <picker v-else :range="symbols" @change="pick">
          <view class="inline gap6">
            <text class="h2">{{ symbol }} / USDT</text>
            <Icon name="down" :size="14" />
          </view>
        </picker>
        <button v-if="perp&&!unsupported" class="text-btn small open-calculator" :disabled="busy||!!review" @click="showCalculator()">合约计算器 ›</button>
        <text v-else class="badge">{{ perp ? '合约' : margin ? '杠杆' : '现货' }}</text>
      </view>
      <Sheet v-if="calculator" title="合约计算器" @close="calculator=null">
        <PerpCalculator :key="data.user.id+calculator.symbol" :owner="data.user.id" :symbol="calculator.symbol"
          :mark="calculator.symbol===symbol ? market?.mark : null" :lot="calculator.lot"
          :available="available(calculator.lot)" :free="free('futures','USDT')" :initial="calculator"
          @apply="applyCalculation" />
      </Sheet>
      <Sheet v-if="marketPicker" title="选择现货交易对" @close="marketPicker=false">
        <button v-for="(code,i) in symbols" :key="code" class="spot-choice list-row" :aria-pressed="code===symbol" @click="pick({detail:{value:i}});marketPicker=false">
          <view class="row gap8"><Coin :code="code"/><text class="strong">{{ code }} / USDT</text></view><text v-if="code===symbol" class="small muted">当前</text>
        </button>
      </Sheet>
      <view class="reference-prices small" :class="{ dual: perp }" role="button"
        aria-label="查看参考价状态" @click="showReference=true">
        <view><text class="muted">{{ perp ? '合约标记价' : '现货参考价' }}</text>
          <text class="reference-number">{{ market?.mark?.price || '—' }}<text v-if="!perp" class="tiny muted"> USDT</text></text></view>
        <view v-if="perp"><text class="muted">永续指数价</text>
          <text class="reference-number">{{ market?.index?.price || '—' }}</text></view>
      </view>
      <Sheet v-if="showReference" title="参考价状态" @close="showReference=false">
        <view class="stack reference-detail">
          <view class="row-between">
            <text class="h3">{{symbol}} / USDT · {{perp?'永续':'现货'}}</text>
            <button class="text-btn small" @click="load">重新核对</button>
          </view>
          <text :class="['small',market?.mark?.fresh?'':'warning-text']">{{market?.mark?.fresh?'当前采样在有效期内':referenceMessage}}</text>
          <view v-if="market" class="summary-box">
            <view class="ref-detail-row"><text class="muted">采集来源</text><text>{{referenceSourceName}}</text></view>
            <view class="ref-detail-row"><text class="muted">{{perp?'合约标记价':'现货参考价'}}</text><text>{{market.mark?.price || '—'}}</text></view>
            <view v-if="perp" class="ref-detail-row"><text class="muted">永续指数价</text><text>{{market.index?.price || '—'}}</text></view>
            <view class="ref-detail-row"><text class="muted">采样时间</text><text>{{quoteTime(market.mark?.atMs)}}</text></view>
            <view class="ref-detail-row"><text class="muted">有效至</text><text>{{quoteTime(market.mark?.validUntilMs)}}</text></view>
            <view class="ref-detail-row"><text class="muted">最近检查</text><text>{{quoteTime(market.referenceFeed?.checkedAtMs)}}</text></view>
          </view>
          <text v-if="error" class="warning-text small">{{error}}</text>
          <text class="tiny muted">时间为北京时间。有效期从采样时刻起算，最长 90 秒。过期数值仅供回看。{{perp?'标记价用于强平判断，指数价用于资金费计算。':''}}提交操作时服务器会重新核验。</text>
        </view>
      </Sheet>
      <view v-if="perp" class="row-between break-futures-link">
        <text class="small" :class="cooling?'gold':'muted'">{{cooling?'仅可减仓 · '+beijing(cooling.untilMs).slice(5)+' 结束（北京）':'交易保护'}}</text>
        <button class="text-btn small open-cooling" @click="livePage('cooling',{mode:'futures'})">开仓冷静期 ›</button>
      </view>
      <DualPrice v-if="perp && market?.referenceFeed?.source===dualSource" :symbol="symbol" :status="market.mark && !market.mark.fresh && market.referenceFeed.status==='ok'?'stale':market.referenceFeed.status" />
      <view v-if="perp && market?.referenceFeed?.source==='bitget-usdt-futures'" class="tiny muted block sandbox-quote">
        <text>隔离联调 · Bitget 永续行情</text>
        <text>{{market.mark?.fresh?'标记与指数同一采样':'等待有效采样'}}</text>
      </view>
      <text v-if="market && !market.mark?.fresh" class="tiny muted block reference-state" role="status">
        {{ referenceMessage }}
      </text>
      <button v-if="perp && validClearing(market?.riskSettlement,symbol) && market.riskSettlement.stage!=='done'"
        class="chip" @click="livePage('riskClearing',{symbol,order:market.riskSettlement.id})">风控结算进度 · {{ clearingStages[market.riskSettlement.stage] }}</button>
      <text v-else-if="perp && market?.riskAdmission" class="small muted block" role="status">
        {{ market.riskAdmission.reason==='conditions' ? '已触发的开仓条件正在按顺序执行' : market.riskAdmission.reason==='funding' ? '正在核对资金费结算前的仓位' : '有 '+market.riskAdmission.pending+' 笔标记采样等待结算' }}
      </text>
      <FundingPanel v-if="perp && !unsupported" :symbol="symbol" :owner="data.user.id" :dual="market?.referenceFeed?.source===dualSource" />
    </view>
    <template v-if="!unsupported">
      <button class="live-chart-toggle" @click="chartOpen = !chartOpen">
        <Icon name="candle" :size="16" />
        {{ chartOpen ? '收起 K 线' : '展开 K 线' }}
        <Icon name="down" :size="12" />
      </button>
      <ChartPanel
        v-if="chartOpen" ref="chartPanel" @zone-change="executionZone = $event"
        :symbol="symbol + 'USDT'"
        unit="USDT"
        :venue="perp ? 'perp' : 'spot'"
        :risk-mark="margin || perp"
        :prefer-venue-trades="!margin && !perp"
        :account="perp ? 'futures' : margin ? 'margin' : 'spot'"
        :owner="data.user.id"
        :working-orders="chartOrders"
        :account-revision="chartRevision"
        :cancelling="busy" :depth-disabled="!canUseBookPrice" :condition-side="chartConditionSide"
        @cancel-chart-order="cancel"
        @close-chart-position="fromRiskChart"
        @protect-remainder="configureExit($event)"
        @condition-price="useConditionPrice"
        @depth-price="fromDepth"
        @chart-price="fromChart"
      />
      <view class="live-terminal">
        <view class="panel pad">
          <view class="tabs">
            <button v-for="s in sides" :key="s" :class="['tab', { on: side === s }]" @click="direction(s)">
              {{ label(s) }}
            </button>
          </view>
          <view v-if="!perp || (market?.rules?.conditionalOpen && !closing)" class="tabs condition-modes">
            <button class="tab" :class="{on:!conditionMode}" @click="conditionMode=false">普通委托</button>
            <button class="tab" :class="{on:conditionMode}" @click="conditionMode=true">{{perp?'条件开仓':'止盈止损 / OCO'}}</button>
          </view>
          <view class="twap-link">
            <button class="text-btn small open-scaled" @click="livePage('scaled',{mode:perp?'futures':margin?'margin':'spot',symbol,source:side,...(closing?{section:'close',order:closing.id}:{})})">{{closing?'分批平仓':'分批委托'}} ›</button>
            <button class="text-btn small open-twap" @click="livePage('twap',{mode:perp?'futures':margin?'margin':'spot',symbol,source:side,...(closing?{section:'close',order:closing.id}:{})})">{{closing?'TWAP 分时平仓':'TWAP 分时委托'}} ›</button>
            <button v-if="!margin&&!perp" class="text-btn small open-grid" @click="livePage('grid',{symbol})">现货网格 ›</button>
            <button class="text-btn small show-twap" @click="livePage('twap',{section:'open'})">我的计划</button>
          </view>
          <SpotConditionTicket v-if="conditionMode && !perp" ref="conditionTicket" :owner="data.user.id" :side="side" :peg-enabled="market?.rules?.conditionalPegAllowed===true" :trailing-filter="market?.rules?.trailingDeltaFilter"
            :symbol="symbol" :wallet="margin?'margin':'spot'" :available="free(wallet,spend)" :last="market?.fills?.[0]" :fees="market?.rules?.feeSchedule" :market-loaded="!!market" :market-error="error" :frozen="!!data.user.frozen || marketHeld"
            :margin-account="creditAccount" :original="originalCondition" @new="originalCondition=null" @pick="pickConditionPrice" @changed="conditionChanged" />
          <template v-else>
          <PerpConditionFields v-if="algoOpen" ref="openCondition" :symbol="symbol" :side="side" :owner="data.user.id" :market="market" @pick="pickConditionPrice"/>
          <view v-if="margin" class="form-row margin-effects">
            <text class="label">逐仓借还方式</text>
            <view class="policy-choices"><button v-for="(name,key) in marginEffects" :key="key" :disabled="!!borrowingPaused && canBorrow(key)" :aria-pressed="effect===key"
              :class="['chip',{on:effect===key}]" @click="effect=key">{{ name }}</button></view>
            <view v-if="canBorrow(effect)" class="row-between small">
              <text>撤单退还未用借款</text><switch :checked="repayCancel" color="#287458" @change="repayCancel=$event.detail.value" />
            </view>
            <text v-if="canBorrow(effect)" class="form-tip block">可再借 {{ creditAccount?.assets?.[spend]?.maxBorrow ?? '—' }} {{ spend }}{{ creditAccount?.leverageLimit ? ' · 上限 '+creditAccount.leverageLimit.factor+'×' : '' }}</text>
            <text v-if="canRepay(effect)" class="form-tip block">成交所得优先偿还同币种本息。</text>
          </view>
          <view v-if="closing" class="summary-box section-gap">
            <text>只减仓 · 可平 {{ closeCapacity }} {{ symbol }}</text>
            <button class="text-btn" @click="resetClose">退出平仓</button>
          </view>
          <view class="form-row">
            <text class="label">委托类型</text>
            <view v-if="!perp && market?.rules?.quoteOrderQtyMarketAllowed" class="policy-choices">
              <button v-for="key in ['limit','market']" :key="key" :class="['chip',{on:type===key}]" :aria-pressed="type===key" @click="type=key">{{key==='limit'?'限价单':'市价单'}}</button>
            </view>
            <SelectBox v-else
              v-model="type"
              :options="['limit', 'market']"
              :names="{ limit: '限价单', market: '市价单（含保护价）' }"
            />
          </view>
          <view class="form-row">
            <text class="label">{{ type === 'market' ? '成交保护价' : '委托价格' }}</text>
            <PriceMatchPicker v-if="perp && type==='limit' && market?.rules?.priceMatchModes" v-model="priceMatch"/>
            <SpotPegPicker v-if="spotPegEnabled" v-model:mode="pegMode" v-model:rank="pegRank"/>
            <text v-if="algoOpen && type==='market'" class="form-tip">按触发时的标记价计算成交保护范围。</text>
            <view v-else-if="activePricing" class="bbo-indication">
              <text class="numeric">{{ bookIndication || (!pricingDepth.fresh.value ? '原始盘口待同步' : activePeg && Number(pegRank) > 100 ? '确认时读取所选档位' : '当前无对应档位') }}</text>
              <text class="tiny muted">{{algoOpen?'触发时按本站合约盘口取价':activePeg?'提交时按本站现货盘口取价':'提交时按本站合约盘口取价'}}</text>
            </view>
            <view v-else class="field">
              <input v-model="price" class="primary-order-price" aria-label="委托价格" type="digit" placeholder="价格" />
              <text class="field-unit">USDT</text>
            </view>
          </view>
          <text v-if="selectedOrigin && !algoOpen" class="form-tip block order-price-origin"
            >K 线取价 · {{ priceOriginLabel(selectedOrigin.origin, selectedOrigin.zone) }}</text
          >
          <view v-if="type === 'limit'" class="form-row order-policy">
            <text class="label">委托有效方式</text>
            <view class="policy-choices">
              <button
                v-for="key of availablePolicies"
                :key="key"
                :class="['chip', { on: policy === key, 'wide-policy':key==='GTD' && availablePolicies.length%2===1 }]"
                :aria-pressed="policy === key"
                @click="choosePolicy(key)"
              >
                {{ key === 'POST_ONLY' ? '只挂单' : key==='GTD' && availablePolicies.length%2===1 ? '指定时间到期 GTD' : key }}
              </button>
            </view>
            <text v-if="policy!=='GTD'" class="form-tip block">{{ orderPolicies[policy][1] }}</text>
            <text v-if="!perp && followTicket?.enabled" class="form-tip block">关闭附带条件后可选定时到期。</text>
          </view>
          <view v-if="type==='limit' && policy==='GTD'" class="form-row gtd-editor">
            <text class="label">到期时间 · 北京时间</text>
            <view class="policy-choices">
              <button v-for="(name,minutes) in deadlinePresets" :key="minutes" class="chip" @click="presetDeadline(Number(minutes))">{{ name }}</button>
            </view>
            <view class="gtd-date-fields">
              <DateField v-model="deadlineDay" label="到期日期" :min-day="deadlineToday" max-day="9999-12-31" />
              <DateField v-model="deadlineClock" label="到期时刻" mode="time" :seconds="true" />
            </view>
            <text class="form-tip block">须晚于服务器时间十分钟。{{perp?'到期撤回未成交余量。':'到期解冻剩余 '+spend+'，改单保留期限。'}}</text>
          </view>
          <PreventionChoice v-if="type==='market' || !['FOK','POST_ONLY'].includes(policy)" v-model="prevention" :venue="venue"/>
          <view class="form-row">
            <text class="label">{{ byQuote ? (side==='buy'?'买入金额':'卖出目标成交额') : '数量' }}</text>
            <view v-if="quoteEnabled" class="policy-choices amount-mode">
              <button v-for="option in ['base','quote']" :key="option" :class="['chip','amount-mode-'+option,{on:amountMode===option}]" :aria-pressed="amountMode===option" @click="amountMode=option">{{option==='base'?'按币数量':'按 USDT 金额'}}</button>
            </view>
            <view class="field">
              <input v-if="byQuote" v-model="quoteAmount" class="primary-order-amount" aria-label="USDT 委托金额" type="digit" placeholder="最低 5 USDT"/>
              <input v-else v-model="quantity" class="primary-order-quantity" aria-label="委托数量" type="digit" :placeholder="market?.rules?.quantityStep || quantityStep(venue,symbol)" />
              <text class="field-unit">{{ byQuote?'USDT':symbol }}</text>
            </view>
            <text v-if="byQuote && side==='sell'" class="tiny muted block">目标成交额为扣费前金额。确认时可核对最多卖出的币数量。</text>
          </view>
          <BalanceSizer v-if="market?.rules?.balanceSizing && !algoOpen"
            :percent="sizePercent" :quote="sizeQuote" :pending="sizePending" :error="sizeError"
            :closing="!!closing" :borrow="margin && canBorrow(effect)" :disabled="!sizeActive || busy || !!review"
            @choose="chooseSize"/>
          <EntryExitTicket :key="entryVersion" v-if="perp && !closing && !algoOpen && market?.rules?.entryExits" ref="entryTicket" :rule="market.rules.exitPriceProtection" :owner="data.user.id" :symbol="symbol" :side="side" @pick="pickConditionPrice" />
          <IcebergInput v-if="iceAllowed" v-model="iceDisplay" :symbol="symbol" :price="price" :quantity="quantity" :limit="market.rules.icebergParts"/>
          <SpotOrderFollowUp v-if="policy!=='GTD' && iceDisplay===null && !perp && type==='limit' && market?.rules?.orderLists" ref="followTicket" :proceeds-enabled="!margin && market.rules.opoAllowed===true && market.rules.opocoAllowed===true" :peg-enabled="market?.rules?.conditionalPegAllowed===true" :trailing-filter="market?.rules?.trailingDeltaFilter" :owner="data.user.id" :symbol="symbol" :side="side" :effect="margin?effect:''" @pick="pickConditionPrice" />
          <view v-if="perp && !closing" class="form-row">
            <text class="label">逐仓杠杆</text>
            <view class="tabs">
              <button
                v-for="v in [1, 2, 3, 5, 10]"
                :key="v"
                :class="['chip', { on: lev === v }]"
                @click="lev = v"
              >
                {{ v }}×
              </button>
            </view>
          </view>
          <view class="row-between small">
            <button v-if="!perp&&!margin" class="text-btn small order-basis" @click="livePage('spotBasis',{asset:symbol})">账户可用 · 现货成本 ›</button>
            <text v-else class="muted">账户可用</text>
            <text>{{ free(wallet, spend) }} {{ spend }}</text>
          </view>
          <view v-if="closing && !market?.rules?.balanceSizing" class="policy-choices close-fractions">
            <button v-for="percent in [25,50,75,100]" :key="percent" class="chip" :disabled="!closeFraction(closeCapacity,percent)" @click="quantity=closeFraction(closeCapacity,percent)">{{ percent }}%</button>
          </view>
          <text v-if="type === 'market'" class="form-tip block section-gap"
            >仅按保护价内的对手单成交，剩余数量自动撤回。</text
          >
          <text v-if="capacityNotice" class="small down block" role="alert">{{ capacityNotice }}</text>
          <button
            :class="['btn wide section-gap', side === 'buy' ? 'buy' : 'sell']"
            :disabled="(perp && !!cooling && !closing) || busy || sizePending || (sizePercent > 0 && !sizeQuote?.usable) || marketHeld || data.user.frozen === 1 || (closing && closeCapacity === '0')"
            @click="preview"
          >
            <template v-if="perp&&cooling&&!closing">冷静期内暂停开仓</template><template v-else>{{ algoOpen ? (side==='buy'?'条件开多':'条件开空') : closing ? '平仓' : label(side) }} {{ symbol }}</template>
          </button>
          </template>
        </view>
        <TradingBook follow-ticket :base="symbol" :venue="venue" :last="market?.fills?.[0]?.price"
          :can-fill="canUseBookPrice" @price="fromLadder" />
      </view>
      <view v-if="conditionMode && !perp" class="panel pad">
        <SpotConditionHistory :owner="data.user.id" :symbol="symbol" :wallet="margin?'margin':'spot'" editable :revision="conditionRevision" @edit="editCondition" @changed="conditionChanged" />
      </view>
      <view v-if="algoOpen && !lastOrder?.conditional" class="panel pad"><PerpConditionHistory :owner="data.user.id" :symbol="symbol" :revision="conditionRevision"/></view>
      <button v-if="!perp" class="text-btn list-history-link" @click="listHistory=true">成交后止盈止损记录</button>
      <Sheet v-if="listHistory && !perp" title="成交后止盈止损" @close="listHistory=false"><SpotOrderLists editable @edit="listHistory=false;editCondition($event)" :owner="data.user.id" :symbol="symbol" :wallet="margin?'margin':'spot'" @changed="conditionChanged" /></Sheet>
      <view v-if="lastOrder && lastOrder.owner === data.user.id" class="panel pad order-feedback">
        <view class="section-head"
          ><text class="h3">委托回报</text
          ><button class="text-btn" @click="lastOrder = null">收起</button></view
        >
        <PerpConditionHistory v-if="lastOrder.conditional" :owner="data.user.id" :id="lastOrder.id" :revision="conditionRevision"/>
        <OrderFills v-else :key="lastOrder.id" :order-id="lastOrder.id" :zone="lastOrder.zone" />
      </view>
      <view v-if="perp" class="panel pad">
        <view class="section-head"><text class="h3">当前仓位</text><view class="actions">
          <button class="text-btn reversal-log" @click="livePage('reverse')">反手记录</button>
          <button class="text-btn" @click="batchScreen='history'">平仓记录</button>
          <button class="chip" @click="batchScreen='quote'">市价全平</button>
        </view></view>
        <view class="position-tools">
          <button class="open-exposure" @click="livePage('exposure',{symbol})">
            <text class="strong">风险总览 ›</text>
            <text class="tiny muted">多空敞口与价格试算</text>
          </button>
          <button class="open-reduce" @click="livePage('reduce',{symbol})">
            <text class="strong">同向减仓 ›</text>
            <text class="tiny muted">按比例或数量平仓</text>
          </button>
          <button class="open-leverage-batch" @click="livePage('leverageBatch',{symbol})">
            <text class="strong">批量调杠杆 ›</text>
            <text class="tiny muted">同一交易对</text>
          </button>
          <button class="open-pnl-target" @click="livePage('pnlTarget')">
            <text class="strong">盈亏全平 ›</text>
            <text class="tiny" :class="lotPage?.pnlTarget?'up':'muted'">{{ lotPage?.pnlTarget ? '已有计划 · 查看条件' : '按总盈亏止盈止损' }}</text>
          </button>
        </view>
        <view v-for="r in lots" :key="r.id" class="list-row lot-card">
          <view class="lot-facts">
            <view class="row gap8">
              <text class="strong">{{ r.symbol }} · {{ r.buyer === data.user.id ? '多仓' : '空仓' }}</text>
              <button class="text-btn lot-guard" :class="{down:r.guardMode==='exhausted'}" :aria-label="'合约保护 '+guardAction(r.guardMode)" @click="livePage('guard',{order:r.id})">{{guardAction(r.guardMode)}} ›</button>
              <button v-if="r.leverage" class="chip edit-leverage" :aria-label="'调整持仓杠杆 '+r.leverage+' 倍'" @click="leverageLot=r.id">{{r.leverage}}× <Icon name="down" :size="11"/></button>
            </view>
            <text class="small muted block">数量 {{ r.quantity }} · 开仓 {{ r.entry }}</text>
            <view class="lot-collateral tiny muted">
              <text>逐仓保证金 {{ r.buyer === data.user.id ? r.long_margin : r.short_margin }} USDT</text>
              <text v-if="r.guardRisk" class="lot-ratio" :class="{down:r.guardRisk.level!=='normal'}">保证金率 {{r.guardRisk.ratioPercent===null?'权益耗尽':r.guardRisk.ratioPercent+'%'}}</text>
            </view>
            <view class="row-between lot-pnl">
              <text class="tiny muted">未实现盈亏 {{ r.unrealized == null ? '待更新' : r.unrealized + ' USDT' }}</text>
              <button class="text-btn small calc-lot" :disabled="busy||!!review||available(r)==='0'" @click="showCalculator(r)">持仓试算 ›</button>
            </view>
          </view>
          <view class="lot-actions"><button class="chip" @click="marginLot = r.id">调整保证金</button>
          <button class="chip" :disabled="!!data.user.frozen" @click="configureExit(r)">止盈止损</button>
          <button class="chip lot-ladder" @click="livePage('exitLadder',{order:r.id,symbol:r.symbol})">分档止盈止损</button>
          <button class="chip lot-trailing" :disabled="!!data.user.frozen" @click="configureExit(r,'trailing')">跟踪止损</button>
          <button class="chip lot-scaled" :disabled="available(r)==='0'||!!data.user.frozen" @click="livePage('scaled',{mode:'futures',section:'close',order:r.id,symbol,source:r.buyer===data.user.id?'sell':'buy'})">分批平仓</button>
          <button class="chip lot-twap" :disabled="available(r)==='0'||!!data.user.frozen" @click="livePage('twap',{mode:'futures',section:'close',order:r.id,symbol,source:r.buyer===data.user.id?'sell':'buy'})">分时减仓</button>
          <button class="chip lot-reverse" :disabled="!!data.user.frozen || !!cooling" @click="livePage('reverse',{order:r.id,section:'new'})">反手</button>
          <button class="chip" :disabled="available(r) === '0' || !!data.user.frozen" @click="closeLot(r)">
            平仓
          </button></view>
        </view>
        <text v-if="lotError" class="small down" role="alert">{{ lotError }}</text>
        <button v-if="lotError" class="chip" :disabled="lotBusy" @click="readLots">重试持仓</button>
        <Empty v-if="!lots.length && !lotBusy && !lotError" title="暂无持仓" icon="futures" />
        <view v-if="lotTrail.length || lotNext" class="row-between lot-pages">
          <button class="chip" :disabled="lotBusy || !lotTrail.length" @click="previousLots">上一页持仓</button>
          <text class="small muted">第 {{ lotTrail.length + 1 }} 页</text>
          <button class="chip" :disabled="lotBusy || !lotNext" @click="nextLots">下一页持仓</button>
        </view>
      </view>
      <Sheet v-if="perp && batchScreen" title="市价全部平仓" @close="batchScreen=''">
        <PositionCloseAll :owner="data.user.id" :initial="batchScreen" @changed="readLots();refresh(false)" @protect="batchScreen='';configureExit($event)" />
      </Sheet>
      <Sheet v-if="perp && marginLot" title="调整逐仓保证金" @close="marginLot = ''">
        <PositionMargin :key="marginLot" :contract="marginLot" :owner="data.user.id" @changed="refresh(false)" />
      </Sheet>
      <Sheet v-if="perp && leverageLot" title="调整持仓杠杆" @close="leverageLot=''">
        <PositionLeverage :key="leverageLot+data.user.id" :contract="leverageLot" :owner="data.user.id" @changed="readLots();refresh(false)"/>
      </Sheet>
      <view class="panel pad">
        <view class="section-head">
          <text class="h3">当前委托</text>
          <button class="text-btn bulk-cancel-entry" @click="livePage('cancelOrders',{mode:perp?'futures':margin?'margin:'+symbol:'spot',symbol})">批量撤单</button>
          <button class="text-btn" @click="livePage('orders',{mode:wallet,symbol})">历史记录</button>
        </view>
        <view class="disconnect-link" v-if="openOrders.length || heartbeat?.owner===data.user.id">
          <text class="small muted">{{heartbeat?.owner===data.user.id && heartbeat.state==='online'?'当前设备正在续期':'可按挂单设置超时自动撤单'}}</text>
          <button class="text-btn small dg-link" @click="livePage('disconnect',{mode:perp?'futures':margin?'margin:'+symbol:'spot',symbol})">断线保护 ›</button>
        </view>
        <view v-for="r in openOrders" :key="r.id" class="list-row working-order">
          <view>
            <text class="strong">{{ r.symbol }} · {{ r.side === 'buy' ? '买入' : '卖出' }}</text>
            <text class="small muted block">剩余 {{ r.remaining }} · 价格 {{ r.price }}</text>
            <text v-if="r.iceberg_qty" class="tiny muted block">冰山 · 展示 {{r.book_left}} / {{r.iceberg_qty}}</text>
            <text v-if="r.good_till_ms" class="tiny muted block">GTD 至 {{ deadlineLabel(r.good_till_ms) }}</text>
          </view>
          <view class="working-actions">
            <button v-if="r.iceberg_qty" class="chip ice-record" @click="livePage('orders',{section:'orders',order:r.id})">冰山明细 ›</button>
            <button v-else-if="r.scaled_id" class="chip scaled-link" @click="livePage('scaled',{order:r.scaled_id})">分批 {{r.scaled_level}} ›</button>
            <button v-else-if="r.grid_id" class="chip grid-link" @click="livePage('grid',{order:r.grid_id})">网格 {{r.grid_cell}} ›</button>
            <button v-else-if="r.order_list_id" class="chip" @click="livePage('orders', { section: 'orderLists', order: r.id })">组合委托</button>
            <button v-else
              class="chip amend-order"
              :disabled="busy || !!data.user.frozen"
              @click="amendRow = { ...r }"
            >
              {{ r.condition_id ? '条件减量' : '改单' }}
            </button>
            <button class="chip" :class="{'cancel-grid-leg':r.grid_id}" :disabled="busy" @click="cancel(r)">{{r.grid_id?'撤此格':'撤单'}}</button>
          </view>
        </view>
        <Empty v-if="!openOrders.length" title="暂无当前委托" />
      </view>
      <AccountExecutions v-if="data.accountStream" :feed="data.accountStream" :wallet="wallet" :symbol="symbol" :zone="executionZone" />
      <Sheet v-if="amendRow && data.user.id === amendRow.uid" :title="amendRow.condition_id?'条件委托减量':'修改限价委托'" @close="amendRow = null">
        <ConditionReduction v-if="amendRow.condition_id" :id="amendRow.condition_id" :owner="data.user.id" :frozen="!!data.user.frozen"/>
        <OrderAmend
          v-else
          :key="amendRow.id"
          :original="amendRow"
          :current="openOrders.find((r) => r.id === amendRow.id)"
        />
      </Sheet>
      <view v-if="review && hiddenReview" class="panel pad">
        <text>上笔委托回报待核对</text><button class="chip" @click="hiddenReview = false">继续核对</button>
      </view>
      <Sheet v-if="review && !hiddenReview" title="确认交易委托" @close="dismissReview">
        <view class="list-row">
          <text>交易对</text>
          <text>{{ review.body.symbol }} / USDT · {{ walletName(wallet) }}</text>
        </view>
        <view class="list-row">
          <text>方向</text>
          <text
            >{{ review.body.intent === 'close' ? '只减仓 · ' : ''
            }}{{ review.body.side === 'buy' ? '买入' : '卖出' }}</text
          >
        </view>
        <view class="list-row">
          <text>{{ review.body.quoteOrderQty ? '委托金额 / 保护价' : review.body.kind==='perp_conditional' ? '数量 / 触发后委托' : review.pricing ? '数量 / 参考限价' : review.body.type === 'market' ? '数量 / 保护价' : '数量 / 限价' }}</text>
          <text>{{ review.body.quoteOrderQty ? review.body.quoteOrderQty+' USDT' : review.body.quantity }} / {{ pricingPrice(review.pricing) || review.body.price || (review.body.priceMatch?priceMatchLabel(review.body.priceMatch):'保护市价') }}</text>
        </view>
        <view v-if="review.exposure" class="summary-box opening-exposure">
          <view class="row-between"><text class="strong">逐仓 · {{review.body.side==='buy'?'开多':'开空'}} {{review.body.leverage}}×</text><text>名义金额 {{review.exposure.notional}} USDT</text></view>
          <view class="row-between"><text>初始保证金</text><text>{{review.exposure.initial}} USDT</text></view>
          <view class="row-between"><text>{{review.condition?'触发时预计占用':'预计占用'}} · 含手续费预留</text><text class="strong">{{review.exposure.total}} USDT</text></view>
          <text v-if="review.condition||review.pricing||review.body.type==='market'" class="tiny muted block">按本次参考价试算，实际占用随委托价格和成交变化。</text>
        </view>
        <QuoteMarketInfo v-if="review.quote" :item="review.quote" :symbol="review.body.symbol" :side="review.body.side" :zone="review.zone" preview />
        <view v-if="review.ice" class="summary-box iceberg-confirm">
          <view class="row-between"><text class="strong">冰山委托</text><text>{{review.ice.parts}} 段</text></view>
          <view class="row-between"><text>单次展示</text><text>{{review.ice.icebergQty}} {{review.body.symbol}}</text></view>
          <view class="row-between"><text>初始隐藏</text><text>{{review.ice.hidden}} {{review.body.symbol}}</text></view>
          <view class="row-between"><text>末段数量</text><text>{{review.ice.tail}} {{review.body.symbol}}</text></view>
          <view class="row-between"><text>整笔冻结</text><text>{{review.body.side==='buy'?review.ice.cash+' USDT':review.body.quantity+' '+review.body.symbol}}</text></view>
          <text class="small muted block">每段成交后，下一段重新排队。限价可立即成交时，多段可能连续成交。撤单会撤回全部剩余数量。</text>
        </view>
        <view v-if="review.pricing" class="bbo-confirm"><text class="strong">{{ review.body.pegPriceType ? spotPegLabel(review.body) : priceMatchLabel(review.body.priceMatch) }}</text>
          <text class="small block">参考盘口 #{{ review.pricing.bookRevision }}。提交时重新取价，余量沿用实际委托限价。</text>
        </view>
        <view v-if="review.balanceSize" class="summary-box size-confirm">
          <text class="strong">{{ review.body.intent==='close'?'可平仓位比例':'资金比例' }} · {{ review.balanceSize.percent }}%</text>
          <view class="list-row"><text>{{ review.body.intent==='close'?'试算时可平':'钱包可用' }}</text><text>{{ review.balanceSize.available }} {{ review.balanceSize.asset }}</text></view>
          <view v-if="review.margin && canBorrow(review.body.sideEffectType)" class="list-row"><text>钱包可借</text><text>{{ review.balanceSize.borrowable }} {{ review.balanceSize.asset }}</text></view>
          <view class="list-row"><text>{{ review.body.intent==='close'?'最多平仓':'占用上限' }}</text><text>{{ review.balanceSize.limit }} {{ review.balanceSize.asset }}</text></view>
          <view v-if="review.balanceSize.used !== review.balanceSize.limit" class="list-row"><text>{{ review.body.intent==='close'?'按手数可平':'预计占用' }}</text><text>{{ review.balanceSize.used }} {{ review.balanceSize.asset }}</text></view>
        </view>
        <view v-if="review.capacity" class="summary-box capacity-confirm">
          <text class="strong small block">{{ review.capacity.exempt?'即时只减仓平仓':'本次占用的委托名额' }}</text>
          <text v-if="review.capacity.exempt" class="small muted block">平仓按当前可平数量核验。</text>
          <template v-else>
            <view v-for="(name,k) in quotaLabels" :key="k">
              <text v-if="review.capacity.add[k]" class="small block">{{name}} {{review.capacity.add[k]}} 个 · 确认前可用 {{review.capacity.page.available[k]}} 个</text>
            </view>
          </template>
        </view>
        <view class="list-row"
          ><text>执行方式</text
          ><text>{{
            review.body.type === 'market' ? '保护市价' : orderPolicies[review.policy][0]
          }}</text></view
        >
        <view v-if="review.condition" class="summary-box conditional-review">
          <text class="strong block">{{sourceName(review.body.workingType)}}{{directionText(review.body.direction)}} {{review.body.triggerPrice}} USDT</text>
          <text class="small block">{{review.body.priceProtect?'价差保护 '+review.condition.bps/100+'%':'价差保护关闭'}} · {{review.body.leverage}}× 逐仓</text>
          <text class="small block">登记时不占保证金。触发后检查余额和盘口，实际成交请查看子单回报。</text>
        </view>
        <view v-if="review.body.entryExit" class="summary-box entry-review">
          <text class="strong block">开仓止盈止损 · {{review.body.entryExit.workingType==='mark'?'本站标记价':'本站合约成交价'}}</text>
          <text v-if="review.body.entryExit.priceProtect" class="small block">价差保护上限 {{ review.exitProtectionBps / 100 }}% · 规则版本 {{review.body.entryExit.ruleRevision}}</text>
          <text v-if="review.body.entryExit.takeProfit" class="small block">止盈触发价 {{review.body.entryExit.takeProfit}} USDT</text>
          <text v-if="review.body.entryExit.stopLoss" class="small block">止损触发价 {{review.body.entryExit.stopLoss}} USDT</text>
          <text class="small block">首笔成交即生效，最多平 {{review.body.quantity}} {{review.body.symbol}} 同向持仓，包含已有仓位。任一侧实际成交后另一侧结束。</text>
        </view>
        <view v-if="review.body.followUp" class="summary-box follow-review">
          <text class="strong block">主单全成后{{ review.body.side==='buy'?'卖出':'买回' }}</text>
          <text class="small block">后续数量 · {{ review.body.followUp.sizing==='proceeds'?'逐笔锁定买入所得，主单全成后卖出':review.body.followUp.sizing==='net'?'按扣费后实际净得':review.body.followUp.quantity+' '+review.body.symbol }}</text>
          <text v-if="review.body.followUp.sideEffectType" class="small block">后续{{ marginEffects[review.body.followUp.sideEffectType] }}{{review.body.followUp.maxBorrow!=null?' · 借款上限 '+review.body.followUp.maxBorrow+' '+(review.body.side==='buy'?review.body.symbol:'USDT'):''}}</text>
          <text v-for="k in ['takeProfit','stopLoss'].filter(k=>review.body.followUp[k])" :key="k" class="small block">{{ describeFollow(k,review.body.followUp[k]) }}</text>
        </view>
        <view v-if="review.fees" class="fee-preview">
          <view class="list-row"><text>成交手续费</text><text>{{ feeRatesText(review.fees.rates) }}</text></view>
          <text v-if="!review.body.quoteOrderQty && review.body.intent!=='close'" class="small muted block">按本次参考价格试算，挂单 {{ review.fees.maker }} / 吃单 {{ review.fees.taker }} {{ review.fees.asset }}</text>
          <XlanFeeHint :review="review" />
          <text v-if="data.bnbFeePreference?.enabled && review.body.venue==='spot'" class="small muted block">已开启 BNB 抵扣。试算按所得币显示，成交后按实际可用 BNB 结算。</text>
          <text v-if="data.bnbFeePreference?.futures?.enabled && review.body.venue==='perp'" class="small muted block">已开启合约 BNB 九折抵扣。试算按 USDT 原费率预留，成交时核对合约钱包的可用 BNB。</text>
          <VipFeeHint :review="review" />
          <text v-if="review.fees.reserve!=='0'" class="small block">{{review.condition?'触发开仓时预计预留':'开仓另预留'}} {{ review.fees.reserve }} USDT 手续费</text>
        </view>
        <view v-if="review.body.goodTillDate" class="list-row gtd-confirm"><text>自动撤单时间</text><text>{{ deadlineLabel(review.body.goodTillDate) }}</text></view>
        <view v-if="review.body.selfTradePreventionMode" class="list-row stp-confirm"><text>自成交保护</text><text>{{ preventionNames[review.body.selfTradePreventionMode] }}</text></view>
        <view v-if="review.body.intent === 'close'" class="margin-review">
          <template v-if="closeQuote">
            <CloseDepth v-if="closeQuote.depth" :depth="closeQuote.depth" :symbol="closeQuote.symbol" @refresh="loadCloseQuote(review)" />
            <template v-if="closeQuote.priceBand?.mark">
              <view class="list-row"><text>当前可委托价格</text><text>{{ closeQuote.priceBand.low }}–{{ closeQuote.priceBand.high }} USDT</text></view>
              <text class="tiny muted block">本站标记价 {{ closeQuote.priceBand.mark }} USDT · {{ when(closeQuote.priceBand.atMs / 1000) }}</text>
            </template>
            <view v-if="closeQuote.priceBand?.allowed === false">
              <text class="warning-text small">{{ closeQuote.priceBand.reason }}</text>
              <button class="text-btn" @click="loadCloseQuote(review)">重新试算</button>
            </view>
            <text class="tiny muted block">按委托价 {{ closeQuote.price }} USDT 全部成交时，释放保证金 {{ closeQuote.margin }} USDT，扣费前返还 {{ closeQuote.return }} USDT。</text>
          </template>
          <template v-else>
            <text class="small muted">{{ quoteError || '正在读取平仓试算…' }}</text>
            <button v-if="quoteError" class="text-btn" @click="loadCloseQuote(review)">重新试算</button>
          </template>
        </view>
        <view v-if="review.margin" class="margin-review">
          <view class="list-row"><text>逐仓借还</text><text>{{ marginEffects[review.body.sideEffectType || 'NO_SIDE_EFFECT'] }}</text></view>
          <view v-if="canBorrow(review.body.sideEffectType)" class="list-row"><text>本次最多借入</text><text>{{ review.margin.borrow }} {{ review.margin.spend }}</text></view>
          <view v-if="review.loan" class="small block review-leverage">
            <view class="row-between"><text>借款后杠杆 / 上限</text><text class="numeric">{{review.loan.multiple}}× / {{review.loan.factor}}×</text></view>
            <text class="tiny muted block">预计新增 24 小时利息 {{review.loan.interest}} {{review.loan.coin}}，按委托借入金额估算，不含成交影响。</text>
          </view>
          <text v-if="canBorrow(review.body.sideEffectType)" class="small muted block">{{ review.body.autoRepayAtCancel ? '撤单及到期时退还本单未用借款。' : '撤单及到期后保留借款，继续计息。' }}</text>
          <text v-if="review.margin.repay" class="small muted block">成交到账的 {{ review.margin.receive }} 将优先还息还本。</text>
        </view>
        <text v-if="review.body.chartPrice" class="small muted block order-price-origin">{{
          priceOriginLabel(review.body.chartPrice, review.zone)
        }}</text>
        <text v-if="submitError" class="warning-text block">{{ submitError }}</text>
        <button v-if="sizeChanged" class="chip resize-order" :disabled="busy" @click="resizeOrder">按当前额度重算</button>
        <button v-if="capacityChanged && !uncertain" class="chip" :disabled="busy" @click="preview">按最新名额重新核对</button>
        <view v-if="uncertain" class="order-uncertain">
          <button class="chip lookup-submission" :disabled="busy" @click="lookup(false)">核对提交回报</button>
          <button v-if="unseen" class="chip retry-submission" :disabled="busy || retrySeconds > 0" @click="submit">
            {{ retrySeconds ? retrySeconds + ' 秒后可重试' : '按原操作编号重试' }}
          </button>
          <button v-if="unseen" class="chip" :disabled="busy" @click="lookup(true)">结束原请求并返回编辑</button>
        </view>
        <view v-if="perp" class="form-tip section-gap">
          逐仓按合约标记价估值，任一方权益触及维持保证金线时进入风控结算。
        </view>
        <button
          v-if="!uncertain && !capacityChanged && !sizeChanged"
          class="btn primary wide section-gap"
          :disabled="busy || marketHeld || !!data.user.frozen || (closing && (!canReduce() || !closeQuote || closeQuote.priceBand?.allowed === false))"
          @click="submit"
        >
          确认提交
        </button>
      </Sheet>
    </template>
  </view>
</template>
<script setup>
import IcebergInput from './IcebergInput.vue'
import {addIceberg,icebergPlan} from '../../utils/iceberg.js'
import {useCooling} from '../../services/cooling.js'
import {beijing} from '../../utils/tradeCooling.js'
import VipFeeHint from './VipFeeHint.vue'
import {heartbeat} from '../../services/disconnect.js'
import XlanFeeHint from './XlanFeeHint.vue'
import { ref, shallowRef, computed, watch, onMounted, onBeforeUnmount, nextTick } from 'vue'
import Decimal from 'decimal.js'
import EntryExitTicket from './EntryExitTicket.vue'
import PerpConditionFields from './PerpConditionFields.vue'
import PerpConditionHistory from './PerpConditionHistory.vue'
import {sourceName,directionText} from '../../utils/perpConditions.js'
import SpotOrderFollowUp from './SpotOrderFollowUp.vue'
import TradeRequestRecovery from './TradeRequestRecovery.vue'
import AccountExecutions from './AccountExecutions.vue'
import {matchesTradingAck} from '../../utils/tradingRequests.js'
import SpotOrderLists from './SpotOrderLists.vue'
import {describe as describeFollow} from '../../utils/spotConditions.js'
import SpotConditionTicket from './SpotConditionTicket.vue'
import QuoteMarketInfo from './QuoteMarketInfo.vue'
import {readQuotePreview,quotePreviewBody} from '../../utils/quoteMarket.js'
import {feeEstimate,feeRatesText} from '../../utils/tradeFees.js'
import SpotConditionHistory from './SpotConditionHistory.vue'
import TradeRules from './TradeRules.vue'
import {quotaLabels,quotaPath,readQuotaPage,authorizeSlots,immediateClose} from '../../utils/orderLimits.js'
import {validClearing,clearingStages} from '../../utils/liquidations.js'
import FundingPanel from './FundingPanel.vue'
import PositionMargin from './PositionMargin.vue'
import {openExposure} from '../../utils/perpCalculator.js'
import PerpCalculator from './PerpCalculator.vue'
import DualPrice from './DualPrice.vue'
import {referenceWindow,retiredReference} from '../../utils/referenceWindow.js'
import {dualSource} from '../../../shared/security/dual-reference.js'
import PositionLeverage from './PositionLeverage.vue'
import CloseDepth from './CloseDepth.vue'
import { validCloseDepth } from '../../utils/closeSettlement.js'
import PositionCloseAll from './PositionCloseAll.vue'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import {closeFraction} from '../../utils/positionExits.js'
import Coin from '../Coin.vue'
import OrderAmend from '../chart/OrderAmend.vue'
import ConditionReduction from './ConditionReduction.vue'
import OrderFills from '../chart/OrderFills.vue'
import SpotPegPicker from '../chart/SpotPegPicker.vue'
import {hasTrail} from '../../utils/spotTrailing.js'
import {hasPegLeg,spotPegTerms, spotPegSide, spotPegLabel, pegPolicyAllowed, previewSpotPeg, pricingPrice} from '../../utils/spotPeg.js'
import PriceMatchPicker from '../chart/PriceMatchPicker.vue'
import { priceMatchLabel, priceMatchSide, priceMatchTerms, previewPricing } from '../../utils/priceMatch.js'
import DateField from '../chart/DateField.vue'
import { chartDate, dateInput, chartPreferenceKey, preferredChartZone } from '../../utils/chart.js'
import ChartPanel from '../ChartPanel.vue'
import TradingBook from './TradingBook.vue'
import BalanceSizer from './BalanceSizer.vue'
import { useBalanceSize } from '../../services/balanceSize.js'
import { withBalanceLimit } from '../../utils/balanceSize.js'
import { useMarketDepth } from '../../services/marketDepth.js'
import Icon from '../Icon.vue'
import Sheet from '../Sheet.vue'
import Empty from '../Empty.vue'
import SelectBox from './SelectBox.vue'
import {
  request,
  command,
  refresh,
  free,
  runBusy,
  livePage,
  venueSymbols,
  originalTradingRequest,
  reconcileTrading,
  walletName,
  when,
  token,
  takeChartDraft
} from '../../services/platform.js'
import PreventionChoice from './PreventionChoice.vue'
import {defaultPrevention,preventionNames} from '../../utils/selfTrade.js'
import { quantityStep, isolatedAccount } from '../../utils/venueMarkets.js'
import { loanEffect } from '../../utils/marginLimits.js'
import { marginEffects, canBorrow, canRepay, marginEstimate } from '../../utils/marginCredit.js'
import { makeOrderTicket, orderPolicies, priceOriginLabel, validOrigin, deadlineLabel, normalizeDeadline } from '../../utils/orderTicket.js'
import { toast } from '../../utils/format.js'
const entryTicket=ref(null),followTicket=ref(null),listHistory=ref(false)
const chartOpen = ref(false), chartPanel=ref(null)
const conditionMode=ref(false), conditionTicket=ref(null), originalCondition=shallowRef(null), conditionRevision=ref(0)
function conditionChanged(){originalCondition.value=null;conditionRevision.value++;refresh(false);load()}
function editCondition(row){
  if(row.owner!==p.data.user.id || row.wallet!==wallet.value || row.symbol!==symbol.value || marketHeld.value || p.data.user.frozen)return
  side.value=row.side;originalCondition.value=row;conditionMode.value=true
  nextTick(()=>uni.pageScrollTo({selector:'.live-terminal',duration:160}))
}
const openCondition=ref(null)
const algoOpen=computed(()=>p.perp && conditionMode.value && !closing.value && !!market.value?.rules?.conditionalOpen)
const activeConditionTicket=computed(()=>algoOpen.value?openCondition.value:conditionMode.value?conditionTicket.value:p.perp?entryTicket.value:followTicket.value)
const chartConditionSide=computed(()=>conditionMode.value?side.value:activeConditionTicket.value?.enabled?(side.value==='buy'?'sell':'buy'):'')
let pickTarget
async function pickConditionPrice(field){
  pickTarget={editor:activeConditionTicket.value,session:token.value,symbol:symbol.value}
  chartOpen.value=true
  await nextTick()
  chartPanel.value?.pickConditionPrice(field)
  uni.pageScrollTo({selector:'.chart-panel',duration:160})
}
function useConditionPrice(pick){
  const target=pickTarget;pickTarget=null
  const editor=activeConditionTicket.value
  if(!target || target.editor!==editor || target.session!==token.value || target.symbol!==symbol.value || pick.owner!==p.data.user.id || pick.side!==chartConditionSide.value || p.data.user.frozen)return
  if(pick.price)editor?.applyPrice(pick.key,pick.field,pick.price,pick.source)
  nextTick(()=>uni.pageScrollTo({selector:'.live-terminal',duration:160}))
}
const emit=defineEmits(['choose-market','market-change'])
const p = defineProps({
  data: Object,
  perp: Boolean,
  margin: Boolean,
  initialSymbol: String,
  initialDraft: String,
  initialSide: String
})
const calculator=shallowRef(null), entryVersion=ref(0)
const marketPicker=ref(false)
const effect=ref('NO_SIDE_EFFECT'), repayCancel=ref(true)
const borrowingPaused=computed(()=>p.margin&&p.data?.cooling?.margin)
watch(borrowingPaused,active=>{if(active&&canBorrow(effect.value)) effect.value='NO_SIDE_EFFECT'})
const amendRow = ref(null), marginLot=ref(''),leverageLot=ref('')
const batchScreen=ref('')
const closeQuote = shallowRef(null), quoteError = ref('')
watch(
  () => p.data.user.id,
  () => {
    amendRow.value = null
    batchScreen.value = ''
    effect.value = 'NO_SIDE_EFFECT'
    repayCancel.value = true
  }
)
const symbols = venueSymbols[p.perp ? 'perp' : p.margin ? 'margin' : 'spot'],
  requested = (p.initialSymbol || '').replace(/USDT$/, '')
const unsupported = ref(!!requested && !symbols.includes(requested)),
  symbol = ref(symbols.includes(requested) ? requested : symbols[0]),
  side = ref(p.initialSide === 'sell' ? 'sell' : 'buy'),
  type = ref('limit'),
  lev = ref(3),
  price = ref(''),
  priceMatch = ref(''),
  pegMode=ref(''), pegRank=ref('1'),
  quantity = ref(''),
  quoteAmount = ref(''),
  amountMode = ref('base'),
  policy = ref('GTC'),
  deadlineDay = ref(''),
  deadlineClock = ref(''),
  prevention=ref(defaultPrevention),
  review = shallowRef(null),
  picked = shallowRef(null),
  lastOrder = shallowRef(null),
  uncertain = ref(''),
  retrySeconds = ref(0),
  unseen = ref(false),
  submitError = ref(''),
  capacityNotice = ref(''),
  capacityChanged = ref(false),
  hiddenReview = ref(false),
  busy = ref(false),
  market = ref(null),
  error = ref(''),
  closing = ref(null),
  sides = ['buy', 'sell']
const venue = p.perp ? 'perp' : 'spot',
  wallet = computed(()=>p.perp ? 'futures' : p.margin ? 'margin:'+symbol.value : 'spot'),
  creditAccount=computed(()=>p.margin?isolatedAccount(p.data,symbol.value):null)
const iceDisplay=ref(null)
watch([token,()=>p.data.user.id,symbol,side,type,policy,pegMode],()=>{iceDisplay.value=null},{flush:'sync'})
const quoteEnabled = computed(()=>venue==='spot' && type.value==='market' && market.value?.rules?.quoteOrderQtyMarketAllowed===true)
const byQuote = computed(()=>quoteEnabled.value && amountMode.value==='quote')
let quoteInputRevision=0
watch([token,()=>p.data.user.id,symbol,side,type],()=>{amountMode.value='base';quoteAmount.value=''}, {flush:'sync'})
watch([token,()=>p.data.user.id,()=>p.data.user.frozen,symbol,side,type,wallet,price,byQuote,quoteAmount,quantity,iceDisplay,policy,lev,closing,conditionMode,pegMode,pegRank,priceMatch,prevention,effect,repayCancel],()=>{
  quoteInputRevision++; capacityNotice.value=''
},{flush:'sync'})
watch([token,()=>p.data.user.id,symbol,side,type,policy,quantity],()=>{capacityNotice.value=''}, {flush:'sync'})
let timer,
  version = 0,
  marketReads = 0,
  suggested = false,
  mounted = true
const spend = computed(() => (p.perp || side.value === 'buy' ? 'USDT' : symbol.value))
const marketHeld=computed(()=>!p.perp && p.data.networkHolds?.[symbol.value==='BNB'?'BSC':symbol.value]!=null)
const spotPegEnabled=computed(()=>venue==='spot' && type.value==='limit' && market.value?.rules?.pegInstructionsAllowed===true)
const activePeg=computed(()=>spotPegEnabled.value?pegMode.value:'')
const iceAllowed=computed(()=>!p.perp && type.value==='limit' && ['GTC','GTD','POST_ONLY'].includes(policy.value) &&
  market.value?.rules?.icebergAllowed===true && !activePeg.value && !followTicket.value?.enabled)
const activePricing = computed(()=>p.perp && type.value==='limit' ? priceMatch.value : activePeg.value)
watch(pegMode,mode=>{if(mode && !pegPolicyAllowed(mode,policy.value))policy.value='GTC'},{flush:'sync'})
const pricingDepth = useMarketDepth(() => 'venue-' + venue, () => symbol.value + 'USDT', () => 'raw',
  () => !!activePricing.value && !unsupported.value && (p.perp || !conditionMode.value))
const bookIndication = computed(() => {
  if (!pricingDepth.fresh.value) return null
  const mode = activePricing.value
  const bookSide = activePeg.value ? spotPegSide(mode, side.value) : priceMatchSide(mode, side.value)
  const rank = activePeg.value ? Number(pegRank.value) : priceMatchTerms(mode)?.level
  return pricingDepth.book.value?.[bookSide === 'buy' ? 'bids' : 'asks']?.[rank - 1]?.price
})
const openOrders = computed(() => p.data.orders.filter((o) => o.wallet === wallet.value && o.state === 'open'))
const pageVisible = useChartVisibility()
const showReference=ref(false)
const quoteTime=t=>Number.isSafeInteger(t)?chartDate(t,'Asia/Shanghai','YYYY-MM-DD HH:mm:ss'):'—'
const referenceSourceName=computed(()=>({
  'spot-ticker':'现货行情',
  'bitget-mexc-usdt-v1':'Bitget / MEXC 等权',
  'bitget-usdt-futures':'Bitget · 隔离联调',
  'usd-m-premium-index':'USDⓈ-M 永续'
})[market.value?.referenceFeed?.source] || '等待确认')
let expiryTimer
function retire(){
  clearTimeout(expiryTimer)
  market.value=retiredReference(market.value)
}
const cooling = useCooling('futures')
const canUseBookPrice = computed(() => pageVisible.value && !unsupported.value && !p.data.user.frozen &&
  !marketHeld.value && !busy.value && !review.value && (!conditionMode.value || p.perp))
const executionZone = ref(preferredChartZone(uni.getStorageSync(chartPreferenceKey)))
watch(pageVisible, visible => {
  if (visible) {
    executionZone.value = preferredChartZone(uni.getStorageSync(chartPreferenceKey))
    load()
  } else {
    version++
    retire()
  }
})
const guardAction = mode => mode==='auto'?'自动追加已开':mode==='alert'?'仅提醒':mode==='exhausted'?'额度已用完':mode==='off'?'合约保护 · 关':'合约保护'
const lotScope = computed(() => p.perp && p.data.positionSummary && p.data.user.id && pageVisible.value
  ? '/positions/history?state=open' : '')
const lotRevision = computed(() => {
  const versions = (p.data.chartVersions || [])
    .filter(v => v.wallet === 'futures')
    .map(v => v.symbol + '=' + v.revision)
    .sort()
  return [closing.value?.id || '', ...versions].join('|')
})
const {
  items: pageLots, page: lotPage, trail: lotTrail, next: lotNext,
  busy: lotBusy, error: lotError, read: readLots, forward: nextLots, back: previousLots
} = useExitPages(lotScope, {
  token,
  revision: lotRevision,
  interval: 6000,
  request: path => request(path + (closing.value ? '&selected=' + encodeURIComponent(closing.value.id) : '')),
  validate: page => page.owner === p.data.user.id && page.state === 'open' &&
    page.items.every(lot => lot.state === 'open' && (lot.buyer === page.owner || lot.seller === page.owner))
})
const lots = computed(() => p.data.positionSummary ? pageLots.value : p.data.contracts.filter(lot => lot.state === 'open'))
const chartOrders = computed(() =>
  openOrders.value.filter((o) => o.symbol === symbol.value && o.venue === venue)
)
const chartRevision = computed(
  () => p.data.chartVersions?.find((v) => v.wallet === wallet.value && v.symbol === symbol.value)?.revision || '0'
)
const selectedOrigin = computed(() => {
  const q = picked.value
  if (activePricing.value || !q || !/^\d*(?:\.\d+)?$/.test(price.value) || !price.value) return null
  return new Decimal(price.value).eq(q.origin.price) ? q : null
})
function fromChart(q) {
  if (
    unsupported.value ||
    p.data.user.frozen ||
    busy.value ||
    q.owner !== p.data.user.id ||
    q.venue !== venue ||
    q.account !== (p.perp ? 'futures' : p.margin ? 'margin' : 'spot') ||
    !validOrigin(q.origin, symbol.value)
  )
    return
  conditionMode.value=false
  suggested = true
  type.value = 'limit'
  priceMatch.value = ''
  pegMode.value = ''
  picked.value = q
  price.value = q.origin.price
  nextTick(() => uni.pageScrollTo({ selector: '.live-terminal', duration: 160 }))
}
function fromDepth(level) {
  if (fromLadder(level)) chartOpen.value = false
}
function fromLadder(level) {
  if (!canUseBookPrice.value || level.source !== 'venue-' + venue || level.symbol !== symbol.value + 'USDT') return false
  if (level.direction && !closing.value && !conditionMode.value) direction(level.direction)
  suggested = true
  type.value = 'limit'
  priceMatch.value = ''
  pegMode.value = ''
  picked.value = null
  price.value = level.price
  return true
}
function label(s) {
  return p.perp ? (s === 'buy' ? '买入 / 多' : '卖出 / 空') : s === 'buy' ? '买入' : '卖出'
}
async function load() {
  if (!pageVisible.value || unsupported.value) return
  marketReads++
  const start=Date.now()
  const v = ++version
  try {
    const r = await request('/market?venue=' + venue + '&symbol=' + symbol.value+'&wallet='+encodeURIComponent(wallet.value))
    if (v !== version) return
    clearTimeout(expiryTimer)
    const remaining=referenceWindow(r,p.perp,Date.now()-start)
    market.value = remaining ? r : retiredReference(r)
    if(remaining) expiryTimer=setTimeout(retire,remaining)
    if (Number.isSafeInteger(r.serverTime)) serverOffset = r.serverTime - Date.now()
    error.value = ''
    if (!suggested && market.value?.mark?.fresh) {
      suggested = true
      if (!price.value) price.value = Number(r.mark.price).toFixed(2)
    }
  } catch (e) {
    if (v === version) error.value = e.message
  } finally {
    marketReads--
  }
}
let serverOffset = 0
const deadlinePresets = {15:'15 分钟',60:'1 小时',240:'4 小时',1440:'1 天'}
const deadlineToday = computed(()=>chartDate(market.value?.serverTime || Date.now(),'Asia/Shanghai','YYYY-MM-DD'))
const availablePolicies = computed(() => Object.keys(orderPolicies).filter(k=>
  (!activePeg.value || pegPolicyAllowed(activePeg.value,k)) &&
  (k!=='GTD' || (market.value?.rules?.goodTillDate && (p.perp || !followTicket.value?.enabled)))
))
function presetDeadline(minutes) {
  const end = Date.now() + serverOffset + minutes*60000
  deadlineDay.value=chartDate(end,'Asia/Shanghai','YYYY-MM-DD')
  deadlineClock.value=chartDate(end,'Asia/Shanghai','HH:mm:ss')
}
function choosePolicy(key) {
  if (key==='GTD' && !deadlineDay.value) presetDeadline(60)
  policy.value=key
}
onMounted(() => {
  const draft = takeChartDraft(p.initialDraft)
  if (draft) fromChart(draft)
  load()
  timer = setInterval(() => { if (!marketReads) load() }, 3500)
})
onBeforeUnmount(() => {
  mounted = false
  clearTimeout(expiryTimer)
  clearInterval(retryTimer)
  version++
  clearInterval(timer)
})
watch(
  () => p.initialSymbol,
  (s) => {
    const code = (s || '').replace(/USDT$/, '')
    unsupported.value = !!code && !symbols.includes(code)
    if (symbols.includes(code)) symbol.value = code
  }
)
watch(
  symbol,
  () => {
    if(p.margin)emit('market-change',symbol.value)
    closing.value = null
    originalCondition.value = null
    clearReview()
    picked.value = null
    lastOrder.value = null
    suggested = false
    showReference.value=false
    clearTimeout(expiryTimer)
    market.value = null
    priceMatch.value = ''
    pegMode.value='';pegRank.value='1'
    price.value = ''
    quantity.value = ''
    load()
  },
  { flush: 'sync' }
)
function pick(e) {
  closing.value = null
  unsupported.value = false
  symbol.value = symbols[e.detail.value]
}
watch(
  [token, () => p.data.user.id, unsupported],
  () => {
    marginLot.value=''
    leverageLot.value=''
    calculator.value=null
    closing.value=null
    clearReview()
    picked.value = null
    lastOrder.value = null
  },
  { flush: 'sync' }
)
function direction(s) {
  if(side.value!==s)originalCondition.value=null
  if (closing.value) return
  side.value = s
}
function showCalculator(lot=null) {
  if (!p.perp || busy.value || review.value) return
  calculator.value = {
    symbol: lot?.symbol || symbol.value, lot, side:side.value, lev:lev.value,
    price: closing.value || activePricing.value || type.value!=='limit' ? '' : price.value,
    quantity:closing.value || conditionMode.value ? '' : quantity.value
  }
}
function applyCalculation({draft:d,rates}) {
  const state=calculator.value
  if (!state || !p.perp || !pageVisible.value || busy.value || review.value || !d ||
    state.symbol!==d.symbol || (state.lot?.id || null)!==d.contract) return
  if (p.data.user.frozen || (!state.lot && cooling.value)) {
    calculator.value=null
    uni.showToast({title:'账户状态有变化，请重新试算',icon:'none'})
    return
  }
  const lot = state.lot && lots.value.find(r=>r.id===d.contract)
  if(state.lot && (!lot || new Decimal(available(lot)).lt(d.quantity))) {
    calculator.value=null
    readLots()
    uni.showToast({title:'可平数量有变化，请重新试算',icon:'none'})
    return
  }
  const current=symbol.value===d.symbol ? market.value?.rules?.feeSchedule : null
  if(current && new Decimal(current.revision).gt(rates.revision)){
    uni.showToast({title:'费率已更新，请重新计算',icon:'none'})
    return
  }
  // Don't allow an older, in-flight market poll to restore the previous fee
  // revision between rechecking the calculator and opening order review.
  if(current && current.revision!==rates.revision){
    version++
    const latest=market.value
    market.value={...latest,rules:{...latest.rules,feeSchedule:rates}}
    void load()
  }
  resetSize()
  clearReview()
  symbol.value=d.symbol
  unsupported.value=false
  conditionMode.value=false
  originalCondition.value=null
  entryVersion.value++
  closing.value=lot||null
  picked.value=null
  suggested=true
  priceMatch.value=''
  policy.value='GTC'
  side.value=d.side
  type.value='limit'
  if(!lot)lev.value=d.leverage
  price.value=d.price
  quantity.value=d.quantity
  calculator.value=null
  nextTick(()=>uni.pageScrollTo({selector:'.primary-order-price',duration:160}))
}
function resetClose() {
  closing.value = null
  quantity.value = ''
}
function available(r) {
  if (!r) return '0'
  if (typeof r.closeable === 'string') return r.closeable
  return Decimal.max(0, new Decimal(r.quantity).minus(pendingClose.value.get(r.id) || 0)).toFixed()
}
const pendingClose = computed(() => {
  const reserved = new Map()
  for (const o of openOrders.value)
    if (o.intent === 'close' && (!o.good_till_ms || o.good_till_ms > (market.value?.serverTime || Date.now()+serverOffset)))
      reserved.set(o.contract_id, new Decimal(o.remaining).plus(reserved.get(o.contract_id) || 0))
  return reserved
})
const closeCapacity = computed(() => {
  if(!closing.value)return '0'
  const id=closing.value.id
  return available(lots.value.find(r=>r.id===id) || (lotPage.value?.selected?.id===id ? lotPage.value.selected : null))
})
const sizeActive = computed(() => Boolean(market.value?.rules?.balanceSizing && !unsupported.value && pageVisible.value &&
  !marketHeld.value && !p.data.user.frozen && (!conditionMode.value || closing.value)))
const sizeInput = computed({
  get: () => byQuote.value ? quoteAmount.value : quantity.value,
  set: value => { if (byQuote.value) quoteAmount.value=value; else quantity.value=value }
})
const sizeTerms = computed(() => {
  const spotMaker = type.value==='limit' && policy.value==='POST_ONLY' && !p.perp
  const terms = {
    venue, wallet:wallet.value, symbol:symbol.value, side:side.value,
    type:spotMaker?'limit_maker':type.value, unit:byQuote.value?'quote':'base', leverage:lev.value
  }
  if (closing.value) Object.assign(terms,{contract:closing.value.id,intent:'close'})
  if (p.margin) terms.sideEffectType=effect.value
  if (type.value==='limit' && !spotMaker) terms.timeInForce=policy.value==='POST_ONLY'?'GTX':policy.value
  if (type.value==='market' || !['FOK','POST_ONLY'].includes(policy.value)) terms.selfTradePreventionMode=prevention.value
  if (activePeg.value) {
    try { Object.assign(terms,spotPegTerms(activePeg.value,pegRank.value)) } catch { return null }
  } else if (activePricing.value) {
    terms.priceMatch=activePricing.value
  } else {
    if (!/^\d*\.?\d+$/.test(price.value)) return null
    terms.price=price.value
  }
  return terms
})
const {quote:sizeQuote, percent:sizePercent, pending:sizePending, error:sizeError, choose:chooseSize, reset:resetSize} =
  useBalanceSize({terms:sizeTerms, amount:sizeInput, owner:computed(()=>p.data.user.id), session:token, active:sizeActive, request})
const sizeChanged = computed(() => review.value?.body.kind==='balance_order' && !uncertain.value &&
  /超过已选比例|已确认上限|费率已更新|超过可平数量|可平数量已变化/.test(submitError.value))
function resizeOrder() {
  if(!sizeChanged.value || busy.value)return
  const percent=review.value.balanceSize.percent
  clearReview()
  chooseSize(percent)
}
function canReduce() {
  try {
    return new Decimal(quantity.value).gt(0) && new Decimal(quantity.value).lte(closeCapacity.value)
  } catch {
    return false
  }
}
function fromRiskChart(lot) {
  chartOpen.value = false
  closeLot(lot)
  refresh(false)
}
async function configureExit(lot,strategy='fixed'){
  symbol.value=lot.symbol
  chartOpen.value=true
  await nextTick()
  chartPanel.value?.configureExit(lot.id,strategy)
  uni.pageScrollTo({scrollTop:0,duration:150})
}
function closeLot(r) {
  conditionMode.value=false
  symbol.value = r.symbol
  closing.value = r
  side.value = r.side === 'short' || r.seller === p.data.user.id ? 'buy' : 'sell'
  clearReview()
  quantity.value = r.closeable ?? available(r)
  uni.pageScrollTo({ scrollTop: 0, duration: 180 })
}
let retryTimer
function waitBeforeRetry(ms = 0) {
  clearInterval(retryTimer)
  const until = Date.now() + ms
  const tick = () => {
    retrySeconds.value = Math.max(0, Math.ceil((until - Date.now()) / 1000))
    if (!retrySeconds.value) clearInterval(retryTimer)
  }
  tick()
  if (retrySeconds.value) retryTimer = setInterval(tick, 200)
}
function clearReview() {
  waitBeforeRetry()
  review.value = null
  closeQuote.value = null
  quoteError.value = ''
  uncertain.value = ''
  unseen.value = false
  hiddenReview.value = false
  submitError.value = ''
  capacityChanged.value = false
}
function dismissReview() {
  if (busy.value) return
  if (uncertain.value) hiddenReview.value = true
  else clearReview()
}
async function preview() {
  if (unsupported.value || marketHeld.value || busy.value || sizePending.value || p.data.user.frozen) return
  if (uncertain.value && review.value) {
    hiddenReview.value = false
    return
  }
  if(capacityChanged.value)clearReview()
  capacityNotice.value=''
  try {
    const condition = algoOpen.value ? openCondition.value.terms() : null
    const guardBps=market.value?.rules?.conditionalOpen?.protectionBps
    const formVersion=quoteInputRevision
    const balanceQuote=sizeQuote.value
    let pricing=null
    if (activePricing.value && !condition) {
      const mode=activePricing.value, pair=symbol.value, direction=side.value, session=token.value
      busy.value=true
      pricing=activePeg.value ? await previewSpotPeg(request,pair,direction,spotPegTerms(mode,pegRank.value)) : await previewPricing(request,pair,direction,mode)
      if (!mounted || session!==token.value || pair!==symbol.value || direction!==side.value || formVersion!==quoteInputRevision || mode!==activePricing.value || p.data.user.frozen) return
    }
    if (closing.value && !canReduce()) throw Error('数量超过当前可平仓位')
    const q = condition ? null : selectedOrigin.value
    const body = makeOrderTicket({
      symbol: symbol.value,
      venue,
      wallet:wallet.value,
      side: side.value,
      type: type.value,
      policy: policy.value,
      goodTillDate: dateInput(deadlineDay.value,'Asia/Shanghai',deadlineClock.value),
      serverNow: Date.now()+serverOffset,
      selfTradePreventionMode:type.value==='market' || !['FOK','POST_ONLY'].includes(policy.value) ? prevention.value : undefined,
      price: condition && (type.value==='market' || activePricing.value) ? condition.triggerPrice : pricingPrice(pricing) || price.value,
      spotPeg: activePeg.value ? pricing : undefined,
      priceMatch: condition ? activePricing.value || undefined : pricing?.priceMatch,
      quantity: byQuote.value ? undefined : quantity.value,
      quoteOrderQty: byQuote.value ? quoteAmount.value : undefined,
      leverage: lev.value,
      contract: closing.value?.id,
      sideEffectType: p.margin ? effect.value : undefined, autoRepayAtCancel: repayCancel.value,
      origin: q?.origin
    })
    if(condition){
      Object.assign(body,condition,{kind:'perp_conditional'})
      delete body.contract
      if(body.type==='market')delete body.price
    }
    const entry=entryTicket.value?.terms(body,pricingPrice(pricing)||body.price,market.value)
    if(entry){body.kind='perp_entry_order';body.entryExit=entry}
    const follow=followTicket.value?.terms(activePeg.value?{...body,price:pricingPrice(pricing)}:body)
    if(follow){body.kind=hasTrail(follow)?'spot_trailing_list':hasPegLeg(follow)?'spot_peg_list':activePeg.value?'spot_peg_order':'spot_order_list';body.followUp=follow}
    let ice=null
    if(iceDisplay.value!==null){
      if(!iceAllowed.value)throw Error('冰山委托仅支持固定限价，请刷新交易规则')
      Object.assign(body,addIceberg(body,iceDisplay.value,market.value.rules.icebergParts))
      ice=icebergPlan(body.symbol,body.quantity,body.price,body.icebergQty,market.value.rules.icebergParts)
    }
    const quoteRevision=quoteInputRevision
    let quote=null
    if(body.quoteOrderQty){
      busy.value=true
      const owner=p.data.user.id
      const result=await request('/orders/quote-market','POST',quotePreviewBody(body))
      if(!mounted || quoteRevision!==quoteInputRevision || p.data.user.frozen) return
      quote=readQuotePreview(result,body,owner)
      if(quote.sizedBase==='0') throw Error('保护价内的盘口不足一个可成交单位')
      if(body.side==='sell')body.maxSellQuantity=quote.sizedBase
      if(!p.margin && quote.shortfall!=='0')throw Error('现货可用 '+quote.lockAsset+' 不足，尚缺 '+quote.shortfall)
    }
    const fees=quote ? {rates:quote.feeSchedule,asset:quote.feeAsset,taker:quote.fee,reserve:'0'} : feeEstimate(market.value?.rules?.feeSchedule,body,pricingPrice(pricing) || body.price || condition?.triggerPrice)
    body.feeRevision=fees.rates.revision
    let capacity=null
    if(market.value?.rules?.openOrderLimits){
      if(immediateClose(body)){capacity={exempt:true}}
      else {
        const session=token.value,owner=p.data.user.id,pair=symbol.value,w=wallet.value
        busy.value=true
        const result=await request(quotaPath(w,pair))
        if(!mounted || session!==token.value || owner!==p.data.user.id || pair!==symbol.value || w!==wallet.value)return
        const page=readQuotaPage(result,owner,w,pair)
        try {capacity={page,add:authorizeSlots(body,page)}} catch(e){capacityNotice.value=e.message;throw e}
        body.orderLimitRevision=page.rule.revision
      }
    }
    if(!mounted || !pageVisible.value || formVersion!==quoteInputRevision || p.data.user.frozen || balanceQuote!==sizeQuote.value)return
    const margin = p.margin ? marginEstimate(activePeg.value?{...body,price:pricingPrice(pricing)}:body,creditAccount.value,quote) : null
    if (margin && canBorrow(body.sideEffectType)) body.maxBorrow = margin.borrow
    clearReview()
    review.value = {
      exposure:openExposure(body,pricingPrice(pricing) || body.price || condition?.triggerPrice,fees.reserve),
      loan:margin && canBorrow(body.sideEffectType)?loanEffect(creditAccount.value,margin.spend,margin.borrow):null,
      body:withBalanceLimit(body,balanceQuote), ice, balanceSize:balanceQuote, margin, pricing, quote, fees, capacity, exitProtectionBps:entry?.priceProtect ? market.value.rules.exitPriceProtection.bps : null, condition:condition?{bps:guardBps}:null,
      policy: policy.value,
      zone: q?.zone || preferredChartZone(uni.getStorageSync(chartPreferenceKey)),
      owner: p.data.user.id,
      session: token.value
    }
    if (body.intent === 'close') void loadCloseQuote(review.value)
  } catch (e) {
    toast(e.message)
  } finally {
    busy.value=false
  }
}
const isCurrent = (d) =>
  !!d && mounted && review.value === d && token.value === d.session && p.data.user.id === d.owner
let quoteVersion = 0
async function loadCloseQuote(d) {
  if (!isCurrent(d)) return
  const version = ++quoteVersion
  const {contract, quantity, symbol, side, type, timeInForce, selfTradePreventionMode, goodTillDate} = d.body
  const price=pricingPrice(d.pricing) || d.body.price
  quoteError.value = ''
  closeQuote.value = null
  try {
    const q = await request('/positions/close-quote', 'POST', {contract, quantity, price, type, ...(timeInForce?{timeInForce}:{}), ...(goodTillDate?{goodTillDate}:{}), ...(selfTradePreventionMode?{selfTradePreventionMode}:{})})
    if (!isCurrent(d) || version!==quoteVersion) return
    if (q.owner !== d.owner || q.contract !== contract || q.quantity !== quantity || q.price !== price ||
        q.side !== side || q.symbol !== symbol || q.currency !== 'USDT' || typeof q.pnl !== 'string' || typeof q.priceBand?.allowed !== 'boolean' ||
        (q.priceBand.allowed ? !validCloseDepth(q.depth,quantity,side) : q.depth!=null))
      throw Error('试算回执与当前平仓条件不同')
    if (q.depth && q.depth.feeSchedule.revision !== d.body.feeRevision) throw Error('费率已更新，请返回重新确认委托')
    closeQuote.value = q
  } catch (e) {
    if (isCurrent(d) && version===quoteVersion) quoteError.value = '平仓试算暂不可用 · ' + e.message
  }
}
async function accepted(d, r) {
  if (!isCurrent(d)) return
  if(!matchesTradingAck(d.body,r,d.owner))throw Error('委托回报与已确认条款不符，请核对委托记录')
  lastOrder.value = { id: r.id, owner: d.owner, zone: d.zone, conditional:!!r.conditional }
  if(d.balanceSize) { resetSize(); sizeInput.value='' }
  clearReview()
  resetClose()
  await Promise.all([load(), refresh(false)])
  if (!mounted || token.value !== d.session) return
  toast(
    r.conditional ? '已登记条件开仓，等待触发' : r.state === 'expired_in_match' ? '已触发自成交保护，实际成交 '+r.filled+' '+d.body.symbol : r.state === 'expired'
      ? '委托已到期，已成交 ' + r.filled + ' ' + d.body.symbol
      : r.state === 'open'
        ? '委托已进入订单簿'
        : '已成交 ' + r.filled + ' ' + d.body.symbol
  )
  if (
    r.conditional || r.iceberg || r.preventedMatchCount>0 || d.body.entryExit || d.body.chartPrice || d.body.priceMatch || d.body.pegPriceType ||
    d.body.type === 'limit_maker' ||
    (d.body.timeInForce && d.body.timeInForce !== 'GTC')
  )
    nextTick(() => uni.pageScrollTo({ selector: '.order-feedback', duration: 180 }))
}
function recoveredRequest({ entry, status, item }) {
  if (!mounted || p.data.user.id !== entry.owner) return
  if (uncertain.value === entry.nonce) clearReview()
  if (status === 'posted') {
    lastOrder.value = {
      id: entry.body.kind === 'cancel_order' ? entry.body.id : item.id,
      conditional:['perp_conditional','cancel_perp_conditional'].includes(entry.body.kind),
      owner: entry.owner,
      zone: entry.zone || preferredChartZone(uni.getStorageSync(chartPreferenceKey))
    }
    load()
    refresh(false)
  }
}
async function lookup(end = false) {
  const d = review.value,
    nonce = uncertain.value
  if (!isCurrent(d) || !nonce || busy.value) return
  busy.value = true
  unseen.value = false
  try {
    const r = await reconcileTrading(originalTradingRequest(d.body, nonce, d.zone), end)
    if (!isCurrent(d)) return
    if (r.status === 'posted') await accepted(d, r.item)
    else if (r.status === 'abandoned') {
      clearReview()
      toast('原提交已结束，可以重新编辑')
    } else {
      unseen.value = true
      submitError.value = '目前尚无原回报。可按原编号重试，或结束原请求后重新编辑。'
    }
  } catch (e) {
    if (isCurrent(d)) submitError.value = '提交回报待核对 · ' + e.message
  } finally {
    busy.value = false
  }
}
async function submit() {
  const d = review.value
  if (
    !isCurrent(d) ||
    busy.value ||
    p.data.user.frozen ||
    marketHeld.value ||
    unsupported.value ||
    (d.body.intent === 'close' && !uncertain.value && (!closeQuote.value || closeQuote.value.priceBand?.allowed === false)) ||
    (uncertain.value && (!unseen.value || retrySeconds.value>0))
  )
    return
  if (
    d.body.intent === 'close' &&
    (d.body.contract !== closing.value?.id || new Decimal(d.body.quantity).gt(closeCapacity.value))
  ) {
    submitError.value = '可平数量已变化，请重新核对'
    return
  }
  busy.value = true
  submitError.value = ''
  let recover = false
  try {
    if (d.body.goodTillDate && !uncertain.value) normalizeDeadline(d.body.goodTillDate,Date.now()+serverOffset)
    await accepted(d, await command(d.body, uncertain.value || undefined, d.zone))
  } catch (e) {
    if (isCurrent(d)) {
      submitError.value = e.message
      if (e.commandNonce) {
        if(e.retryAfterMs)waitBeforeRetry(e.retryAfterMs)
        uncertain.value = e.commandNonce
        unseen.value = false
        recover = true
      } else if (e.status >= 400 && e.status < 500) {
        capacityChanged.value = !d.capacity?.exempt && /委托限额已更新|委托名额不足/.test(e.message)
        uncertain.value = ''
        unseen.value = false
      }
    }
  } finally {
    busy.value = false
  }
  if (recover && isCurrent(d)) await lookup()
}
const cancel = (r) =>
  runBusy(busy, async () => {
    if (r.grid_id) {
      const session=token.value
      const approved=await new Promise(resolve=>uni.showModal({
        title:'结束网格第 '+r.grid_cell+' 格',
        content:r.symbol+'/USDT · '+(r.side==='buy'?'买入':'卖出')+' '+r.price+' USDT。撤销剩余委托后，这一格不再补单，其他格继续运行。已成交资产保留。',
        confirmText:'撤此格',cancelText:'返回',success:res=>resolve(!!res.confirm),fail:()=>resolve(false)
      }))
      if(!approved||token.value!==session||!pageVisible.value)return
      if(!openOrders.value.some(o=>o.id===r.id&&o.grid_id===r.grid_id&&o.uid===r.uid)){
        toast('该档委托已变化，请核对网格进度')
        return
      }
    }
    await command({ kind: 'cancel_order', id: r.id })
    capacityNotice.value=''
    await Promise.all([load(), refresh()])
    toast('委托已撤销')
  })
const referenceMessage = computed(() => {
  const status = market.value?.referenceFeed?.status
  if (status === 'restricted') return '行情源受区域限制，价格风控暂不可用'
  if(status==='rate_limited')return '行情源暂时限流，等待下一次更新'
  if(status==='invalid' || status==='conflict')return '参考行情校验失败，等待有效报价'
  if(status==='unavailable')return '暂时无法连接行情源，等待更新'
  if (market.value?.mark || status==='stale') return '报价已过期，等待新的参考价格'
  if (status === 'queued') return '行情已收到，等待风控结算'
  return '等待行情源提供有效报价'
})
</script>
<style scoped>
.position-tools{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:5px;margin:8px 0 2px}
.position-tools button{display:flex;flex-direction:column;align-items:flex-start;gap:3px;font-size:13px;background:#f6f7f8;border-radius:6px;line-height:1.45;padding:8px 5px;width:100%;text-align:left}
@media(min-width:610px){.position-tools{grid-template-columns:repeat(4,minmax(0,1fr))}}
@media(max-width:369px){.position-tools .tiny{display:none}.position-tools button{font-size:12px;align-items:center;padding:9px 1px}}
.sandbox-quote{display:flex;flex-wrap:wrap;justify-content:space-between;gap:4px;margin:4px 0 6px}
.bbo-indication,.bbo-confirm { display:flex; flex-direction:column; gap:4px; padding:8px 4px; }
.gtd-date-fields{display:grid;grid-template-columns:minmax(0,1fr) minmax(0,1fr);gap:8px;margin:8px 0}
@media(max-width:680px){.gtd-date-fields{grid-template-columns:1fr}}
.iceberg-confirm{margin-top:7px;margin-bottom:7px;display:flex;flex-direction:column;gap:6px;font-size:13px;overflow-wrap:anywhere}
.iceberg-confirm .row-between{gap:8px}
.iceberg-confirm .row-between>text:first-child{flex-shrink:0}
.gtd-confirm{text-align:right;gap:8px}
.spot-symbol{padding:0;background:transparent}.spot-choice{width:100%;background:transparent;text-align:left}
.condition-modes{margin-top:10px}
.twap-link{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:4px;flex-wrap:wrap;margin-top:4px}
.twap-link .text-btn{padding:4px 0;line-height:1.45;font-size:12px}
.opening-exposure{font-variant-numeric:tabular-nums;overflow-wrap:anywhere}
.opening-exposure .row-between{gap:6px;flex-wrap:wrap;line-height:1.5}
.lot-pnl{gap:6px;flex-wrap:wrap}
.lot-pnl .calc-lot{font-size:12px}
.open-calculator{margin-left:auto}
.break-futures-link{gap:5px;margin-top:6px;flex-wrap:wrap}
.break-futures-link .small{font-size:11px}
.break-futures-link .text-btn{font-size:12px;flex:none}
.lot-actions{display:flex;gap:5px;flex-wrap:wrap;justify-content:flex-end}
.lot-card{display:grid;grid-template-columns:minmax(0,1fr);gap:9px}
.lot-card .lot-actions{display:grid;grid-template-columns:repeat(12,minmax(0,1fr));gap:5px}
.lot-card .lot-actions>.chip{grid-column:span 3}
.lot-card .lot-actions .lot-ladder{font-size:11px;letter-spacing:-.35px}
@media(max-width:370px){.lot-card .lot-actions>.chip{grid-column:span 6}}
.lot-card .lot-actions .chip{padding:6px 1px;text-align:center;min-width:0;justify-content:center;font-size:12px}
.lot-facts{overflow-wrap:anywhere;display:grid;gap:3px}
.lot-collateral{display:flex;justify-content:space-between;flex-wrap:wrap;gap:3px 8px;font-variant-numeric:tabular-nums}
.lot-facts .lot-guard{order:2;margin-left:auto;font-size:12px;white-space:nowrap;padding:3px 0}
.edit-leverage{display:inline-flex;gap:3px;align-items:center;padding:3px 7px;background:#fff6d9}
.policy-choices {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 3px;
}
.policy-choices .chip {
  margin: 0;
  text-align:center;
  justify-content:center;
}
.policy-choices .wide-policy{grid-column:1 / -1}
.order-price-origin {
  margin: 5px 0;
  font-variant-numeric: tabular-nums;
}
.order-uncertain {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin: 8px 0;
}
.working-order > view:first-child {min-width:0;overflow-wrap:anywhere}
.working-actions {
  display: flex;
  flex: 0 0 auto;
  justify-content: flex-end;
  flex-wrap: wrap;
  max-width: 52%;
  gap: 5px;
}
.working-actions .chip {white-space:nowrap; margin:0; text-align:center}
@media(max-width:359px) {
  .working-order {flex-wrap:wrap;row-gap:6px}
  .working-order > view:first-child {flex:1 1 100%}
  .working-actions {max-width:100%;margin-left:auto}
}
.live-chart-toggle {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 7px;
  border: 1px solid var(--line);
  border-radius: 8px;
  min-height: 35px;
  font-size: 12px;
  color: #52616d;
  background: #fff;
}

.live-terminal {
  display: grid;
  grid-template-columns: minmax(0, 1.1fr) minmax(0, 1fr);
  gap: 14px;
}
.summary-box .text-btn {
  margin-left: 6px;
}
@media (max-width: 600px) {
  .live-terminal {
    grid-template-columns: minmax(0, 1.26fr) minmax(0, 1fr);
    gap: 7px;
  }
  .live-terminal .pad {
    padding: 10px;
  }
  .live-terminal .tab,
  .live-terminal .chip {
    font-size: 11px;
    padding: 4px;
  }
  .live-terminal .section-head {
    flex-wrap: wrap;
  }
  .live-terminal .field {
    padding: 6px;
  }
  .live-terminal .form-tip {
    font-size: 10px;
  }
}
@media (max-width: 359px) {
  .live-terminal { grid-template-columns: minmax(0, 1fr); }
}
.ref-detail-row {display:flex;justify-content:space-between;align-items:baseline;gap:6px;flex-wrap:wrap;font-size:13px;padding:5px 0;font-variant-numeric:tabular-nums}
.reference-prices {cursor:pointer;display:flex; gap:12px; margin-top:8px; font-variant-numeric:tabular-nums}
.reference-prices > view {display:flex; align-items:baseline; justify-content:space-between; gap:5px; flex:1; min-width:0}
.reference-prices.dual > view {flex-direction:column;align-items:flex-start;justify-content:flex-start;gap:2px}
.reference-prices.dual > view + view {align-items:flex-end}
.reference-prices.dual .reference-number {font-size:14px;max-width:100%;overflow-wrap:anywhere;white-space:normal}
@media(max-width:350px){.reference-prices.dual .reference-number{font-size:12px}}
.reference-number {color:var(--text); font-weight:600; white-space:nowrap}
.reference-state {margin-top:3px}
.disconnect-link{display:flex;align-items:center;justify-content:space-between;gap:4px;flex-wrap:wrap;margin:4px 0 6px}.disconnect-link button{margin:0;padding:0;min-height:30px}
</style>
