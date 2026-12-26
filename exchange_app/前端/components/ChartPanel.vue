<template>
  <view :class="['panel', 'chart-panel', { 'chart-full': full }]" role="region" aria-label="K 线图">
    <view class="chart-bar">
      <view class="chart-heading">
        <view class="chart-title">
          <Icon name="candle" :size="17" />
          <text class="h3">
            {{ full ? symbol + ' · ' + periodName[frame] : 'K 线图' }}
          </text>
        </view>
        <view class="chart-heading-actions">
          <button class="chart-link source-picker" aria-label="行情来源" @click="menu='sources'">
            {{ feedLabel }} <Icon name="down" :size="11" />
          </button>
          <button class="chart-icon more-chart-tools" aria-label="更多图表工具" @click="menu='tools'">
            <Icon name="dots" :size="18" />
          </button>
          <button
            class="chart-icon expand-chart"
            :aria-label="full ? '退出全屏' : '全屏看图'"
            @click="full = !full"
          >
            <Icon :name="full ? 'collapse' : 'expand'" :size="17" />
          </button>
        </view>
      </view>
      <view class="chart-tools">
        <view class="timeframes">
          <button
            v-for="f in shortFrames"
            :key="f"
            :class="['tab', { on: frame === f }]"
            @click="setFrame(f)"
          >
            {{ periodName[f] }}
          </button>
          <button
            :class="['tab', 'more-frames', { on: !shortFrames.includes(frame) }]"
            aria-label="更多K线周期" @click="menu = 'frames'"
          >
            {{ shortFrames.includes(frame) ? '周期' : periodName[frame] }}
            <Icon name="down" :size="10" />
          </button>
        </view>
        <view class="analysis-tools">
          <button class="chart-link date-tool" @click="openDates">
            <Icon name="calendar" :size="14" />
            日期
          </button>
          <button class="chart-link" @click="menu = 'studies'">
            <Icon name="sliders" :size="14" />
            指标
          </button>
          <button :class="['chart-link', { chosen: pen }]" @click="openDrawingTools">
            <Icon name="pencil" :size="14" />
            画线
          </button>
        </view>
      </view>
    </view>
    <view v-if="displayedQuote?.eventTime" class="feed-tabs condition-windows">
      <button v-for="option in conditionWindows" :key="option[0]" class="feed-tab"
        :class="{chosen:view.eventWindow===option[0]}" @click="showConditionWindow(option[0])">{{ option[1] }}</button>
      <button class="feed-tab event-range-more" :class="{chosen:otherEventWindow}" @click="menu='eventRanges'">更多区间</button>
    </view>
    <view v-if="shown" class="quote-line">
      <view class="quote-heading" :class="{'latest-stamp':view.kind==='latest' && visible.atLatest!==false && !focus && !inspection}">
        <text class="stamp">
          {{
            shown
              ? chartDate(
                  shown[0],
                  prefs.zone,
                  frame === '1s' ? 'YYYY-MM-DD HH:mm:ss' : 'YYYY-MM-DD HH:mm'
                ) + ' ' + zoneOffsetLabel(shown[0], prefs.zone)
              : '—'
          }}
        </text>
        <button v-if="inspection" class="chart-link inspect-toggle" aria-pressed="true" @click="toggleInspection">退出逐根</button>
      </view>
      <view v-if="inspection" class="inspect-controls">
        <button
          aria-label="查看上一根K线"
          :disabled="checkingEdge || !inspection.previous"
          @click="stepInspection(-1)"
        >
          ‹ 上一根
        </button>
        <text v-if="checkingEdge || inspectError" class="inspect-message">{{
          checkingEdge ? '正在查找…' : inspectError
        }}</text>
        <text v-else class="inspect-move"
          ><text
            >涨跌额 <text :class="tone(movement.change)">{{ movement.amount }}</text></text
          ><text>振幅 {{ chartPct(movement.amplitude).replace(/^\+/, '') }}</text></text
        >
        <button
          aria-label="查看下一根K线"
          :disabled="checkingEdge || !inspection.next"
          @click="stepInspection(1)"
        >
          下一根 ›
        </button>
      </view>
      <view class="ohlc numeric">
        <text v-for="(label, i) in ['开', '高', '低', '收']" :key="label">
          {{ label }}
          <text :class="shown ? tone(shown[4] - shown[1]) : ''">
            {{ shown ? formatPrice(shown[i + 1]) : '—' }}
          </text>
        </text>
        <text v-if="shown" :class="tone(shown[4] - shown[1])">
          {{ chartPct((shown[4] / shown[1] - 1) * 100) }}
        </text>
      </view>
    </view>
    <view v-if="accountActive" class="personal-strip">
      <button class="chart-link" @click="menu = 'ownRange'">
        区间成交 <text>{{ personalState === 'ready' ? visibleMarkerCount : '…' }}</text>
      </button>
      <button class="chart-link" @click="openOrders()">
        当前委托 <text>{{ workingOrders.length }}</text>
      </button>
      <button
        v-if="workingOrders.length"
        class="chart-link fit-orders"
        :class="{ chosen: fitOrders }"
        :aria-pressed="fitOrders"
        @click="toggleOrderFit"
      >
        {{ view.kind !== 'latest' || visible.atLatest === false ? '回最新看委托' : '适配委托价' }}
      </button>
      <button v-if="personalError" class="chart-link personal-error" @click="retryPersonal">
        {{ personalError }} · 重试
      </button>
      <text v-else-if="personalState === 'loading'" class="tiny muted">读取中…</text>
      <text v-else-if="personalState === 'partial'" class="tiny muted">分段刷新中</text>
      <template v-if="pinnedMarker">
        <text class="tiny muted">本根</text>
        <button
          v-for="side in sidesOf(pinnedMarker)"
          :key="side"
          class="chart-link pinned-fill"
          :class="side === 'buy' ? 'up' : 'down'"
          @click="openPersonalTape(pinnedMarker.time, side)"
        >
          {{ side === 'buy' ? '买' : '卖' }} {{ pinnedMarker[side].trades }} 笔
        </button>
      </template>
    </view>
    <view v-if="isolatedActive" class="personal-strip isolated-strip">
      <button class="chart-link isolated-details" @click="menu='isolatedRisk'">逐仓风险与补仓 ›</button>
      <text v-if="!isolatedFresh" class="tiny muted">标记价待更新</text>
      <text v-else-if="isolatedMargin?.status==='clear'" class="tiny muted">本逐仓无负债</text>
      <template v-else>
        <text class="tiny">预估强平 {{ boundaryText(isolatedMargin?.risk?.liquidation) }}</text>
        <button v-if="view.kind!=='latest' || visible.atLatest===false" class="chart-link" @click="latest">回最新看风险线</button>
        <button v-else class="chart-link" :class="{chosen:isolatedFit}" @click="isolatedFit=!isolatedFit">适配风险价</button>
      </template>
    </view>
    <view v-if="riskActive" class="personal-strip risk-strip">
      <button class="chart-link risk-open" @click="menu = 'risk'">
        {{
          riskLot
            ? (riskLot.side === 'long' ? '多仓' : '空仓') +
              ' ' +
              formatTradeAmount(riskLot.quantity) +
              ' ' +
              baseUnit
            : '当前持仓'
        }}
        <text>{{ riskData ? riskData.count + ' 笔 ›' : '…' }}</text>
      </button>
      <button
        v-if="riskLot"
        class="chart-link risk-fit"
        :class="{ chosen: riskFit === 'all' }"
        :aria-pressed="riskFit === 'all'"
        @click="riskFit = riskFit === 'all' ? 'market' : 'all'"
      >
        适配持仓价
      </button>
      <button
        v-if="riskLot && (view.kind !== 'latest' || visible.atLatest === false)"
        class="chart-link"
        @click="latest"
      >
        回最新看持仓线
      </button>
      <button
        v-if="riskLot && riskData?.exitContract === riskLot.id"
        class="chart-link exit-open"
        @click="openExit('fixed')"
      >
        止盈止损
      </button>
      <button v-if="riskLot && riskData?.exitContract === riskLot.id" class="chart-link trail-open" @click="openExit('trailing')">跟踪止损</button>
      <button
        v-if="hasArmedExit && riskLot"
        class="chart-link exit-fit"
        :class="{ chosen: riskFit === 'exits' }"
        :aria-pressed="riskFit === 'exits'"
        @click="riskFit = riskFit === 'exits' ? 'market' : 'exits'"
      >
        聚焦止盈止损
      </button>
      <button v-if="riskError" class="chart-link personal-error" @click="riskRetry">
        {{ riskError }} · 重试
      </button>
      <text v-else-if="riskData && !riskFresh" class="tiny muted">标记价待更新</text>
    </view>
    <view v-if="conditionPick" class="draw-state condition-picking">
      <text>点主图选择{{ conditionPick.label }}</text>
      <button class="chart-link" @click="finishConditionPick('')">返回委托</button>
    </view>
    <view v-if="exitPick" class="draw-state exit-picking">
      <text>点主图选择{{ {takeProfit:'止盈触发价', stopLoss:'止损触发价', activation:'跟踪激活价'}[exitPick.field] }}</text>
      <button class="chart-link" @click="endExitPick">返回设置</button>
    </view>
    <view v-if="alertPick" class="draw-state"><text>点主图选择提醒价格</text><button class="chart-link" @click="endAlertPick">返回提醒</button></view>
    <view v-if="orderPick" class="draw-state">
      <text>点主图选择委托价格</text><button class="chart-link" @click="endOrderPick">返回取价</button>
    </view>
    <view :style="ladderPlotStyle" :class="['plot-area', { 'with-osc': effectiveSub !== 'NONE', 'with-vol': volumeOn, 'empty-plot': empty }]">
      <ChartSurface
        :settings="settings"
        :seed="seed"
        :tail="tail"
        :addition="addition"
        :tool="tool"
        :personal="personalPacket"
        @chart-event="chartEvent"
      />
      <text v-if="remainingCandle && clockStyle" class="bar-countdown" :style="clockStyle"
        :aria-label="'距本根 K 线收盘 ' + remainingCandle">{{ remainingCandle }}</text>
      <view v-if="empty" class="chart-empty">
        <text>
          {{
            state === 'loading'
              ? '正在加载 K 线'
              : state === 'error'
                ? '暂时无法读取 K 线'
                : ['venue-mark','venue-margin-mark','venue-index'].includes(feed)
                  ? '此时段暂无参考价采样'
                  : feed === 'mark-archive'
                    ? '此时段暂无已发布的标记价'
                    : isVenue
                      ? '此时段暂无站内成交'
                      : '所选时段暂无 K 线'
          }}
        </text>
        <button v-if="state !== 'loading'" class="chart-link" @click="emptyAction">
          {{
            feed === 'mark'
              ? '查看公开归档'
              : isVenue
                ? '查看参考行情'
                : view.kind !== 'latest'
                  ? '回到最新'
                  : '重新加载'
          }}
        </button>
      </view>
    </view>
    <view v-if="pen" class="draw-state">
      <text>{{ pen }} · {{ drawStep || (pen === '区间量尺' ? '点起点 A，再点终点 B' : '依次点选图中位置') }}</text>
      <button class="chart-link" @click="cancelDrawing">取消画线</button>
    </view>
    <view v-if="ruler" class="ruler-readout numeric">
      <button class="ruler-summary" :aria-expanded="!rulerCollapsed" @click="rulerCollapsed = !rulerCollapsed">
        <text>区间量尺</text>
        <text :class="tone(ruler.difference)">{{ ruler.difference > 0 ? '+' : '' }}{{ num(ruler.difference, ruler.digits) }} {{ unit }} · {{ ruler.percent == null ? '—' : chartPct(ruler.percent) }}</text>
        <Icon name="down" :class="{ 'arrow-open': !rulerCollapsed }" :size="11" />
      </button>
      <view v-if="!rulerCollapsed" class="ruler-details">
        <view v-for="point in rulerPoints" :key="point.name" class="ruler-point">
          <text>{{ point.name }}</text>
          <text>{{ point.date }}</text>
          <text>{{ num(point.price, ruler.digits) }}</text>
        </view>
        <view class="ruler-time">
          <text>{{ elapsedLabel(ruler.elapsed) }} · {{ ruler.bars == null ? '区间根数待读取' : '相隔 ' + ruler.bars + ' 根' }}</text>
          <text>{{ zoneName(prefs.zone) }}</text>
        </view>
      </view>
    </view>
    <view v-if="error || state==='cached' || info.status==='delayed'" class="chart-status">
      <text role="status">{{ error || (state==='cached'?'历史快照':'行情延迟') }}</text>
      <button v-if="restricted && feed==='mark' && !empty" class="chart-link" @click="selectFeed('mark-archive')">查看公开归档</button>
      <button class="chart-link" @click="retry">重试</button>
    </view>
    <view class="chart-navigation">
      <button class="date-range" aria-label="查看日期区间" @click="openDates">{{ visibleDates }}</button>
      <view class="navigation-group">
        <button v-if="view.kind!=='latest' || visible.atLatest===false" class="chart-link latest" aria-label="回到最新" @click="latest">最新</button>
        <button class="chart-icon" aria-label="缩小时间轴" @click="send('zoom', { factor: timeZoomFactor(prefs.zoomStep,false) })">−</button>
        <button class="chart-icon" aria-label="放大时间轴" @click="send('zoom', { factor: timeZoomFactor(prefs.zoomStep,true) })">＋</button>
        <button class="chart-link zone-menu" aria-label="选择图表时区" @click="openZones('chart')">
          {{ zoneOffsetLabel(zoneAt,prefs.zone) }} <Icon name="down" :size="11" />
        </button>
      </view>
    </view>
    <text v-if="view.kind === 'point' && view.stampInput" class="timestamp-location small numeric" selectable>定位时刻 {{ chartClockLabel(view.time, prefs.zone, 'YYYY-MM-DD HH:mm:ss.SSS') }} · {{ zoneName(prefs.zone) }}</text>
    <view v-if="view.fixedFrame" class="fixed-period-row">
      <text class="fixed-period-status small numeric">固定 {{ periodName[frame] }} · <template v-if="view.step?.unit==='bars'">每组 {{ view.step.count }} 个周期 · </template>区间已载入 {{ fixedBars.count }} 根</text>
      <view v-if="fixedBars.count && visible.count && (visible.from > fixedBars.first || visible.to < fixedBars.last)" class="navigation-group">
        <button class="chart-link range-first" :disabled="visible.from === fixedBars.first" @click="send('rangeEdge',{version:seed.version,time:fixedBars.first,first:true})">区间首根</button>
        <button class="chart-link range-last" :disabled="visible.to === fixedBars.last" @click="send('rangeEdge',{version:seed.version,time:fixedBars.last,first:false})">区间末根</button>
      </view>
    </view>
    <view v-if="view.kind === 'range' && view.step" class="calendar-navigation">
      <button class="chart-link calendar-prev" :disabled="!earlierRange" @click="moveDateRange(-1)">
        ‹ {{ rangeStepLabels[view.step.unit][0] }}
      </button>
      <text class="calendar-window">{{ rangeDateLabel(view, prefs.zone) }}</text>
      <button class="chart-link calendar-next" :disabled="!canAdvanceDate" @click="moveDateRange(1)">
        {{ rangeStepLabels[view.step.unit][1] }} ›
      </button>
    </view>
    <Sheet
      v-if="menu"
      :title="menu==='amend' && amendOriginal?.condition_id ? '条件委托减量' : menu === 'parameters' ? editStudy + ' 参数' : menu === 'exit' && exitForm?.strategy === 'trailing' ? '持仓跟踪止损' : titles[menu]"
      @close="closeMenu"
    >
      <template v-if="menu==='sources'">
        <view v-if="feeds.length" class="source-list" aria-label="切换行情来源">
          <button v-for="s in feeds" :key="s[0]" :class="['feed-tab',{chosen:feed===s[0]}]"
            :aria-pressed="feed===s[0]" @click="selectFeed(s[0]); menu=''">
            <text>{{ s[1] }}</text><Icon v-if="feed===s[0]" name="check" :size="16" />
          </button>
        </view>
        <view class="chart-source">
          <view class="source-details">
            <text
              >{{ sourceName }} · {{ statusText
              }}<text v-if="deliveryLabel" class="delivery-label"> · {{ deliveryLabel }}</text></text
            >
            <text v-if="info.asOf" class="source-time"
              >{{ timeLabel }}
              {{
                chartDate(
                  info.asOf,
                  prefs.zone,
                  info.asOfPrecision === 'ms' ? 'YYYY-MM-DD HH:mm:ss.SSS' : 'YYYY-MM-DD HH:mm:ss'
                )
              }}
              {{ zoneOffsetLabel(info.asOf,prefs.zone) }}</text
            >
          </view>
          <view v-if="error" class="source-actions">
            <button v-if="restricted && feed==='mark' && !empty" class="chart-link" @click="selectFeed('mark-archive')">查看公开归档</button>
            <button class="chart-link" @click="retry">重试</button>
          </view>
          <text v-else-if="busy" class="muted">读取中…</text>
        </view>
      </template>
      <template v-if="menu==='tools'">
        <view class="chart-tool-grid">
          <button class="choice compact-tool" @click="menu='studies'">技术指标</button>
          <button class="choice compact-tool" @click="openDrawingTools">画线工具</button>
          <button class="choice compact-tool" @click="openDates">日期定位</button>
          <button class="choice style-tool" @click="menu='type'">图表样式<text>{{ kindLabel }}</text></button>
          <button class="choice scale-control" @click="menu='scale'">坐标与缩放<text>{{ scaleLabel }}</text></button>
          <button :disabled="!shown" class="choice inspect-toggle" :aria-pressed="!!inspection" @click="menu='';toggleInspection()">{{ inspection?'退出逐根':'逐根查看' }}</button>
          <button :disabled="!visible.count" class="choice range-summary" @click="menu='stats'">区间统计<text>{{ visible.count ? visible.count + ' 根' : '—' }}</text></button>
          <button v-if="!isMark" :disabled="!shown" class="choice flow-toggle" @click="menu='activity'">成交明细</button>
          <button class="choice depth-tool" @click="menu='depth'">市场深度</button>
          <button v-if="feed==='venue-spot' || feed==='venue-perp'" class="choice profile-tool" @click="openProfile">成交分布</button>
          <button v-if="liveMode" class="choice alert-tool" @click="openAlert">行情提醒</button>
          <button v-if="ticketAllowed" class="choice ticket-price-tool" :disabled="!shown || !canQuote" @click="openQuote">取价下单</button>
          <button v-if="accountAllowed" class="choice personal-toggle" :class="{active:personalOn}" :aria-pressed="personalOn" @click="menu='';togglePersonal()">我的交易</button>
          <button v-if="accountAllowed && account==='futures'" class="choice risk-toggle" :class="{active:riskOn}" :aria-pressed="riskOn" @click="menu='';toggleRisk()">持仓线</button>
          <button v-if="accountAllowed && account==='margin'" class="choice isolated-toggle" :class="{active:isolatedOn}" :aria-pressed="isolatedOn" @click="menu='';toggleIsolated()">逐仓风险线</button>
          <button v-if="displayedQuote?.eventTime" class="choice" @click="menu='';locateConditionTrade()">{{ locateLabel }}</button>
        </view>
      </template>
      <template v-if="menu==='activity'">
        <text v-if="shown" class="small muted block">{{ chartDate(shown[0],prefs.zone,'YYYY-MM-DD HH:mm:ss') }} {{ zoneOffsetLabel(shown[0],prefs.zone) }} · {{ periodName[frame] }}</text>
        <TradeActivity
          v-if="shown && !isMark"
          :activity="shown[6]"
          :volume="shown[5]"
          :base="baseUnit"
          :quote="unit"
          :precision="priceDigits"
        />
        <button
          v-if="shown && isVenue && !isMark"
          class="chart-link execution-link"
          @click="openExecutions"
        >
          查看逐笔成交 ›
        </button>
      </template>
      <text v-if="menu==='stats'" class="small muted block">{{ visibleDates }} · {{ zoneName(prefs.zone) }} · {{ visible.count || 0 }} 根</text>
      <view v-if="menu==='stats' && visible.stats" class="range-stats numeric">
        <view class="range-stat"
          ><text class="stat-label">区间涨跌幅</text
          ><text :class="tone(visible.stats.change)">{{ chartPct(visible.stats.change) }}</text></view
        >
        <view v-if="!isMark" class="range-stat"
          ><text class="stat-label">成交量 · {{ baseUnit }}</text
          ><text>{{
            visible.stats.activity
              ? formatTradeAmount(visible.stats.activity.baseVolume)
              : qty(visible.stats.volume)
          }}</text></view
        >
        <view class="range-stat"
          ><text class="stat-label">区间最高</text><text>{{ formatPrice(visible.stats.high) }}</text></view
        >
        <view class="range-stat"
          ><text class="stat-label">区间最低</text><text>{{ formatPrice(visible.stats.low) }}</text></view
        >
        <TradeActivity
          v-if="!isMark && 'activity' in visible.stats"
          class="range-activity"
          range
          :activity="visible.stats.activity"
          :base="baseUnit"
          :quote="unit"
          :precision="priceDigits"
        />
      </view>
      <MarginRiskDetails v-if="menu==='isolatedRisk' && isolatedActive" :key="owner+baseUnit" :account="isolatedMargin" :owner="owner" :symbol="baseUnit" :frozen="!!profile?.user?.frozen" />
      <ConditionReduction v-if="menu==='amend' && amendOriginal?.condition_id && accountActive" :id="amendOriginal.condition_id" :owner="owner" :frozen="!!profile?.user?.frozen" />
      <OrderAmend
        v-else-if="menu === 'amend' && amendOriginal && accountActive"
        :key="amendOriginal.id"
        :original="amendOriginal"
        :current="currentAmendOrder"
        :picked="pickedOrderPrice"
        :zone="prefs.zone"
      />
      <template v-if="menu==='eventRanges' && displayedQuote?.eventTime">
        <text class="small muted block">{{ chartClockLabel(displayedQuote.eventTime,prefs.zone,'YYYY-MM-DD HH:mm:ss.SSS') }} {{ zoneName(prefs.zone) }}</text>
        <text class="sheet-label spaced">{{ eventRangePrefix(displayedQuote) }}</text>
        <view class="choice-grid three">
          <button v-for="(option,key) in eventDurations" :key="key" class="choice" :aria-pressed="view.eventWindow===key"
            :class="{active:view.eventWindow===key}" @click="showConditionWindow(key)">{{ option[1] }}</button>
        </view>
        <view class="event-custom">
          <text class="sheet-label">自定义前后范围</text>
          <view class="date-fields"><label>事件前<input class="event-before" type="number" v-model="eventBefore" maxlength="4" /></label><label>事件后<input class="event-after" type="number" v-model="eventAfter" maxlength="4" /></label></view>
          <view class="choice-grid three"><button v-for="(title,unit) in eventUnits" :key="unit" class="chip" :class="{chosen:eventUnit===unit}" :aria-pressed="eventUnit===unit" @click="eventUnit=unit">{{title}}</button></view>
          <text v-if="customWindow" class="tiny muted block">{{chartClockLabel(customWindow.start,prefs.zone)}} 至 {{chartClockLabel(customWindow.end,prefs.zone)}} · {{zoneName(prefs.zone)}}</text>
          <button class="chip apply-event-range" :disabled="!customWindow" @click="applyCustomWindow">应用前后范围</button>
        </view>
        <button v-if="displayedQuote.eventKind==='reduction' && Number.isSafeInteger(displayedQuote.windowEnd)" class="chip event-acceptance-window"
          @click="showConditionWindow('toReceipt')">最近成交至减量受理</button>
      </template>
      <template v-if="menu === 'quote' && quoteDraft && canQuote">
        <text class="small muted block">{{ sourceName }} · {{ periodName[frame] }} · {{ chartClockLabel(quoteDraft.time,prefs.zone,'YYYY-MM-DD HH:mm:ss') }} {{ zoneName(prefs.zone) }}</text>
        <text v-if="quoteDraft.execution" class="strong small block execution-origin">来源成交 #{{ quoteDraft.execution.seq }} · {{ chartClockLabel(quoteDraft.execution.atMs,prefs.zone,quoteDraft.execution.precision==='ms'?'HH:mm:ss.SSS':'HH:mm:ss') }}</text>
        <text v-if="quoteDraft.drawing" class="small block drawing-quote-origin">{{ quoteDraft.drawing }}</text>
        <text v-if="quoteDraft.anchor && quoteDraft.rawPrice !== Number(quoteDraft.price)" class="small muted block">锚点原价 {{ quoteDraft.rawPrice }} {{ unit }}，委托价按报价档位取整。</text>
        <view v-if="quoteDraft.quotes.length" class="quote-price-grid">
          <button v-for="q in quoteDraft.quotes" :key="q.field" class="choice candle-quote" :class="{active:quoteDraft.field===q.field}"
            @click="selectQuote(q)"><text>{{ priceFields[q.field] }}</text><text class="numeric">{{ q.price }}</text></button>
        </view>
        <button v-if="!quoteDraft.execution && sourceExecution" class="chip source-execution" @click="quoteExecution(sourceExecution)">使用来源成交价 #{{ sourceExecution.seq }} · {{ sourceExecution.price }}</button>
        <button v-if="!quoteDraft.execution" class="chip pick-order-price" @click="pickOrderPrice">在主图上选价</button>
        <view class="list-row"><text>{{ quoteDraft.execution?'实际成交价':priceFields[quoteDraft.field] }}</text><text class="strong">{{ quoteDraft.price }} {{ unit }}</text></view>
        <text class="small muted block">价格将带入{{ accountName || (priceAccount==='futures'?'U 本位合约':'现货') }}委托，提交时按本站当前盘口撮合。</text>
        <view v-if="priceAccount" class="quote-price-grid">
          <button class="btn buy" @click="applyQuote('buy')">{{ priceAccount==='futures'?'填入开多':'填入买单' }}</button>
          <button class="btn sell" @click="applyQuote('sell')">{{ priceAccount==='futures'?'填入开空':'填入卖单' }}</button>
        </view>
        <button v-else class="btn primary wide apply-order-price" @click="applyQuote()">填入委托价格</button>
      </template>
      <MarketAlertEditor v-if="menu==='alert'" v-model="alertForm" :source="alertSource" :symbol="symbol" :interval="frame" :zone="prefs.zone"
        :quotes="alertQuotes" :pickable="!!shown && !pen && !empty" @pick="pickAlert" @dismiss="menu=''" />
      <MarketDepth v-if="menu === 'depth'" :symbol="symbol" :base="baseUnit" :quote="unit"
        :initial="depthSource(feed, venue)" :venue="venue" :zone="prefs.zone"
        :allow-fill="accountAllowed && !depthDisabled && !cancelling && !profile?.user?.frozen" @fill="fromDepth" />
      <PositionRisk
        v-if="menu === 'risk' && riskActive"
        :info="riskData"
        :busy="riskBusy"
        :error="riskError"
        :fresh="riskFresh"
        :symbol="symbol"
        :base="baseUnit"
        :zone="prefs.zone"
        :page="riskPage"
        @retry="riskRetry"
        @select="selectRiskLot"
        @view-lot="viewCoveredLot"
        @next="nextRisk"
        @previous="previousRisk"
        @close-lot="prepareChartClose"
        @close-all="menu='closeAll'"
        @edit-margin="showMargin"
        @edit-exit="openExit"
        @plan-changed="refreshExit"
      />
      <PositionCloseAll v-if="menu==='closeAll' && riskAvailable" :owner="owner" @changed="refreshExit" @protect="menu='';emit('protect-remainder',$event)" />
      <template v-if="menu === 'margin' && marginContract && riskActive">
        <button class="chip" @click="menu = 'risk'">返回持仓风险</button>
        <PositionMargin :key="marginContract" :contract="marginContract" :owner="owner" @changed="refreshExit" />
      </template>
      <PositionExitEditor
        v-if="menu === 'exit' && exitForm && riskLot?.id === exitForm.contract && riskActive"
        :key="exitForm.contract + '/' + exitForm.strategy"
        :owner="owner"
        :draft="exitForm"
        :info="riskData"
        :symbol="baseUnit"
        :fresh="riskFresh && !riskError"
        @pick="pickExitPrice"
        @saved="exitSaved"
        @refresh="riskRetry"
      />
      <VolumeProfile v-if="menu==='volumeProfile' && profileRanges.length && pageVisible" :source="feed" :symbol="symbol" :base="baseUnit"
        :zone="prefs.zone" :frame="frame" :ranges="profileRanges" :can-quote="canQuote" @quote="quoteExecution" @refresh="openProfile" />
      <CandleTrades
        v-if="menu === 'executions' || (menu === 'ownExecutions' && accountActive)"
        :symbol="symbol"
        :source="feed"
        :frame="frame"
        :time="executionTime"
        :can-quote="canQuote" @quote="quoteExecution"
        :zone="prefs.zone"
        :base="baseUnit"
        :quote="unit"
        :account="menu === 'ownExecutions' ? account : ''"
        :side="menu === 'ownExecutions' ? executionSide : ''"
        :precision="priceDigits"
      />
      <template v-if="menu === 'ownRange' && accountActive">
        <text class="personal-help">{{ visibleDates }} · {{ accountName }}</text>
        <view v-for="m in rangeMarkers" :key="m.time" class="personal-candle">
          <text class="stamp">{{ chartClockLabel(m.time, prefs.zone, 'YYYY-MM-DD HH:mm:ss') }}</text>
          <button
            v-for="side in sidesOf(m)"
            :key="side"
            class="personal-entry"
            @click="openPersonalTape(m.time, side)"
          >
            <text :class="side === 'buy' ? 'up' : 'down'">{{
              side === 'buy' ? 'B 买入' : 'S 卖出'
            }}</text>
            <text
              >{{ m[side].trades }} 笔 · {{ formatTradeAmount(m[side].baseVolume) }} {{ baseUnit }}</text
            >
            <text>明细 ›</text>
          </button>
        </view>
        <text v-if="!rangeMarkers.length" class="personal-help">{{
          personalError || (personalState === 'loading' ? '正在读取…' : '可见 K 线内暂无本人成交')
        }}</text>
      </template>
      <template v-if="menu === 'ownOrders' && accountActive">
        <view class="personal-orders-head">
          <text>{{ accountName }} · {{ symbol }}</text>
          <button v-if="orderFilter" class="chart-link" @click="openOrders()">查看全部</button>
        </view>
        <text v-if="filteredLevel" class="personal-help"
          >{{ filteredLevel.side === 'buy' ? '买单' : '卖单' }}
          {{ formatTradeAmount(filteredLevel.price) }} {{ unit }} · {{ filteredLevel.orders }} 笔 ·
          剩余合计 {{ formatTradeAmount(filteredLevel.remaining) }} {{ baseUnit }}</text
        >
        <text v-if="pickedOrderPrice" class="personal-help amend-pick-help">拟改价 {{formatTradeAmount(pickedOrderPrice)}} {{unit}} · 选择普通委托</text>
        <button class="text-btn bulk-cancel-entry" @click="livePage('cancelOrders',{mode:account==='margin'?'margin:'+baseUnit:account,symbol:baseUnit})">批量撤单</button>
        <view v-for="r in listedOrders" :key="r.id" class="personal-entry personal-order">
          <view
            ><text class="strong" :class="r.side === 'buy' ? 'up' : 'down'">{{
              accountSide(r.side, r.intent, account)
            }}</text>
            <text> · {{ formatTradeAmount(r.price) }} {{ unit }}</text>
            <text class="personal-help"
              >剩余 {{ formatTradeAmount(r.remaining) }} / {{ formatTradeAmount(r.quantity) }}
              {{ baseUnit }}</text
            ></view
          >
          <view class="order-actions">
            <button v-if="r.iceberg_qty" class="chip" @click="editOrder(r)">冰山明细 ›</button>
            <button v-else-if="r.scaled_id" class="chip scaled-link" @click="editOrder(r)">分批 {{r.scaled_level}} ›</button>
            <button v-else-if="r.grid_id" class="chip grid-link" @click="editOrder(r)">网格 {{r.grid_cell}} ›</button>
            <button v-else-if="r.order_list_id" class="chip" @click="editOrder(r)">组合委托</button>
            <button v-else class="chip amend-order" :disabled="cancelling || !!profile?.user?.frozen" @click="editOrder(r)">{{ r.condition_id ? '条件减量' : '改单' }}</button>
            <button class="chip" :disabled="cancelling" @click="$emit('cancel-chart-order', r)">{{r.grid_id?'撤此格':'撤单'}}</button>
          </view>
        </view>
        <text v-if="!listedOrders.length" class="personal-help">暂无当前委托</text>
      </template>
      <template v-if="menu === 'frames'">
        <view class="choice-grid">
          <button
            v-for="f in availableFrames"
            :key="f[0]"
            :class="['choice', { active: frame === f[0] }]"
            @click="setFrame(f[0])"
          >
            {{ f[1] }}
          </button>
        </view>
      </template>
      <template v-if="menu === 'type'">
        <view class="choice-grid two">
          <button
            v-for="c in chartTypes"
            :key="c[0]"
            :class="['choice', { active: prefs.type === c[0] }]"
            @click="chooseType(c[0])"
          >
            {{ c[1] }}
          </button>
        </view>
        <button class="choice volume-choice zoom-area-option" :class="{active:prefs.zoomToArea}" :aria-pressed="prefs.zoomToArea"
          @click="prefs.zoomToArea = !prefs.zoomToArea">缩小时切换面积图 {{ prefs.zoomToArea ? '✓' : '' }}</button>
        <text class="date-help">每根间距缩至 3 像素时显示收盘价走势，放大至 4 像素时恢复所选蜡烛或美国线。</text>
      </template>
      <ZonePicker v-if="menu==='zones'" :model-value="zoneTarget==='session'?sessionZone:prefs.zone" :at="zoneReference"
        :quick-zone="zoneTarget==='chart' ? (prefs.zone==='UTC' ? localZone : 'UTC') : undefined" @choose="chooseZone" />
      <template v-if="menu === 'dates'">
        <button class="date-zone-link" @click="openZones('dates')"><text>图表时区</text><text>{{ zoneName(prefs.zone) }} ›</text></button>
        <text v-if="dateMode!=='bars'" class="sheet-label">日期区间的 K 线周期</text>
        <view v-if="dateMode!=='bars'" class="range-precision range-frame">
          <button :class="{active: !lockDateFrame}" :aria-pressed="!lockDateFrame" @click="lockDateFrame=false">自动选择</button>
          <button :class="{active: lockDateFrame}" :aria-pressed="lockDateFrame" @click="lockDateFrame=true">固定 {{ periodName[dateFrame] }}</button>
        </view>
        <text v-if="dateError && lockDateFrame && dateMode!=='bars'" class="down small block" role="alert">{{ dateError }}</text>
        <text class="sheet-label">最近</text>
        <view class="choice-grid four">
          <button v-for="r in recentPresets" :key="r[0]" class="choice" @click="setPreset(r[0])">
            {{ r[1] }}
          </button>
        </view>
        <text class="sheet-label spaced">日历区间 · {{ zoneName(prefs.zone) }}</text>
        <view class="choice-grid four">
          <button v-for="r in calendarPresets" :key="r[0]" class="choice" @click="setPreset(r[0])">
            {{ r[1] }}
          </button>
        </view>
        <view class="date-mode">
          <button :class="{ active: dateMode === 'range' }" @click="dateMode = 'range'">
            自定义区间
          </button>
          <button :class="{ active: dateMode === 'point' }" @click="dateMode = 'point'">
            定位到时间
          </button>
          <button :class="{ active: dateMode === 'calendar' }" @click="dateMode = 'calendar'">按日历周期</button>
          <button :class="{ active: dateMode === 'bars' }" @click="dateMode = 'bars'">按周期数</button>
          <button :class="{ active: dateMode === 'session' }" :aria-pressed="dateMode==='session'" @click="dateMode = 'session'">每日同一时段</button>
          <button :class="{ active: dateMode === 'lookback' }" :aria-pressed="dateMode==='lookback'" @click="dateMode = 'lookback'">按时长回看</button>
        </view>
        <template v-if="dateMode === 'range'">
          <view class="range-precision">
            <button :class="{ active: !timedRange }" @click="timedRange = false">按整日</button>
            <button :class="{ active: timedRange }" @click="timedRange = true">精确到时间</button>
          </view>
          <view class="date-fields">
            <DateField v-model="fromDay" label="开始日期" :max-day="today" />
            <DateField
              v-if="timedRange"
              v-model="fromClock"
              label="开始时间"
              mode="time"
              :seconds="true"
            />
            <DateField v-model="toDay" label="结束日期" :max-day="today" />
            <DateField v-if="timedRange" v-model="toClock" label="结束时间" mode="time" :seconds="true" />
          </view>
          <template v-if="timedRange">
            <ClockOccurrence v-model="fromFold" :day="fromDay" :clock="fromClock" :zone="prefs.zone" label="开始时间" />
            <ClockOccurrence v-model="toFold" :day="toDay" :clock="toClock" :zone="prefs.zone" label="结束时间" />
          </template>
        </template>
        <template v-else-if="dateMode === 'point'">
          <view class="range-precision point-format">
            <button :class="{ active: pointFormat === 'calendar' }" :aria-pressed="pointFormat === 'calendar'" @click="pointFormat = 'calendar'">日期时间</button>
            <button :class="{ active: pointFormat === 'timestamp' }" :aria-pressed="pointFormat === 'timestamp'" @click="pointFormat = 'timestamp'">粘贴时间戳</button>
          </view>
          <view v-if="pointFormat === 'timestamp'" class="point-timestamp">
            <view class="field"><input v-model="stampInput" type="text" maxlength="48" aria-label="成交时间戳" placeholder="输入 Unix 时间戳或带时区的日期" /></view>
            <text class="date-help">支持秒、毫秒、微秒、纳秒，以及带 Z 或时区偏移的 ISO 时间。图表精确到毫秒。</text>
            <text v-if="Number.isFinite(stampTime)" class="small numeric stamp-preview" aria-live="polite">{{ chartClockLabel(stampTime, prefs.zone, 'YYYY-MM-DD HH:mm:ss.SSS') }} · {{ zoneName(prefs.zone) }}</text>
          </view>
          <view v-else class="date-fields">
            <DateField v-model="pointDay" label="定位日期" :max-day="today" />
            <DateField v-model="pointClock" label="定位时间" mode="time" :seconds="frame === '1s'" />
          </view>
          <ClockOccurrence v-if="pointFormat==='calendar'" v-model="pointFold" :day="pointDay" :clock="pointClock" :zone="prefs.zone" label="定位时间" />
          <text class="sheet-label spaced">目标 K 线的屏幕位置</text>
          <view class="ratio-control point-placement">
            <text class="small">左 {{ pointPreview ?? prefs.pointPercent }}% · 右 {{ 100 - (pointPreview ?? prefs.pointPercent) }}%</text>
            <slider :value="prefs.pointPercent" :min="0" :max="100" :step="1" :block-size="18"
              activeColor="#b38a18" backgroundColor="#e5e8eb" aria-label="目标 K 线距左侧的百分比"
              @changing="pointPreview=$event.detail.value" @change="setPointPercent($event.detail.value)" />
            <view class="choice-grid three">
              <button v-for="n in [25,50,75]" :key="n" :class="['choice',{active:prefs.pointPercent===n}]"
                :aria-pressed="prefs.pointPercent===n" @click="setPointPercent(n)">左 {{ n }}%</button>
            </view>
          </view>
        </template>
        <view v-else-if="dateMode==='calendar'" class="calendar-selection">
          <view class="choice-grid calendar-units">
            <button v-for="(label,unit) in historicalPeriods" :key="unit"
              :class="['choice',{active:calendarUnit===unit}]" :aria-pressed="calendarUnit===unit"
              @click="calendarUnit=unit">按{{ label }}</button>
          </view>
          <DateField v-model="calendarDay" label="周期内任一天" :max-day="today" />
          <text v-if="calendarPreview" class="small calendar-preview">{{ calendarPreview.label }}</text>
        </view>
        <view v-else-if="dateMode==='session'" class="daily-session calendar-selection">
          <view class="range-precision session-zone" aria-label="时段时区">
            <button class="session-zone-more" @click="openZones('session')">时段时区 · {{ zoneName(sessionZone) }} ›</button>
            <button v-for="z in ['UTC','Asia/Shanghai']" :key="z" :class="{active:sessionZone===z}" :aria-pressed="sessionZone===z" @click="sessionZone=z">{{ zoneName(z) }}</button>
          </view>
          <DateField v-model="sessionDay" label="时段起始日期" :max-day="sessionToday" />
          <view class="date-fields">
            <DateField v-model="sessionFrom" label="时段开始" mode="time" :seconds="true" />
            <DateField v-model="sessionTo" label="时段结束" mode="time" :seconds="true" />
          </view>
          <ClockOccurrence v-model="sessionFromFold" :day="sessionDay" :clock="sessionFrom" :zone="sessionZone" label="时段开始" />
          <ClockOccurrence v-model="sessionToFold" :day="sessionCloseDay" :clock="sessionTo" :zone="sessionZone"
            :choices="sessionCloseChoices" :start-day="sessionDay" label="时段结束" />
          <text v-if="sessionPreview" class="small calendar-preview" aria-live="polite">{{ sessionPreview.label }}</text>
          <text class="date-help">结束时刻向后取到下一次出现，区间截至该时刻之前。</text>
          <SessionPresets :from-fold="sessionFromFold" :to-fold="sessionToFold" :from="sessionFrom" :to="sessionTo" :zone="sessionZone" :frame="lockDateFrame?sessionFrame:null" :allow-seconds="allowSeconds" @choose="chooseSession" />
        </view>
        <view v-else-if="dateMode === 'lookback'" class="calendar-selection">
          <label class="lookback-length">区间时长
            <input v-model="lookbackCount" type="number" maxlength="10" aria-label="回看时长" />
          </label>
          <view class="choice-grid lookback-units">
            <button v-for="[key,name] in lookbackUnits" :key="key" :class="['choice',{active:lookbackUnit===key}]"
              :aria-pressed="lookbackUnit===key" @click="lookbackUnit=key">{{ name }}</button>
          </view>
          <view class="range-precision">
            <button :class="{active:lookbackEdge==='now'}" :aria-pressed="lookbackEdge==='now'" @click="lookbackEdge='now'">截至现在</button>
            <button :class="{active:lookbackEdge==='end'}" :aria-pressed="lookbackEdge==='end'" @click="lookbackEdge='end'">指定截止时刻</button>
            <button :class="{active:lookbackEdge==='start'}" :aria-pressed="lookbackEdge==='start'" @click="lookbackEdge='start'">从指定时刻向后</button>
          </view>
          <view v-if="lookbackEdge!=='now'" class="date-fields">
            <DateField v-model="toDay" :label="lookbackEdge==='start'?'起点日期':'截止日期'" :max-day="today" />
            <DateField v-model="toClock" :label="lookbackEdge==='start'?'起点时刻':'截止时刻'" mode="time" :seconds="true" />
          </view>
          <ClockOccurrence v-if="lookbackEdge!=='now'" v-model="toFold" :day="toDay" :clock="toClock" :zone="prefs.zone" :label="lookbackEdge==='start'?'起点时刻':'截止时刻'" />
          <text v-if="lookbackPreview" class="small calendar-preview" aria-live="polite">{{ lookbackPreview.label }} · {{ zoneName(prefs.zone) }}</text>
          <text class="date-help">截止时刻是下一段的起点。查看后可按相同时长前后翻页。</text>
        </view>
        <view v-else class="bar-window">
          <view class="date-fields">
            <DateField v-model="pointDay" label="锚点日期" :max-day="today" />
            <DateField v-model="pointClock" label="锚点时间" mode="time" :seconds="frame==='1s'" />
          </view>
          <text class="sheet-label">窗口长度 · {{ periodName[frame] }}周期</text>
          <view class="field"><input v-model="windowCount" type="number" maxlength="4" aria-label="窗口周期数" placeholder="1–8192" /><text>个周期</text></view>
          <ClockOccurrence v-model="pointFold" :day="pointDay" :clock="pointClock" :zone="prefs.zone" label="锚点时间" />
          <text class="sheet-label">锚点所在位置</text>
          <view class="choice-grid four">
            <button v-for="c in windowPositions" :key="c[0]" :class="['choice',{active:!customPlacement && windowPosition===c[0]}]" :aria-pressed="!customPlacement && windowPosition===c[0]" @click="setWindowPlacement(c[0])">{{ c[1] }}</button>
            <button :class="['choice',{active:customPlacement}]" :aria-pressed="customPlacement" @click="customPlacement=true">自定比例</button>
          </view>
          <view v-if="customPlacement" class="custom-window-placement">
            <label class="window-percent-field">距左端 <input v-model="windowPercent" aria-label="窗口锚点百分比" type="number" maxlength="3" />%</label>
            <slider :value="validWindowPosition?windowPosition:50" :min="0" :max="100" :step="1" :block-size="18" activeColor="#b38a18" backgroundColor="#e5e8eb" aria-label="调整锚点在区间内的位置" @changing="windowPercent=String($event.detail.value)" @change="windowPercent=String($event.detail.value)" />
          </view>
          <text v-if="barPreview" class="small calendar-preview" aria-live="polite">{{ barPreview.label }}</text>
          <text class="date-help">按所选市场的 K 线周期划分，当前区间截止到现在，无成交的周期计入窗口长度。</text>
        </view>
        <text v-if="dateCoverage" class="calendar-coverage small numeric" aria-live="polite">{{ dateCoverage }}</text>
        <text class="date-help">
          {{ zoneName(dateMode==='session'?sessionZone:prefs.zone) }} ·
          {{
            dateMode === 'point' || dateMode === 'bars' || lockDateFrame ? '使用 ' + periodName[dateFrame] + '周期' : '按区间长度选择 K 线周期'
          }}
        </text>
        <text v-if="dateError && (!lockDateFrame || dateMode==='bars')" class="down small block" role="alert">{{ dateError }}</text>
        <button class="btn primary wide" @click="applyDates">查看行情</button>
        <SavedWindows :symbol="symbol" :source="feed" :frame="frame" :zone="prefs.zone" :visible="visible"
          :anchor-percent="prefs.anchor==='ratio'?prefs.anchorPercent:undefined" @open="restoreWindow" />
      </template>
      <template v-if="menu === 'studies'">
        <text class="sheet-label">主图叠加</text>
        <view class="choice-grid two">
          <button
            v-for="c in mainStudies"
            :key="c[0]"
            :class="['choice', { active: prefs.main === c[0] }]"
            @click="prefs.main = c[0]"
          >
            {{ c[1] }}
          </button>
        </view>
        <text class="sheet-label spaced">副图</text>
        <view class="choice-grid two">
          <button
            v-for="c in supportedSubs"
            :key="c[0]"
            :class="['choice', { active: effectiveSub === c[0] }]"
            @click="prefs.sub = c[0]"
          >
            {{ c[1] }}
          </button>
        </view>
        <button
          v-if="!isMark"
          :class="['choice', 'volume-choice', { active: prefs.volume }]"
          @click="prefs.volume = !prefs.volume"
        >
          成交量 VOL {{ prefs.volume ? '✓' : '' }}
        </button>
        <view v-if="activeStudies.length" class="study-parameters">
          <button
            v-for="name in activeStudies"
            :key="name"
            class="study-parameter"
            @click="openParameters(name)"
          >
            <text>{{ name }} 参数</text>
            <text class="parameter-summary">{{ prefs.parameters[name].join(' / ') }}　›</text>
          </button>
        </view>
        <button class="btn primary wide" @click="menu = ''">完成</button>
      </template>
      <StudyParameters
        v-if="menu === 'parameters'"
        :key="editStudy"
        :name="editStudy"
        :values="prefs.parameters[editStudy]"
        @apply="applyParameters"
      />
      <DrawingList v-if="menu==='drawingList'" :key="feed+symbol" :items="drawingItems" :symbol="symbol"
        :source-name="sourceName" :unit="unit" :zone="prefs.zone" :digits="priceDigits" :error="drawingMessage || storageMessage"
        :can-quote="canQuote" :can-alert="liveMode" @change="changeDrawing" @point="chooseDrawingPoint"/>
      <template v-if="menu === 'draw'">
        <text class="sheet-label">锚点吸附</text>
        <view class="drawing-modes"><button v-for="[key,label] in drawingModes" :key="key" class="choice"
          :class="{active:prefs.magnet===key}" :aria-pressed="prefs.magnet===key" @click="prefs.magnet=key">{{ label }}</button></view>
        <text class="date-help">{{ prefs.magnet==='strong_magnet' ? '锚点吸附到本根蜡烛最近的开、高、低或收盘价。' : prefs.magnet==='weak_magnet' ? '距蜡烛开、高、低或收盘价 8 像素以内时吸附。' : '按图上所点的实际价位放置锚点。' }}</text>
        <text class="sheet-label spaced">画线工具</text>
        <view class="choice-grid two">
          <button v-for="d in drawingTools" :key="d[0]" class="choice" @click="draw(d)">
            {{ d[1] }}
          </button>
        </view>
        <button class="choice drawing-list-open" @click="openDrawingList">管理本图画线 <text>{{ drawingItems.length }} 条 ›</text></button>
        <view class="draw-actions">
          <button class="choice" :disabled="!hasUnlockedDrawing && !pen" @click="undo">撤销上一条</button>
          <button class="choice" :disabled="!hasUnlockedDrawing" @click="menu = 'clear'">
            {{ drawingItems.some(r=>r.lock) ? '清空未锁画线' : '清空本交易对画线' }}
          </button>
        </view>
      </template>
      <template v-if="menu === 'clear'">
        <text class="date-help">将删除此行情来源下 {{ symbol }} 的 {{ drawingItems.filter(r=>!r.lock).length }} 条未锁画线。</text>
        <button class="btn primary wide" @click="clearDrawings">确认清空</button>
      </template>
      <template v-if="menu === 'scale'">
        <text class="sheet-label">时间轴缩放锚点</text>
        <view class="choice-grid four">
          <button
            v-for="item in zoomAnchors"
            :key="item[0]"
            :class="['choice', { active: prefs.anchor === item[0] }]"
            @click="prefs.anchor = item[0]"
          >
            {{ item[1] }}
          </button>
        </view>
        <view v-if="prefs.anchor==='ratio'" class="ratio-control">
          <text class="small">左 {{ ratioPreview ?? prefs.anchorPercent }}% · 右 {{ 100-(ratioPreview ?? prefs.anchorPercent) }}%</text>
          <view class="bar-density">
            <label class="window-percent-field">距左端
              <input v-model="ratioInput" aria-label="缩放锚点距左端百分比" type="number" maxlength="3"
                @confirm="applyRatio(parsedRatio)" />%
            </label>
            <button class="choice" :disabled="!Number.isInteger(parsedRatio)" @click="applyRatio(parsedRatio)">应用比例</button>
          </view>
          <slider :value="prefs.anchorPercent" :min="0" :max="100" :step="1" :block-size="18"
            activeColor="#b38a18" backgroundColor="#e5e8eb" aria-label="从左侧量起的缩放锚点百分比"
            @changing="ratioPreview=$event.detail.value" @change="applyRatio($event.detail.value)" />
          <view class="choice-grid three">
            <button v-for="n in [25,50,75]" :key="n" class="choice" @click="applyRatio(n)">左 {{ n }}%</button>
          </view>
        </view>
        <text v-if="prefs.anchor === 'candle'" class="date-help">
          {{
            visible.anchorTime
              ? '已固定 ' + chartClockLabel(visible.anchorTime, prefs.zone, 'YYYY-MM-DD HH:mm:ss')
              : '点选一根 K 线即可固定，未选中时围绕中心缩放。'
          }}
        </text>
        <view class="choice-grid two chart-pan">
          <button class="choice" aria-label="向较早日期平移" @click="menu='';send('pan',{factor:1})">向前平移</button>
          <button class="choice" aria-label="向较晚日期平移" @click="menu='';send('pan',{factor:-1})">向后平移</button>
        </view>
        <text class="sheet-label spaced">每次横向缩放 · {{ prefs.zoomStep }}%</text>
        <view class="choice-grid four zoom-steps">
          <button v-for="n in [10,25,50,100]" :key="n" class="choice" :class="{active:prefs.zoomStep===n}" :aria-pressed="prefs.zoomStep===n" @click="setZoomStep(n)">{{ n }}%</button>
        </view>
        <view class="bar-density">
          <label class="window-percent-field">自定步幅 <input v-model="zoomStepInput" aria-label="单次横向缩放百分比" type="number" maxlength="3" @confirm="setZoomStep(zoomStepInput)" />%</label>
          <button class="choice" :disabled="!timeZoomFactor(zoomStepInput,true)" @click="setZoomStep(zoomStepInput)">应用步幅</button>
        </view>
        <text class="sheet-label spaced density-label">
          横向比例{{ visible.barCapacity ? ' · 当前每屏约 ' + visible.barCapacity + ' 根' : '' }}
        </text>
        <view class="choice-grid four">
          <button
            v-for="count in [30, 60, 120, 240]"
            :key="count"
            class="choice"
            @click="setBarCount(count)"
          >
            {{ count }} 根
          </button>
        </view>
        <view v-if="barWidth > 0" class="bar-density">
          <text>每屏约</text>
          <input
            v-model="barInput"
            class="density-input"
            type="number"
            maxlength="5"
            aria-label="自定义每屏根数"
            :placeholder="minBars + '–' + barWidth"
            @confirm="applyDensity"
          />
          <text>根</text>
          <button class="choice" :disabled="!validDensity" @click="applyDensity">应用</button>
        </view>
        <text class="sheet-label spaced">价格刻度</text>
        <view class="choice-grid three">
          <button
            v-for="c in priceModes"
            :key="c[0]"
            :class="['choice', { active: prefs.scale === c[0] }]"
            @click="prefs.scale = c[0]"
          >
            {{ c[1] }}
          </button>
        </view>
        <text class="sheet-label spaced">价格轴位置</text>
        <view class="choice-grid two">
          <button :class="['choice', { active: prefs.axis === 'left' }]" @click="prefs.axis = 'left'">
            左侧
          </button>
          <button :class="['choice', { active: prefs.axis === 'right' }]" @click="prefs.axis = 'right'">
            右侧
          </button>
        </view>
        <text class="sheet-label spaced">价格轴方向</text>
        <view class="choice-grid two">
          <button class="choice" :class="{active:!prefs.reverse}" :aria-pressed="!prefs.reverse" @click="prefs.reverse=false">高价在上</button>
          <button class="choice" :class="{active:prefs.reverse}" :aria-pressed="prefs.reverse" @click="prefs.reverse=true">高价在下</button>
        </view>
        <button class="choice volume-choice countdown-option" :class="{active:prefs.countdown}" :aria-pressed="prefs.countdown"
          @click="prefs.countdown = !prefs.countdown">收盘倒计时 {{ prefs.countdown ? '✓' : '' }}</button>
        <text class="sheet-label spaced">纵向比例</text>
        <view class="choice-grid three">
          <button class="choice" @click="adjustY(0.78)">压缩</button>
          <button class="choice" @click="adjustY(1.3)">拉伸</button>
          <button class="choice" @click="autoScale">自动适配</button>
        </view>
        <text class="date-help"
          >＋、− 和拖动底部时间轴使用所选锚点。双指捏合或滚轮可在图中就地缩放。</text
        >
        <button class="btn primary wide" @click="menu = ''">完成</button>
      </template>
    </Sheet>
  </view>
</template>
<script setup>
import { validLiquidationPoint } from '../utils/liquidations.js'
import { conditionWindow, customEventWindow, eventDurations, eventUnits, eventRangePrefix } from '../utils/spotConditions.js'
import {validTrailChartPoint,sameTrailSeries,trailLocateLabel} from '../utils/spotTrailing.js'
import { referenceForFrame } from '../utils/orderTicket.js'
import { ref, shallowRef, computed, reactive, watch, onMounted, onBeforeUnmount } from 'vue'
import { registerChartBack, useChartVisibility } from './chart/navigation.js'
import Sheet from './Sheet.vue'
import Icon from './Icon.vue'
import MarketAlertEditor from './chart/MarketAlertEditor.vue'
import { alertPrice, validAlertReference, freshAlertDraft } from '../utils/priceAlerts.js'
import ChartSurface from './chart/ChartSurface.vue'
import DateField from './chart/DateField.vue'
import ZonePicker from './chart/ZonePicker.vue'
import ClockOccurrence from './chart/ClockOccurrence.vue'
import { clockFold, dayBoundary, repeatedClock, zoneOffsetLabel } from '../utils/chartTime.js'
import DrawingList from './chart/DrawingList.vue'
import { drawingModes, drawingLabel } from '../utils/chartDrawings.js'
import ConditionReduction from './platform/ConditionReduction.vue'
import SavedWindows from './chart/SavedWindows.vue'
import SessionPresets from './chart/SessionPresets.vue'
import {windowView} from '../utils/chartWindows.js'
import StudyParameters from './chart/StudyParameters.vue'
import TradeActivity from './chart/TradeActivity.vue'
import CandleTrades from './chart/CandleTrades.vue'
import VolumeProfile from './chart/VolumeProfile.vue'
import { executionOrigin } from '../utils/orderTicket.js'
import OrderAmend from './chart/OrderAmend.vue'
import MarketDepth from './chart/MarketDepth.vue'
import { depthSource } from '../utils/marketDepth.js'
import PositionRisk from './chart/PositionRisk.vue'
import PositionCloseAll from './platform/PositionCloseAll.vue'
import PositionMargin from './platform/PositionMargin.vue'
import PositionExitEditor from './chart/PositionExitEditor.vue'
import { exitDraft, trailingLevels, validExitChartPoint } from '../utils/positionExits.js'
import MarginRiskDetails from './platform/MarginRiskDetails.vue'
import {boundaryText,marginRiskLines} from '../utils/isolatedRisk.js'
import {useMarginAccount} from '../services/marginRisk.js'
import { ladderLines,ladderPlotHeight } from '../utils/exitLadder.js'
import { usePositionRisk } from '../services/positionRisk.js'
import { formatTradeAmount } from '../utils/tradeActivity.js'
import { savedStudies } from '../utils/studies.js'
import { num, qty, chartPct, tone } from '../utils/format.js'
import {
  DAY,
  periods,
  periodName,
  recentPresets,
  calendarPresets,
  historicalPeriods,
  calendarRange,
  parseChartPercent,
  dailySessionRange,
  sessionEndDay,
  sessionEndChoices,
  lookbackRange,
  lookbackUnits,
  barWindow,
  rangeStepLabels,
  rangeDateLabel,
  rangeCoverageLabel,
  adjacentRange,
  chartTypes,
  priceModes,
  zoomAnchors,
  timeZoomFactor,
  mainStudies,
  subStudies,
  drawingTools,
  elapsedLabel,
  zoneName,
  chartPreferenceKey,
  preferredChartZone,
  explicitChartZone,
  chartDate,
  chartClockLabel,
  dateInput,
  marketTimestamp,
  customRange,
  fixedRange,
  firstVisibleBar,
  bucketStart,
  nextBucket,
  timeForFrameChange,
  viewForSourceChange,
  candleForReadout,
  presetRange,
  candlePriceDigits
} from '../utils/chart.js'
import { candleMovement } from '../utils/tradeActivity.js'
import { drawingCandleTime, useChartHistory } from '../services/chartHistory.js'
import { useCandleClock } from '../services/candleClock.js'
import { candleCountdown } from '../utils/candleClock.js'
import { useAccountMarkers } from '../services/chartAccount.js'
import { workingLevels, accountSide, countAccountTrades, samePrice } from '../utils/accountChart.js'
import { candlePrices, fillReference, priceAtTick, priceFields, validOrigin } from '../utils/orderTicket.js'
import { liveMode, token, profile, request, refresh, livePage } from '../services/platform.js'
const emit = defineEmits(['cancel-chart-order', 'close-chart-position', 'protect-remainder', 'zone-change', 'depth-price', 'chart-price', 'condition-price'])
const props = defineProps({
  symbol: String,
  unit: { type: String, default: 'USDT' },
  derivative: Boolean,
  riskMark: Boolean,
  preferVenueTrades: Boolean,
  initialFeed: String,
  venue: { type: String, default: '' },
  account: String,
  priceAccount: String,
  conditionSide: String,
  owner: String,
  workingOrders: { type: Array, default: () => [] },
  accountRevision: { type: String, default: '0' },
  cancelling: Boolean,
  depthDisabled: Boolean,
  initialAlert: Object,
  initialReference: Object,
  initialZone: String,
  initialFill: Object
})
const storage = chartPreferenceKey
const defaults = {
  type: 'candle_solid',
  main: 'MA',
  sub: 'NONE',
  volume: true,
  scale: 'normal',
  axis: 'right',
  reverse: false,
  countdown: false,
  zoomToArea: false,
  magnet: 'normal',
  anchor: 'center',
  anchorPercent: 50,
  zoomStep: 25,
  pointPercent: 50,
  zone: 'Asia/Shanghai'
}
const stored = uni.getStorageSync(storage) || {}
const savedZone = preferredChartZone(stored)
const localZone = ref(explicitChartZone(stored.localZone) || (savedZone === 'UTC' ? 'Asia/Shanghai' : savedZone))
const prefs = reactive({ ...defaults })
for (const [name, choices] of Object.entries({
  type: chartTypes,
  main: mainStudies,
  sub: subStudies,
  scale: priceModes,
  magnet: drawingModes,
  anchor: zoomAnchors
})) {
  if (choices.some((x) => x[0] === stored[name])) prefs[name] = stored[name]
}
// Older debug builds persisted a temporary left-hand axis under 'axis'.
// The compact layout starts on the right and remembers a later explicit choice.
prefs.axis = stored.priceAxisSide === 'left' ? 'left' : 'right'
const receiptZone = explicitChartZone(props.initialZone)
let preserveSavedZone = !!receiptZone
prefs.zone = receiptZone || preferredChartZone(stored)
for (const key of ['volume', 'reverse', 'countdown', 'zoomToArea']) {
  if (typeof stored[key] === 'boolean') prefs[key] = stored[key]
}
if (Number.isInteger(stored.anchorPercent) && stored.anchorPercent >= 0 && stored.anchorPercent <= 100)
  prefs.anchorPercent = stored.anchorPercent
if (Number.isInteger(stored.pointPercent) && stored.pointPercent >= 0 && stored.pointPercent <= 100)
  prefs.pointPercent = stored.pointPercent
const pointPreview = ref(null)
if (timeZoomFactor(stored.zoomStep,true)) prefs.zoomStep=Number(stored.zoomStep)
const zoomStepInput=ref(String(prefs.zoomStep))
function setZoomStep(raw) {
  if (!timeZoomFactor(raw,true)) return
  prefs.zoomStep=Number(raw)
  zoomStepInput.value=String(prefs.zoomStep)
}
function setPointPercent(n) {
  if (Number.isInteger(n) && n >= 0 && n <= 100) prefs.pointPercent = n
  pointPreview.value = null
}
const ratioPreview = ref(null), ratioInput = ref(String(prefs.anchorPercent))
const parsedRatio = computed(() => parseChartPercent(ratioInput.value))
function applyRatio(n) {
  if (!Number.isInteger(n) || n < 0 || n > 100) return
  prefs.anchorPercent = n
  ratioInput.value = String(n)
  ratioPreview.value = null
}
prefs.parameters = savedStudies(stored.parameters)
onMounted(() => emit('zone-change', prefs.zone))
watch(() => prefs.zone, (zone) => {
  preserveSavedZone = false
  if (zone !== 'UTC') localZone.value = zone
  emit('zone-change', zone)
}, { flush: 'sync' })
watch(prefs, () => {
  try {
    // Opening a receipt can temporarily show its original zone. Persist a zone
    // change only after the customer actually selects one in this chart.
    const zone = preserveSavedZone ? preferredChartZone(uni.getStorageSync(storage)) : prefs.zone
    uni.setStorageSync(storage, { ...prefs, priceAxisSide: prefs.axis, zone, localZone: localZone.value })
  } catch {}
})
const defaultFeed = () => {
  if (props.venue && props.initialFeed === 'venue-' + props.venue) return props.initialFeed
  if (props.venue === 'perp' && ['venue-mark', 'venue-index'].includes(props.initialFeed)) return props.initialFeed
  if (props.venue === 'spot' && props.initialFeed === 'venue-margin-mark') return props.initialFeed
  return props.derivative ? 'mark' : props.venue === 'perp' ? 'venue-mark' : props.riskMark ? 'venue-margin-mark' : props.preferVenueTrades && props.venue === 'spot' ? 'venue-spot' : 'spot'
}
const initialQuote = fillReference(props.initialFill, props.symbol, props.venue) ||
  (validOrigin(props.initialReference,props.symbol?.replace(/USDT$/,'')) || validLiquidationPoint(props.initialReference,props.symbol) || validExitChartPoint(props.initialReference,props.symbol) || validTrailChartPoint(props.initialReference,props.symbol) ? props.initialReference :
    validAlertReference(props.initialAlert,props.symbol) ? props.initialAlert : null)
const startingQuote=initialQuote?.execution?{...initialQuote,eventKind:'source-trade',eventTime:initialQuote.execution.atMs}:
  initialQuote?.drawing?{...initialQuote,eventKind:'drawing',eventTime:initialQuote.drawing.atMs,
    label:'原取价 · '+drawingLabel(initialQuote.drawing.tool)+' '+'ABC'[initialQuote.drawing.point]}:initialQuote
// Keep the viewport while a live extreme advances or the selected book level changes.
const displayedQuote=computed(previous=>{
  const q=props.initialReference
  if(startingQuote?.eventKind==='spot-trailing'){
    const last=previous || startingQuote
    return sameTrailSeries(last,q,props.symbol)?q:last
  }
  return startingQuote?.eventKind==='pricing' && q?.eventKind==='pricing' && q.source===startingQuote.source &&
    q.eventTime===startingQuote.eventTime && validOrigin(q,props.symbol?.replace(/USDT$/,'')) ? q : startingQuote
})
const frame = ref(startingQuote?.interval || (['venue-mark','venue-margin-mark','venue-index'].includes(defaultFeed()) ? '1m' : '1h')),
  feed = ref(startingQuote?.source || defaultFeed()),
  view = ref(startingQuote ? { kind:'point',time:startingQuote.openTime,inspectAt:startingQuote.eventTime || startingQuote.openTime,
    label:chartClockLabel(startingQuote.openTime,prefs.zone,'YYYY-MM-DD HH:mm:ss') } : { kind: 'latest' }),
  full = ref(false),
  menu = ref('')
watch([menu, () => prefs.anchor], () => {
  ratioPreview.value = null
  ratioInput.value = String(prefs.anchorPercent)
})
const shortFrames = ['1m', '15m', '1h', '4h', '1d']
const isVenue = computed(() => feed.value.startsWith('venue-'))
const isMark = computed(() => ['venue-mark','venue-margin-mark','venue-index','mark','mark-archive'].includes(feed.value))
const allowSeconds = computed(() => feed.value !== 'mark' && feed.value !== 'mark-archive')
const baseUnit = computed(() =>
  props.symbol?.endsWith(props.unit) ? props.symbol.slice(0, -props.unit.length) : props.symbol
)
const externalMarks = [
  ['mark', '公开标记价'],
  ['mark-archive', '标记价归档']
]
const feeds = computed(() => {
  if (props.derivative) return externalMarks
  if (!props.venue) return []
  const options = [
    ['spot', '公开参考'],
    ['venue-' + props.venue, '站内成交']
  ]
  if (props.venue === 'perp') options.unshift(['venue-mark', '合约标记价'], ['venue-index', '永续指数价'])
  else if (props.riskMark || props.initialAlert?.source==='venue-margin-mark') options.unshift(['venue-margin-mark', '逐仓参考价'])
  if (props.venue === 'perp') options.push(...externalMarks)
  return options
})
const sourceName = computed(
  () =>
    ({
      'venue-perp': '本站合约成交',
      'venue-spot': '本站现货成交',
      'venue-mark': info.value.asOf && info.value.asOf <= info.value.reference?.legacyThroughMs ? '历史风控标记价（取自现货）' : info.value.reference?.source==='bitget-mexc-usdt-v1'?'双源标记价 · Bitget / MEXC':info.value.reference?.source==='bitget-usdt-futures'?'Bitget 永续标记价 · 隔离联调':'本站合约风控标记价',
      'venue-index': info.value.reference?.source==='bitget-mexc-usdt-v1'?'双源指数价 · Bitget / MEXC':info.value.reference?.source==='bitget-usdt-futures'?'Bitget 永续指数价 · 隔离联调':'本站采纳的永续指数价',
      'venue-margin-mark': '本站逐仓现货参考价',
      mark: 'Binance 合约标记价',
      'mark-archive': ['3d', '1w', '1M'].includes(frame.value)
        ? 'Binance 标记价历史归档 · UTC 日线合成'
        : 'Binance 标记价历史归档',
      spot: 'Binance 现货'
    })[feed.value]
)
const feedLabel = computed(() => feed.value === 'spot' ? '币安现货' : feeds.value.find(([id]) => id === feed.value)?.[1] || sourceName.value)
const availableFrames = computed(() => periods.filter((r) => allowSeconds.value || r[0] !== '1s'))
const volumeOn = computed(() => prefs.volume && !isMark.value)
const supportedSubs = computed(() => subStudies.filter((r) => !isMark.value || r[0] !== 'OBV'))
const effectiveSub = computed(() =>
  supportedSubs.value.some((c) => c[0] === prefs.sub) ? prefs.sub : 'NONE'
)
const activeStudies = computed(() =>
  [prefs.main, effectiveSub.value, volumeOn.value ? 'VOL' : 'NONE'].filter((n) => n !== 'NONE')
)
const editStudy = ref('')
function openParameters(name) {
  editStudy.value = name
  menu.value = 'parameters'
}
function closeMenu() {
  if (menu.value === 'zones') { menu.value = zoneTarget.value === 'chart' ? '' : 'dates'; return }
  if (menu.value === 'amend') {
    amendOriginal.value = null
    pickedOrderPrice.value = ''
    menu.value = 'ownOrders'
    return
  }
  if(menu.value==='exit'){exitForm.value=null;menu.value='risk';return}
  if(menu.value==='margin'){marginContract.value='';menu.value='risk';return}
  if(menu.value==='closeAll'){menu.value=riskActive.value?'risk':'';return}
  menu.value = menu.value === 'parameters' ? 'studies' : ''
}
function applyParameters(values) {
  prefs.parameters = { ...prefs.parameters, [editStudy.value]: values }
  closeMenu()
}
const personalOn = ref(false),
  pageVisible = useChartVisibility()
const accountName = computed(
  () => ({ spot: '现货', margin: '逐仓杠杆', futures: 'U 本位合约' })[props.account]
)
const accountAllowed = computed(
  () => !!(accountName.value && props.owner && token.value && profile.value?.user?.id === props.owner)
)
const ticketAllowed=computed(()=>accountAllowed.value || (((props.priceAccount==='spot' && props.venue==='spot') || (props.priceAccount==='futures' && props.venue==='perp')) && props.owner && token.value && profile.value?.user?.id===props.owner))
const accountActive = computed(
  () =>
    personalOn.value && pageVisible.value && accountAllowed.value && feed.value === 'venue-' + props.venue
)
const riskOn = ref(false),
  riskFit = ref('all')
const riskAvailable = computed(
  () =>
    riskOn.value &&
    accountAllowed.value &&
    props.account === 'futures' &&
    ['venue-mark', 'venue-perp'].includes(feed.value)
)
const riskActive = computed(() => riskAvailable.value && pageVisible.value)
const isolatedOn=ref(false),isolatedFit=ref(true)
const isolatedVisible=computed(()=>isolatedOn.value && accountAllowed.value && props.account==='margin' && pageVisible.value && feed.value==='venue-margin-mark')
const {account:isolatedMargin,fresh:isolatedFresh}=useMarginAccount(baseUnit,computed(()=>props.account==='margin' ? props.owner : ''),isolatedVisible)
const isolatedActive=computed(()=>isolatedOn.value && !!isolatedMargin.value && pageVisible.value && feed.value==='venue-margin-mark')
function toggleIsolated(){
  if(!isolatedOn.value && feed.value!=='venue-margin-mark') pickFeed('venue-margin-mark')
  isolatedOn.value=!isolatedOn.value
  isolatedFit.value=true
}
watch([token,()=>props.owner,()=>props.symbol,()=>props.account],()=>{isolatedOn.value=false},{flush:'sync'})
watch(isolatedActive,active=>{if(!active && menu.value==='isolatedRisk')menu.value=''},{flush:'sync'})
const riskContext = computed(() =>
  riskActive.value ? { owner: props.owner, symbol: props.symbol } : null
)
const {
  snapshot: riskData,
  error: riskError,
  busy: riskBusy,
  fresh: riskFresh,
  page: riskPage,
  retry: riskRetry,
  next: nextRisk,
  previous: previousRisk,
  selectContract, select: selectRiskLot
} = usePositionRisk(
  riskContext,
  computed(() => props.accountRevision),
  { request, refresh, token }
)
const riskLot = computed(() => riskData.value?.selected)
const marginContract=ref('')
function showMargin(id) {
  if (id !== riskLot.value?.id || !riskActive.value) return
  marginContract.value=id
  menu.value='margin'
}
const exitForm = ref(null),
  exitPick = ref(null)
const alertPick=ref(0),alertForm=ref(freshAlertDraft())
const quoteDraft = ref(null), orderPick=ref(0)
const currentExit = computed(() =>
  riskData.value?.exitContract === riskLot.value?.id ? riskData.value?.exitPlan : null
)
const currentTrail = computed(() =>
  riskData.value?.exitContract === riskLot.value?.id ? riskData.value?.trailingPlan : null
)
const currentLadder = computed(() => riskData.value?.exitContract === riskLot.value?.id ? riskData.value?.exitLadder?.levels : null)
const hasArmedExit = computed(() => !!currentLadder.value?.length || currentExit.value?.state === 'armed' || currentTrail.value?.state === 'armed')
watch(
  hasArmedExit,
  (armed) => {
    if (!armed && riskFit.value === 'exits') riskFit.value = 'market'
  }
)
function openExit(strategy = 'fixed') {
  const lot = riskLot.value
  if (!riskActive.value || !lot || riskData.value?.exitContract !== lot.id) return
  if (pen.value) cancelDrawing()
  exitPick.value = null
  exitForm.value = exitDraft(lot, strategy === 'trailing' ? currentTrail.value : currentExit.value,
    feed.value === 'venue-perp' ? 'contract' : 'mark', strategy)
  menu.value = 'exit'
}
function pickExitPrice(field) {
  if (!exitForm.value || !(exitForm.value.strategy === 'trailing' ? field === 'activation' : ['takeProfit','stopLoss'].includes(field))) return
  exitPick.value = { id: ++serial, field }
  menu.value = ''
}
function endExitPick() {
  exitPick.value = null
  if (exitForm.value?.contract === riskLot.value?.id && exitForm.value) menu.value = 'exit'
}
function refreshExit() {
  riskRetry()
  refresh(false)
}
function exitSaved(contract) {
  if (!riskActive.value || riskLot.value?.id !== contract) return
  exitForm.value = null
  menu.value = 'risk'
  refreshExit()
}
watch(
  [riskActive, feed, () => riskLot.value?.id],
  () => {
    exitPick.value = null
    exitForm.value = null
    if (menu.value === 'exit') menu.value = riskActive.value ? 'risk' : ''
  },
  { flush: 'sync' }
)
watch(menu, (m) => {
  if (m && m !== 'exit') exitPick.value = null
})
function toggleRisk() {
  if (!riskOn.value && !['venue-mark', 'venue-perp'].includes(feed.value)) pickFeed('venue-mark')
  riskOn.value = !riskOn.value
  if (riskOn.value) riskFit.value = 'all'
}
const requestedExit=ref(null)
function configureExit(contract,strategy='fixed'){
  if(!contract||!accountAllowed.value||props.account!=='futures')return
  if(!['venue-mark','venue-perp'].includes(feed.value))pickFeed('venue-mark')
  riskOn.value=true;menu.value='risk';requestedExit.value={contract,strategy}
  selectContract(contract)
}
function viewCoveredLot(plan) {
  if (!riskActive.value || plan.owner !== props.owner || plan.symbol + 'USDT' !== props.symbol ||
      !plan.coverage || plan.state !== 'armed') return
  requestedExit.value = {contract: plan.contract, strategy: plan.strategy, plan: plan.id}
  selectContract(plan.contract)
}
watch([riskData,requestedExit],()=>{
  const target = requestedExit.value
  if (menu.value !== 'risk' || !target || riskData.value?.exitContract !== target.contract) return
  requestedExit.value = null
  if (riskLot.value?.id !== target.contract) return
  if (target.plan) {
    const current = target.strategy === 'trailing' ? currentTrail.value : currentExit.value
    if (current?.id !== target.plan || current.state !== 'armed') return
    pickFeed(current.workingType === 'mark' ? 'venue-mark' : 'venue-perp')
    latest()
    riskFit.value = 'exits'
  } else openExit(target.strategy)
})
watch(menu,m=>{if(m!=='risk')requestedExit.value=null})
const conditionPick=ref(null)
function pickConditionPrice(field){
  if(!accountAllowed.value || !['spot','perp'].includes(props.venue) || !props.conditionSide || !(['takeProfit','stopLoss'].includes(field.key) || (props.venue==='perp' && field.key==='openCondition' && field.field==='trigger')) || !['price','trigger'].includes(field.field))return
  if(pen.value)cancelDrawing()
  const source=props.venue==='spot'?'venue-spot':field.source
  if(props.venue==='perp' && !['venue-mark','venue-perp'].includes(source))return
  if(feed.value!==source)pickFeed(source)
  menu.value=''
  orderPick.value=0;alertPick.value=0
  conditionPick.value={...field, id:++serial,owner:props.owner,side:props.conditionSide}
}
function finishConditionPick(price){
  const picked=conditionPick.value
  conditionPick.value=null
  if(picked && picked.owner===props.owner && picked.side===props.conditionSide)emit('condition-price',{...picked,price})
}
watch([()=>props.owner,()=>props.conditionSide,()=>props.symbol,token,feed,frame,pageVisible],()=>{conditionPick.value=null},{flush:'sync'})
watch(menu,m=>{if(m)conditionPick.value=null})
defineExpose({configureExit,pickConditionPrice})
function prepareChartClose(lot) {
  const current = riskLot.value
  if (
    !riskActive.value ||
    !riskFresh.value ||
    riskError.value ||
    lot.id !== current?.id ||
    riskData.value?.frozen ||
    !current.valuation ||
    current.valuation.ownTriggered ||
    current.valuation.pairedTriggered ||
    current.closeable === '0'
  )
    return
  menu.value = ''
  full.value = false
  emit('close-chart-position', { ...current, symbol: baseUnit.value })
}
watch([riskActive, () => props.symbol], ([active, symbol], [, previousSymbol]) => {
  if (['risk','margin'].includes(menu.value) && (!active || symbol !== previousSymbol)) {
    menu.value = ''
    marginContract.value=''
  }
}, {flush:'sync'})
watch(
  [token, () => props.owner, () => props.account],
  () => {
    personalOn.value = false
    riskOn.value = false
    if (menu.value === 'closeAll') menu.value = ''
  },
  { flush: 'sync' }
)
function togglePersonal() {
  if (!personalOn.value) pickFeed('venue-' + props.venue)
  personalOn.value = !personalOn.value
}
const profileRanges=shallowRef([])
function openProfile(){
  if(!['venue-spot','venue-perp'].includes(feed.value))return
  const now=Date.now(), frameId=frame.value
  const candle=shown.value?.[0] ?? bucketStart(now,frameId)
  const ranges=[{id:'candle',label:'当前 K 线',from:candle,to:Math.min(now,nextBucket(candle,frameId)-1)}]
  if(visible.value.count && Number.isSafeInteger(visible.value.from) && Number.isSafeInteger(visible.value.to)){
    ranges.push({id:'visible',label:'屏幕可见区间',from:visible.value.from,to:Math.min(now,nextBucket(visible.value.to,frameId)-1)})
  }
  if(view.value.kind==='range')ranges.push({id:'dates',label:'所选日期区间',from:view.value.start,to:Math.min(now,view.value.end)})
  profileRanges.value=ranges.filter(r=>Number.isSafeInteger(r.from) && Number.isSafeInteger(r.to) && r.to>=r.from)
  if(profileRanges.value.length)menu.value='volumeProfile'
}
watch([feed,frame,()=>props.symbol,()=>props.owner,token],()=>{
  if(menu.value==='volumeProfile')menu.value=''
  profileRanges.value=[]
})
const executionTime = ref(0)
function openExecutions() {
  if (!shown.value) return
  executionTime.value = shown.value[0]
  menu.value = 'executions'
}
const settings = computed(() => ({
  ...prefs,
  volume: volumeOn.value,
  rangeActivity: menu.value === 'stats' && !isMark.value,
  accountMarks: accountActive.value,
  positionLines: riskActive.value || isolatedActive.value,
  exitPicker: riskActive.value ? exitPick.value?.id || 0 : 0,
  conditionPicker: conditionPick.value?.id || 0,
  orderPicker: orderPick.value, alertPicker:alertPick.value,
  orderReference: referenceForFrame(displayedQuote.value,feed.value,frame.value),
  sub: effectiveSub.value,
  unit: props.unit
}))
const {
  seed,
  tail,
  addition,
  recent,
  state,
  info,
  transport,
  error,
  restricted,
  busy,
  page,
  retry,
  resync,
  adjacent
} = useChartHistory(
  computed(() => props.symbol),
  frame,
  feed,
  view
)
const tool = ref(null),
  focus = ref(null),
  visible = ref({}),
  pen = ref(''),
  drawingItems = shallowRef([]),
  storageMessage = ref(''),
  drawingMessage = ref(''),
  drawingRequest = shallowRef(null),
  drawStep = ref('')
let serial = 0
const clockVisible = computed(() => !!(prefs.countdown && pageVisible.value && view.value.kind === 'latest' &&
  seed.value?.remote && visible.value.version === seed.value.version && visible.value.clockAnchor &&
  state.value === 'ready' && !error.value && !restricted.value && ['live', 'trades'].includes(info.value.status)))
const clockTime = useCandleClock(clockVisible)
const remainingCandle = computed(() => clockVisible.value ? candleCountdown(visible.value.to, frame.value, clockTime.value) : '')
const clockStyle = computed(() => {
  const p = visible.value.clockAnchor
  if (!p) return null
  return p.left != null ? { top: p.top + 'px', left: p.left + 'px' } : { top: p.top + 'px', right: p.right + 'px' }
})
const titles = {
  tools:'图表工具',
  sources:'行情来源',
  stats:'区间统计',
  activity:'本根成交明细',
  eventRanges:'选择复盘区间',
  alert:'行情提醒',
  quote: '从 K 线取价',
  depth: '市场深度',
  amend: '修改限价委托',
  risk: '合约持仓风险',
  isolatedRisk: '逐仓风险与自动补仓',
  closeAll: '市价全部平仓',
  margin: '调整逐仓保证金',
  exit: '持仓止盈止损',
  volumeProfile: '成交量分布',
  executions: '逐笔成交',
  ownRange: '区间内我的成交',
  ownExecutions: '我的成交明细',
  ownOrders: '我的当前委托',
  frames: 'K 线周期',
  type: '图表样式',
  dates: '查看历史行情',
  zones: '选择时区',
  studies: '技术指标',
  draw: '画线工具',
  drawingList: '本图画线',
  clear: '清空画线',
  scale: '坐标与缩放'
}
const kindLabel = computed(() => prefs.zoomToArea && visible.value.version === seed.value?.version && visible.value.autoArea
  ? '面积线 · 缩放' : chartTypes.find((x) => x[0] === prefs.type)?.[1] || '蜡烛图')
const scaleLabel = computed(() => (priceModes.find((x) => x[0] === prefs.scale)?.[1] || '线性') + (prefs.reverse ? ' · 反向' : ''))
const empty = computed(() => !seed.value?.rows?.length)
const fixedBars = computed(() => {
  const data = seed.value, current = view.value
  if (!current.fixedFrame || !data || data.frame !== frame.value ||
    data.view.start !== current.start || data.view.end !== current.end) return {count:0}
  const first = firstVisibleBar(data.rows, current, data.frame)
  if (first < 0) return {count:0}
  return {count:data.rows.length-first,first:data.rows[first][0],last:data.rows[data.rows.length-1][0]}
})
const statusText = computed(() => {
  if (error.value) return error.value
  if (state.value !== 'ready') return { cached: '历史快照', loading: '加载中' }[state.value] || '暂无数据'
  if (view.value.kind === 'point' && visible.value.inspection)
    return chartClockLabel(visible.value.inspection.row[0], prefs.zone, 'YYYY-MM-DD HH:mm:ss')
  if (view.value.kind === 'point' && view.value.stampInput) return '成交时间定位'
  if (view.value.kind === 'point') return chartClockLabel(view.value.time, prefs.zone, frame.value === '1s' ? 'YYYY-MM-DD HH:mm:ss' : 'YYYY-MM-DD HH:mm')
  if (view.value.kind !== 'latest') return view.value.label
  if (feed.value === 'mark-archive') return '已发布历史'
  return { delayed: '行情延迟', trades: '最新成交' }[info.value.status] || '最新行情'
})
const deliveryLabel = computed(
  () =>
    ({
      ledger: '站内实时推送',
      'exchange-ws': '实时推送',
      'upstream-http': '定时行情推送',
      connecting: '连接推送中',
      fallback: '定时查询'
    })[transport.value] || ''
)
const timeLabel = computed(() =>
  info.value.status === 'snapshotOpen'
    ? '快照末根开盘'
    : view.value.kind === 'point'
      ? '已载数据截至'
      : ['venue-mark','venue-margin-mark','venue-index'].includes(feed.value)
        ? '最近采样'
        : feed.value === 'mark-archive'
          ? '归档截至'
          : isVenue.value
            ? '末笔成交'
            : '行情截至'
)
const inspection = computed(() => visible.value.inspection)
const accountContext = computed(() => {
  const s = seed.value
  return accountActive.value &&
    s?.source === feed.value &&
    s.symbol === props.symbol &&
    s.frame === frame.value
    ? {
        account: props.account,
        owner: props.owner,
        source: s.source,
        symbol: s.symbol,
        interval: s.frame,
        version: s.version
      }
    : null
})
const accountWindow = shallowRef(null)
watch(
  accountActive,
  (active) => {
    if (!active) accountWindow.value = null
  },
  { flush: 'sync' }
)
const visibleTimes = computed(() =>
  accountWindow.value && accountWindow.value.version === seed.value?.version
    ? accountWindow.value.times
    : []
)
const accountTimes = computed(() => {
  const selected = inspection.value?.row[0],
    times = visibleTimes.value
  return selected != null && !times.includes(selected)
    ? [...times, selected].sort((a, b) => a - b)
    : times
})
const {
  markers: personalMarkers,
  state: personalState,
  error: personalError,
  retry: retryPersonal
} = useAccountMarkers(
  accountContext,
  accountTimes,
  computed(() => props.accountRevision),
  { request, refresh, token }
)
const fitOrders = ref(false),
  amendOriginal = shallowRef(null),
  pickedOrderPrice = ref(''),
  orderEpoch = ref(1)
const currentAmendOrder = computed(() => props.workingOrders.find(row => row.id === amendOriginal.value?.id))
watch(
  [token, accountActive, () => props.owner, () => props.account, () => props.accountRevision, () => props.symbol, feed, frame],
  () => { orderEpoch.value++ },
  { flush: 'sync' }
)
const levels = computed(() => workingLevels(props.workingOrders))
const positionLines = computed(() => {
  if(isolatedActive.value) return marginRiskLines(isolatedMargin.value,baseUnit.value,isolatedFresh.value)
  const lot = riskLot.value
  if (!riskActive.value || riskError.value || !lot) return []
  return [
    { kind: 'entry', label: lot.side === 'long' ? '多仓开仓' : '空仓开仓', price: lot.entry },
    { kind: 'own', label: '本仓强平', price: lot.ownTrigger },
    { kind: 'paired', label: '配对结算', price: lot.pairedTrigger },
    { kind: 'mark', label: '标记价', price: riskFresh.value ? riskData.value.mark.price : null },
    ...trailingLevels(currentTrail.value),
    ...ladderLines(currentLadder.value),
    ...['takeProfit', 'stopLoss'].flatMap((kind) => {
      const plan = currentExit.value,
        l = plan?.[kind]
      return plan?.state === 'armed' && l
        ? [
            {
              kind,
              label:
                (kind === 'takeProfit' ? '止盈' : '止损') +
                (plan.workingType === 'mark' ? '·标记' : '·成交'),
              price: l.trigger
            }
          ]
        : []
    })
  ].filter((l) => l.price != null)
})
// Reserve only the vertical space needed by the visible protection labels.
const ladderPlotStyle = computed(() => {
  if (full.value || !riskActive.value || !currentLadder.value?.length || view.value.kind !== 'latest' ||
      visible.value.atLatest === false || riskFit.value === 'market') return {}
  return {minHeight:ladderPlotHeight(positionLines.value.length,volumeOn.value,effectiveSub.value !== 'NONE')+'px'}
})
const personalPacket = computed(() => {
  const s = seed.value,
    owned = accountContext.value
  if (!s || s.source !== feed.value || s.symbol !== props.symbol || (!owned && !riskActive.value && !isolatedActive.value))
    return { enabled: false }
  return {
    enabled: true,
    version: s.version,
    source: s.source,
    markers: owned ? personalMarkers.value : [],
    levels: owned ? levels.value : [],
    orderEpoch: orderEpoch.value,
    fitOrders: !!owned && fitOrders.value,
    positions: positionLines.value,
    fitPosition: isolatedActive.value ? isolatedFit.value : riskActive.value && riskFit.value !== 'market',
    fitExits: riskFit.value === 'exits'
  }
})
const rangeMarkers = computed(() => {
  const times = new Set(visibleTimes.value)
  return personalMarkers.value.filter((m) => times.has(m.time)).sort((a, b) => b.time - a.time)
})
const sidesOf = (m) => ['buy', 'sell'].filter((s) => m[s])
const visibleMarkerCount = computed(() => countAccountTrades(rangeMarkers.value))
const pinnedMarker = computed(() =>
  personalMarkers.value.find((m) => m.time === inspection.value?.row[0])
)
const executionSide = ref(''),
  orderFilter = ref(null)
const listedOrders = computed(() =>
  props.workingOrders.filter(
    (r) =>
      !orderFilter.value ||
      (r.side === orderFilter.value.side && samePrice(r.price, orderFilter.value.price))
  )
)
function toggleOrderFit() {
  if (view.value.kind !== 'latest' || visible.value.atLatest === false) {
    latest()
    fitOrders.value = true
  } else fitOrders.value = !fitOrders.value
}
function editOrder(row) {
  if (!accountActive.value || row.uid !== props.owner || row.kind !== 'limit') return
  if (row.iceberg_qty) {
    livePage('orders',{section:'orders',order:row.id})
    return
  }
  if (row.scaled_id) {
    livePage('scaled',{order:row.scaled_id})
    return
  }
  if (row.grid_id) {
    livePage('grid',{order:row.grid_id})
    return
  }
  if (row.order_list_id) {
    livePage('orders', { section: 'orderLists', order: row.id })
    return
  }
  amendOriginal.value = { ...row }
  menu.value = 'amend'
}
function openOrders(filter = null, picked = '') {
  orderFilter.value = filter
  pickedOrderPrice.value = listedOrders.value.some(r=>!r.condition_id && !r.order_list_id && !r.grid_id && !r.scaled_id && !r.iceberg_qty) ? picked : ''
  menu.value = 'ownOrders'
}
const filteredLevel = computed(
  () =>
    orderFilter.value &&
    levels.value.find(
      (l) => l.side === orderFilter.value.side && samePrice(l.price, orderFilter.value.price)
    )
)
function openPersonalTape(time, side) {
  const summary = personalMarkers.value.find((m) => m.time === time)?.[side]
  if (!accountActive.value || !summary) return
  if (inspection.value?.row[0] !== time) send('inspect', { time })
  executionTime.value = time
  executionSide.value = side
  menu.value = 'ownExecutions'
}
watch([accountActive, () => props.symbol, () => props.owner, () => props.account, token, frame], () => {
  amendOriginal.value = null
  pickedOrderPrice.value = ''
  fitOrders.value = false
  if (['ownRange', 'ownExecutions', 'ownOrders', 'amend'].includes(menu.value)) menu.value = ''
  executionSide.value = ''
  orderFilter.value = null
})
const shown = computed(() =>
  candleForReadout(
    seed.value?.rows || [],
    focus.value,
    visible.value,
    view.value,
    frame.value,
    recent.value
  )
)
const alertSource=computed(()=>feed.value==='mark-archive'?'mark':feed.value)
const alertQuotes=computed(()=>shown.value ? ['open','high','low','close'].map((field,i)=>({field,price:alertPrice(shown.value[i+1])})).filter(q=>q.price):[])
function openAlert(){alertPick.value=0;alertForm.value=freshAlertDraft(alertPrice(shown.value?.[4]));menu.value='alert'}
function pickAlert(){if(shown.value){alertPick.value=++serial;menu.value=''}}
function endAlertPick(){alertPick.value=0;menu.value='alert'}
watch([feed,frame,token,()=>props.symbol],()=>{alertPick.value=0;if(menu.value==='alert')menu.value=''})
watch(menu,m=>{if(m)alertPick.value=0})
const priceDigits = computed(() =>
  Math.max(visible.value.priceDigits || 0, candlePriceDigits(shown.value, props.unit, feed.value))
)
const formatPrice = (v) => num(v, priceDigits.value)
const ruler = computed(() => visible.value.ruler)
const rulerCollapsed = ref(false)
watch(() => ruler.value?.id, () => { rulerCollapsed.value = false })
const rulerPoints = computed(() => {
  if (!ruler.value) return []
  const { start, end, startTime, endTime } = ruler.value
  const pattern = frame.value === '1s' || startTime % 60000 || endTime % 60000
    ? 'YYYY-MM-DD HH:mm:ss' : 'YYYY-MM-DD HH:mm'
  return [
    { name: 'A', date: chartClockLabel(startTime, prefs.zone, pattern), price: start },
    { name: 'B', date: chartClockLabel(endTime, prefs.zone, pattern), price: end }
  ]
})
const canQuote = computed(
  () =>
    pageVisible.value &&
    ticketAllowed.value &&
    !props.cancelling &&
    !profile.value?.user?.frozen &&
    !profile.value?.user?.banned &&
    seed.value?.source === feed.value &&
    seed.value.symbol === props.symbol &&
    seed.value.frame === frame.value &&
    !!shown.value &&
    !empty.value &&
    !pen.value &&
    !exitPick.value
)
const sourceExecution = computed(() => {
  const point = displayedQuote.value
  if (!point?.execution || point.source !== feed.value || point.symbol !== props.symbol) return null
  const trade = { ...point.execution, price: point.price }
  const origin = executionOrigin(trade, props.symbol, feed.value, frame.value)
  return origin && origin.openTime === shown.value?.[0] ? trade : null
})
function quoteExecution(last){
  if(!canQuote.value)return
  const origin=executionOrigin(last,props.symbol,feed.value,frame.value)
  if(!origin)return
  quoteDraft.value={owner:props.owner,version:seed.value.version,time:origin.openTime,candleTime:origin.openTime,
    quotes:[],field:origin.field,price:origin.price,execution:origin.execution}
  menu.value='quote'
}
function openQuote() {
  if (!canQuote.value) return
  const quotes = candlePrices(shown.value),
    selected = quotes.find((q) => q.field === 'close') || quotes[0]
  if (!selected) return
  quoteDraft.value = {
    owner: props.owner,
    version: seed.value.version,
    time: shown.value[0],
    candleTime: shown.value[0],
    quotes,
    ...selected
  }
  menu.value = 'quote'
}
function selectQuote(q) {
  const d = quoteDraft.value
  if (d) {
    d.field = q.field
    d.price = q.price
    d.time = d.candleTime
  }
}
function pickOrderPrice() {
  if (!canQuote.value || !quoteDraft.value) return
  orderPick.value = ++serial
  menu.value = ''
}
function endOrderPick() {
  orderPick.value = 0
  if (quoteDraft.value && canQuote.value) menu.value = 'quote'
}
function applyQuote(side = '') {
  const d = quoteDraft.value
  if (!canQuote.value || !d || d.owner !== props.owner || d.version !== seed.value.version) return
  const origin = {
    symbol: props.symbol,
    source: feed.value,
    interval: frame.value,
    openTime: d.time,
    field: d.field,
    price: d.price,
    ...(d.execution?{execution:d.execution}:{}), ...(d.anchor?{drawing:d.anchor}:{})
  }
  if (!validOrigin(origin, baseUnit.value)) return
  menu.value = ''
  full.value = false
  emit('chart-price', {
    origin,
    owner: props.owner,
    account: props.account || props.priceAccount,
    venue: props.venue,
    zone: prefs.zone,
    side
  })
  quoteDraft.value = null
}
watch(
  [canQuote, token, () => props.owner, () => props.account, () => seed.value?.version],
  () => {
    orderPick.value = 0
    quoteDraft.value = null
    if (menu.value === 'quote') menu.value = ''
  },
  { flush: 'sync' }
)
watch(menu, (m) => {
  if (m && m !== 'quote') orderPick.value = 0
})
const movement = computed(() => inspection.value && candleMovement(shown.value, priceDigits.value))
const checkingEdge = ref(false),
  inspectError = ref('')
let inspectRequest = 0
function cancelInspectRequest() {
  inspectRequest++
  checkingEdge.value = false
  inspectError.value = ''
}
watch(
  () => [seed.value?.version, inspection.value?.row[0]],
  ([v, t], [prevV, prevT]) => {
    if (v !== prevV || t !== prevT) cancelInspectRequest()
  }
)
onBeforeUnmount(cancelInspectRequest)
function toggleInspection() {
  cancelInspectRequest()
  if (inspection.value) send('inspectEnd')
  else if (shown.value) send('inspect', { time: shown.value[0] })
}
function stepInspection(direction) {
  if (checkingEdge.value || !inspection.value?.[direction < 0 ? 'previous' : 'next']) return
  inspectError.value = ''
  send('inspectStep', { direction })
}
const eventLocateLabels = {
  'margin-call':'定位预警采样',
  drawing:'定位画线锚点','source-trade':'定位来源成交','position-exit':'定位条件行情','adl-price':'定位自动减仓','clearing-mark':'定位结算采样','liquidation-mark':'定位强平采样','liquidation-fill':'定位强平成交',reduction:'定位减量参考成交',pricing:'定位盘口取价',expiry:'定位到期时刻',prevention:'定位防护时刻'
}
const locateLabel = computed(() => {
  const point = displayedQuote.value
  return point?.eventKind === 'spot-trailing'
    ? trailLocateLabel(point, feed.value, frame.value, visible.value)
    : eventLocateLabels[point?.eventKind] || '定位该笔成交'
})
const conditionWindows = computed(() => {
  const eventLabel=eventRangePrefix(displayedQuote.value)
  const windows = [['quarterHour',eventLabel+' 15 分钟'],['day',eventLabel+' 1 天']]
  if(displayedQuote.value?.eventKind==='pricing' && displayedQuote.value.source==='venue-spot' && Number.isSafeInteger(displayedQuote.value.windowEnd))windows.unshift(['lastPricingFill','取价至最近成交'])
  if(Number.isSafeInteger(displayedQuote.value?.windowStart))windows.unshift(['life',displayedQuote.value.windowLabel || '设单至触发'])
  return windows
})
const otherEventWindow=computed(()=>!!view.value.eventWindow && !conditionWindows.value.some(([key])=>key===view.value.eventWindow))
const eventBefore=ref('3'),eventAfter=ref('1'),eventUnit=ref('hour')
const customWindow=computed(()=>menu.value==='eventRanges'?customEventWindow(displayedQuote.value,eventBefore.value,eventAfter.value,eventUnit.value,prefs.zone):null)
function applyCustomWindow(){
  const target=customEventWindow(displayedQuote.value,eventBefore.value,eventAfter.value,eventUnit.value,prefs.zone)
  if(target){pickFeed(displayedQuote.value.source);selectView(target)}
}
function showConditionWindow(mode) {
  const target=conditionWindow(displayedQuote.value,mode)
  if(!target)return
  pickFeed(displayedQuote.value.source)
  selectView(target)
}
function locateConditionTrade() {
  if(!displayedQuote.value?.eventTime)return
  pickFeed(displayedQuote.value.source)
  locateInspection(displayedQuote.value.eventTime)
}
function locateInspection(time) {
  view.value = {
    kind: 'point',
    time,
    inspectAt: time,
    label: chartClockLabel(time, prefs.zone, 'YYYY-MM-DD HH:mm:ss')
  }
}
async function inspectEdge(e) {
  if (e.time !== inspection.value?.row[0] || checkingEdge.value) return
  const id = ++inspectRequest
  checkingEdge.value = true
  try {
    const time = await adjacent(e.time, e.direction)
    if (id !== inspectRequest || e.version !== seed.value.version) return
    if (time != null) send('inspectAdjacent', { version: e.version, origin: e.time, time })
    else send('inspectBoundary', { time: e.time, direction: e.direction })
  } catch {
    if (id === inspectRequest) inspectError.value = '读取失败，请重试'
  } finally {
    if (id === inspectRequest) checkingEdge.value = false
  }
}
const visibleDates = computed(() => {
  const { from, to } = visible.value
  if (!from || !to) return view.value.label || '查看日期范围'
  const intraday = to - from < 3 * DAY
  const clock = frame.value === '1s' ? 'HH:mm:ss' : 'HH:mm'
  const pattern = intraday ? 'MM-DD ' + clock : 'YYYY-MM-DD'
  const sameDay = chartDate(from, prefs.zone, 'YYYY-MM-DD') === chartDate(to, prefs.zone, 'YYYY-MM-DD')
  const left = chartDate(from, prefs.zone, pattern)
  const right = chartDate(to, prefs.zone, intraday && sameDay ? clock : pattern)
  if (intraday && (zoneOffsetLabel(from,prefs.zone)!==zoneOffsetLabel(to,prefs.zone) || repeatedClock(from,prefs.zone) || repeatedClock(to,prefs.zone)))
    return left + ' ' + zoneOffsetLabel(from,prefs.zone) + ' — ' + right + ' ' + zoneOffsetLabel(to,prefs.zone)
  return left + ' — ' + right
})
watch(seed, (next, previous) => {
  if (next.version !== previous?.version || !next.rows.length) {
    focus.value = null
    visible.value = {}
  }
  pen.value = ''
})
function send(type, args = {}) {
  tool.value = { id: ++serial, type, ...args }
  return tool.value.id
}
function chartEvent(e) {
  if (e.version !== seed.value?.version) return
  if (e.kind === 'drawingList') {
    if (e.symbol === props.symbol && e.source === feed.value) {
      drawingItems.value=e.items
      storageMessage.value=e.error || ''
    }
    return
  }
  if (e.kind === 'drawingPoint') { void acceptDrawingPoint(e); return }
  if (e.kind === 'drawProgress') { drawStep.value='已定位 '+e.placed+' / '+e.total; return }
  if (e.kind === 'drawn') { pen.value=''; return }
  if(e.kind==='conditionPrice' && !menu.value && accountAllowed.value && conditionPick.value?.id===e.pickId){
    const price=priceAtTick(e.price)
    if(price)finishConditionPick(price)
  }
  else if(e.kind==='alertPrice' && alertPick.value && !menu.value && alertPick.value===e.pickId){
    const price=alertPrice(e.price)
    if(price){alertForm.value={...alertForm.value,value:price};endAlertPick()}
  }
  else if (e.kind==='orderPrice' && canQuote.value && !menu.value && orderPick.value && e.pickId===orderPick.value && quoteDraft.value) {
    const p=priceAtTick(e.price)
    if (p && Number.isSafeInteger(e.time)) {
      Object.assign(quoteDraft.value,{field:'cursor',price:p,time:e.time,drawing:null,anchor:null})
      endOrderPick()
    }
  }
  else if (e.kind === 'accountWindow' && accountActive.value) accountWindow.value = e
  else if (e.kind==='positionRisk' && isolatedActive.value && isolatedFresh.value) menu.value='isolatedRisk'
  else if (e.kind === 'positionRisk' && riskActive.value && riskLot.value) menu.value = 'risk'
  else if(e.kind==='exitPrice' && !menu.value && exitPick.value?.id===e.pickId && riskActive.value &&
    exitForm.value?.contract===riskLot.value?.id && Number(e.price)>0){
    if (exitPick.value.field === 'activation') exitForm.value.activationPrice=e.price
    else exitForm.value[exitPick.value.field].trigger=e.price
    endExitPick()
  }
  else if (e.kind === 'ownFill') openPersonalTape(e.time, e.side)
  else if (e.kind === 'amendLevel' && accountActive.value && !menu.value && e.epoch === orderEpoch.value && Number(e.picked) > 0) {
    openOrders({ side: e.side, price: e.price }, e.picked)
    if (listedOrders.value.length === 1) editOrder(listedOrders.value[0])
  }
  else if (e.kind === 'ownOrders' && accountActive.value && (e.epoch == null || e.epoch === orderEpoch.value)) openOrders({ side: e.side, price: e.price })
  else if (e.kind === 'inspectEdge') inspectEdge(e)
  else if (e.kind === 'inspectLocate') locateInspection(e.time)
  else if (e.kind === 'resync') resync()
  else if (e.kind === 'page') page(e)
  else if (e.kind === 'view') visible.value = e
  else if (e.kind === 'focus') focus.value = e.row
}
function latest() {
  cancelInspectRequest()
  menu.value = ''
  if (view.value.kind !== 'latest') view.value = { kind: 'latest' }
  else send('latest')
  focus.value = null
}
function setFrame(id) {
  menu.value = ''
  if (frame.value === id) return
  const reference=referenceForFrame(displayedQuote.value,feed.value,frame.value)
  const selected=inspection.value?.row[0]
  const pinned=reference?.eventTime && (selected===reference.openTime || (!selected && (view.value.inspectAt===reference.eventTime || view.value.inspectAt===reference.openTime))) ? reference.eventTime : selected
  if (view.value.fixedFrame && pinned == null) {
    try {
      selectView(reframeWindow(view.value, id))
    } catch (e) {
      openDates()
      dateError.value = e.message
    }
    return
  }
  const time = pinned ?? timeForFrameChange(view.value, visible.value, focus.value?.[0], frame.value)
  frame.value = id
  if (pinned != null) {
    locateInspection(pinned)
    return
  }
  if (time == null) {
    view.value = { kind: 'latest' }
    return
  }
  const previous = view.value
  const next = { kind: 'point', time, label: chartClockLabel(time, prefs.zone, 'YYYY-MM-DD HH:mm:ss') }
  if (previous.kind === 'point' && previous.time === time && Number.isInteger(previous.pointPercent)) {
    next.pointPercent = previous.pointPercent
    next.barCapacity = visible.value.barCapacity || previous.barCapacity
    if (previous.stampInput) {
      next.stampInput = previous.stampInput
      next.label = chartClockLabel(time, prefs.zone, 'YYYY-MM-DD HH:mm:ss.SSS')
    }
  }
  view.value = next
}
function pickFeed(v) {
  if (v !== feed.value) {
    if(v!=='venue-margin-mark') isolatedOn.value=false
    if (!['venue-mark', 'venue-perp'].includes(v)) riskOn.value = false
    if (v !== 'venue-' + props.venue) personalOn.value = false
    feed.value = v
    if (!allowSeconds.value && frame.value === '1s') {
      frame.value = '1m'
      if (view.value.fixedFrame) view.value = reframeWindow(view.value, '1m')
    }
  }
}
function selectFeed(source) {
  if (source === feed.value) return
  view.value = viewForSourceChange(view.value, visible.value, focus.value?.[0], frame.value, prefs.zone)
  pickFeed(source)
}
watch(
  () => [props.derivative, props.riskMark, props.venue, props.initialFeed],
  () => pickFeed(defaultFeed())
)
function chooseType(id) {
  prefs.type = id
  menu.value = ''
}
function adjustY(factor) {
  send('priceZoom', { factor })
  menu.value = ''
}
function setBarCount(count) {
  send('barCount', { count })
  menu.value = ''
}
const barInput = ref('')
const barWidth = computed(() => visible.value.plotWidth || 0)
const minBars = computed(() => Math.ceil(barWidth.value / 48))
const validDensity = computed(
  () => /^\d+$/.test(barInput.value) &&
    Number(barInput.value) >= minBars.value && Number(barInput.value) <= barWidth.value
)
function applyDensity() {
  if (validDensity.value) setBarCount(Number(barInput.value))
}
function autoScale() {
  send('auto')
  menu.value = ''
}
const zoneTarget = ref('chart')
const zoneAt = computed(() => shown.value?.[0] ?? visible.value.to ?? Date.now())
const zoneReference = ref(0)
function openZones(target) {
  let reference
  if (target === 'session') reference = dateInput(sessionDay.value, sessionZone.value, sessionFrom.value, sessionFromFold.value)
  if (target === 'dates') {
    switch (dateMode.value) {
      case 'calendar': reference = calendarPreview.value?.start; break
      case 'session': reference = sessionPreview.value?.start; break
      case 'lookback': reference = lookbackPreview.value?.start; break
      case 'range': reference = timedRange.value ? dateInput(fromDay.value, prefs.zone, fromClock.value, fromFold.value) : dayBoundary(fromDay.value,prefs.zone); break
      default: reference = dateMode.value==='point' && pointFormat.value==='timestamp' ? stampTime.value : dateInput(pointDay.value, prefs.zone, pointClock.value, pointFold.value)
    }
  }
  zoneReference.value = Number.isFinite(reference) ? reference : zoneAt.value
  zoneTarget.value = target
  menu.value = 'zones'
}
function chooseZone(zone) {
  if (!explicitChartZone(zone)) return
  if (zoneTarget.value === 'session') sessionZone.value = zone
  else {
    prefs.zone = zone
    if (zone !== 'UTC') localZone.value = zone
    today.value = chartDate(Date.now(), zone, 'YYYY-MM-DD')
  }
  closeMenu()
}
const hasUnlockedDrawing=computed(()=>drawingItems.value.some(r=>!r.lock))
function openDrawingTools() {
  menu.value='draw'
  drawingMessage.value=''
  send('drawingList',{version:seed.value?.version})
}
function openDrawingList() {
  if (pen.value) cancelDrawing()
  else send('drawingList',{version:seed.value?.version})
  menu.value='drawingList'
  drawingMessage.value=''
}
function changeDrawing(id,action,value) {
  if (menu.value==='drawingList' && drawingItems.value.some(r=>r.id===id)) {
    drawingMessage.value=''
    send('drawingChange',{version:seed.value?.version,drawingId:id,action,value})
  }
}
function chooseDrawingPoint(record,index,action) {
  const point=record.points[index]
  if (menu.value!=='drawingList' || !point || !seed.value ||
      (action==='order' && !canQuote.value) || (action==='alert' && !liveMode.value)) return
  drawingMessage.value=''
  const args={version:seed.value.version, drawingId:record.id, index,...point}
  const request=send('drawingPoint',args)
  drawingRequest.value={...args,request,action,source:feed.value,symbol:props.symbol,frame:frame.value,
    owner:props.owner,session:token.value,tool:record.name, label:drawingLabel(record.name)+' · 锚点 '+'ABC'[index]}
}
function currentDrawing(d) {
  const p=drawingItems.value.find(r=>r.id===d.drawingId)?.points[d.index]
  return drawingRequest.value===d && menu.value==='drawingList' && pageVisible.value &&
    d.session===token.value && d.owner===props.owner && d.source===feed.value && d.symbol===props.symbol &&
    d.version===seed.value?.version && p?.timestamp===d.timestamp && p?.value===d.value
}
async function acceptDrawingPoint(e) {
  const d=drawingRequest.value
  if (!d || e.request!==d.request || menu.value!=='drawingList') return
  if (e.stale || !currentDrawing(d) || e.timestamp!==d.timestamp || e.value!==d.value) {
    drawingMessage.value='画线已变化，请重新选择锚点'
    return
  }
  if (d.action==='locate') {
    selectView({kind:'point',time:d.timestamp,pointPercent:prefs.pointPercent,barCapacity:visible.value.barCapacity || 64,
      label:chartClockLabel(d.timestamp,prefs.zone,'YYYY-MM-DD HH:mm:ss')})
  } else if (d.action==='alert' && liveMode.value) {
    const price=alertPrice(d.value)
    if (!price) {drawingMessage.value='此锚点价格超出提醒范围';return}
    alertPick.value=0
    alertForm.value=freshAlertDraft(price)
    menu.value='alert'
  } else if (d.action==='order' && canQuote.value) {
    const price=priceAtTick(d.value)
    if (!price) {drawingMessage.value='此锚点价格超出委托报价范围';return}
    try {
      if (e.barTime==null) drawingMessage.value='正在核对锚点对应的 K 线…'
      const time=e.barTime ?? await drawingCandleTime(d.source,d.symbol,d.frame,d.timestamp)
      if (!currentDrawing(d) || !canQuote.value) return
      if (time==null) {drawingMessage.value='该周期在锚点时刻没有 K 线，可定位后切换周期';return}
      quoteDraft.value={owner:props.owner,version:d.version,time,candleTime:time,quotes:[],field:'drawing',price,rawPrice:d.value,drawing:d.label,anchor:{tool:d.tool,point:d.index,atMs:d.timestamp}}
      menu.value='quote'
    } catch { if(currentDrawing(d)) drawingMessage.value='读取锚点 K 线失败，请重新取价' }
  }
}
watch([feed,()=>props.symbol],()=>{
  drawingItems.value=[];storageMessage.value='';drawingRequest.value=null;drawingMessage.value=''
  if(['draw','drawingList','clear'].includes(menu.value))menu.value=''
},{flush:'sync'})
watch([frame,token,()=>props.owner,pageVisible],()=>{drawingRequest.value=null;drawingMessage.value=''})
watch(menu,m=>{if(m!=='drawingList')drawingRequest.value=null})
function draw(d) {
  menu.value = ''
  if (empty.value) return
  pen.value = d[1]
  drawStep.value = ''
  send('draw', { name:d[0], version:seed.value?.version })
}
function undo() {
  send('undo', {version:seed.value?.version})
  pen.value = ''
  menu.value = ''
}
function cancelDrawing() {
  undo()
}
function clearDrawings() {
  send('clear', {version:seed.value?.version})
  pen.value = ''
  menu.value = ''
}
function emptyAction() {
  if (feed.value === 'mark') selectFeed('mark-archive')
  else if (isVenue.value) selectFeed('spot')
  else if (view.value.kind !== 'latest') latest()
  else retry()
}
const fromFold = ref('earlier'), toFold = ref('earlier'), pointFold = ref('earlier')
const sessionFromFold = ref('earlier'), sessionToFold = ref('earlier')
const dateMode = ref('range'),
  lockDateFrame = ref(false),
  timedRange = ref(false),
  fromDay = ref(''),
  toDay = ref(''),
  fromClock = ref(''),
  toClock = ref(''),
  pointDay = ref(''),
  pointClock = ref('12:00'),
  pointFormat = ref('calendar'),
  stampInput = ref(''),
  calendarUnit = ref('week'),
  calendarDay = ref(''),
  sessionDay = ref(''),
  sessionFrom = ref('00:00:00'),
  sessionTo = ref('08:00:00'),
  sessionZone=ref('UTC'),
  sessionFrame=ref('1m'),
  today = ref(''),
  dateError = ref('')
const dateFrame=computed(()=>dateMode.value==='session'?sessionFrame.value:frame.value)
const lookbackCount = ref('90'), lookbackUnit = ref('minute'), lookbackEdge = ref('now')
const lookbackTime = ref(Date.now())
watch(() => pageVisible.value && menu.value === 'dates' && dateMode.value === 'lookback' && lookbackEdge.value==='now',
  (active, _, onCleanup) => {
    if (!active) return
    const update = () => { lookbackTime.value = Date.now() }
    update()
    const timer = setInterval(update, 1000)
    onCleanup(() => clearInterval(timer))
  }, { immediate: true })
function requestedLookback(now) {
  const anchor = lookbackEdge.value==='now' ? Math.floor(now / 1000) * 1000 : dateInput(toDay.value, prefs.zone, toClock.value, toFold.value)
  return lookbackRange(lookbackCount.value, lookbackUnit.value, anchor, prefs.zone, now, allowSeconds.value, lookbackEdge.value==='start')
}
const lookbackPreview = computed(() => {
  if (menu.value !== 'dates' || dateMode.value !== 'lookback') return null
  try { return requestedLookback(lookbackEdge.value==='now' ? lookbackTime.value : Date.now()) } catch { return null }
})
const sessionToday=computed(()=>menu.value==='dates'?chartDate(Date.now(),sessionZone.value,'YYYY-MM-DD'):'')
const sessionCloseDay = computed(() => sessionEndDay(sessionDay.value, sessionFrom.value, sessionTo.value,
  sessionZone.value, sessionFromFold.value, sessionToFold.value))
const sessionCloseChoices = computed(() => sessionEndChoices(sessionDay.value, sessionFrom.value, sessionTo.value,
  sessionZone.value, sessionFromFold.value))
function chooseSession(preset){
  sessionFromFold.value=preset.fromFold || 'earlier';sessionToFold.value=preset.toFold || 'earlier'
  sessionFrom.value=preset.from;sessionTo.value=preset.to;sessionZone.value=preset.zone
  lockDateFrame.value=!!preset.frame;sessionFrame.value=preset.frame || frame.value
}
const windowCount=ref('60'), windowPercent=ref('50'), customPlacement=ref(false)
const windowPosition=computed(()=>parseChartPercent(windowPercent.value))
const validWindowPosition=computed(()=>Number.isInteger(windowPosition.value))
const windowPositions=[[0,'左端'],[50,'中间'],[100,'右端']]
function setWindowPlacement(n){
  windowPercent.value=String(n)
  customPlacement.value=![0,50,100].includes(n)
}
function requestedBarWindow(now) {
  return barWindow(dateInput(pointDay.value,prefs.zone,pointClock.value,pointFold.value),frame.value,windowCount.value,windowPosition.value,prefs.zone,now)
}
function reframeWindow(v,id) {
  if (v.step?.unit!=='bars') return fixedRange(v,id)
  const now=Date.now(), time=Math.min(now,Math.max(dateInput('2009-01-01',prefs.zone),v.step.time))
  return barWindow(time,id,v.step.count,v.step.placement,prefs.zone,now)
}
const barPreview=computed(()=>{
  if(menu.value!=='dates' || dateMode.value!=='bars')return null
  try{return requestedBarWindow(Date.now())}catch{return null}
})
const stampTime = computed(() => marketTimestamp(stampInput.value))
function requestedSession(now){
  return dailySessionRange(sessionDay.value,sessionFrom.value,sessionTo.value,sessionZone.value,now,allowSeconds.value,sessionFromFold.value,sessionToFold.value)
}
function requestedCustomRange(now) {
  return customRange({ fromDay: fromDay.value, toDay: toDay.value, fromFold: fromFold.value, toFold: toFold.value,
    fromClock: timedRange.value ? fromClock.value : undefined, toClock: timedRange.value ? toClock.value : undefined,
    zone: prefs.zone, now, allowSeconds: allowSeconds.value })
}
const sessionPreview=computed(()=>{
  if(menu.value!=='dates' || dateMode.value!=='session')return null
  try{return requestedSession(Date.now())}catch{return null}
})
const calendarPreview = computed(() => {
  if (menu.value !== 'dates' || dateMode.value !== 'calendar') return null
  try { return calendarRange(calendarDay.value, calendarUnit.value, prefs.zone, Date.now(), allowSeconds.value) }
  catch { return null }
})
const dateCoverage = computed(() => {
  if (menu.value !== 'dates') return ''
  let range
  switch (dateMode.value) {
    case 'calendar': range = calendarPreview.value; break
    case 'session': range = sessionPreview.value; break
    case 'lookback': range = lookbackPreview.value; break
    case 'bars': range = barPreview.value; break
    case 'range':
      try { range = requestedCustomRange(Date.now()) } catch { return '' }
      break
  }
  return range ? rangeCoverageLabel(range, lockDateFrame.value ? dateFrame.value : range.frame) : ''
})
watch([fromFold,toFold,pointFold,sessionFromFold,sessionToFold,dateMode, lockDateFrame, pointFormat, stampInput, pointDay, pointClock, calendarDay, calendarUnit, sessionDay, sessionFrom, sessionTo, sessionZone, sessionFrame, fromDay, toDay, fromClock, toClock, timedRange,windowCount,windowPosition,lookbackCount,lookbackUnit,lookbackEdge], () => { dateError.value = '' }, {flush:'sync'})
function openDates() {
  const now = Date.now(),
    z = prefs.zone
  pointPreview.value = null
  today.value = chartDate(now, z, 'YYYY-MM-DD')
  const range = view.value.kind === 'range' ? view.value : null
  lockDateFrame.value = !!range?.fixedFrame
  sessionZone.value=z;sessionFrame.value=frame.value
  const from = range?.start ?? (visible.value.from || now - 7 * DAY)
  const to =
    range?.end ?? (visible.value.to ? Math.min(now, nextBucket(visible.value.to, frame.value) - 1) : now)
  if (range?.timed !== undefined) timedRange.value = range.timed
  fromFold.value=clockFold(from,z);toFold.value=clockFold(to,z)
  sessionFromFold.value='earlier';sessionToFold.value='earlier'
  fromDay.value = chartDate(from, z, 'YYYY-MM-DD')
  toDay.value = chartDate(to, z, 'YYYY-MM-DD')
  fromClock.value = chartDate(from, z, 'HH:mm:ss')
  toClock.value = chartDate(to, z, 'HH:mm:ss')
  if (range?.step?.lookback) {
    const { count, unit, forward } = range.step.lookback
    const anchor = forward ? range.step.anchor : range.step.anchor + range.step.span
    dateMode.value = 'lookback'
    lookbackCount.value = String(count)
    lookbackUnit.value = unit
    lookbackEdge.value = forward ? 'start' : anchor > now ? 'now' : 'end'
    toFold.value=clockFold(anchor,z)
    toDay.value = chartDate(anchor, z, 'YYYY-MM-DD')
    toClock.value = chartDate(anchor, z, 'HH:mm:ss')
  }
  const pinnedStamp = view.value.kind === 'point' ? view.value.stampInput : ''
  stampInput.value = pinnedStamp || ''
  if (pinnedStamp) pointFormat.value = 'timestamp'
  const group=range?.step?.unit==='bars' ? range.step : null
  if(group){dateMode.value='bars';windowCount.value=String(group.count);setWindowPlacement(group.placement)}
  const t = group ? Math.max(dateInput('2009-01-01',z),Math.min(now,group.time)) : view.value.kind==='point' ? view.value.time : focus.value?.[0] || visible.value.to || now
  pointFold.value=clockFold(t,z)
  pointDay.value = chartDate(t, z, 'YYYY-MM-DD')
  calendarDay.value = range ? fromDay.value : pointDay.value
  if (range?.step && Object.prototype.hasOwnProperty.call(historicalPeriods, range.step.unit)) {
    dateMode.value = 'calendar'
    calendarUnit.value = range.step.unit
    // Keep the civil period when a timezone change moves its original timestamp across midnight.
    const day = range.step.day
    calendarDay.value = day < '2009-01-01' ? '2009-01-01' : day > today.value ? today.value : day
  }
  sessionDay.value=calendarDay.value
  if(range?.step?.unit==='session'){
    const {anchor,span}=range.step
    dateMode.value='session'
    const rule=range.step, scheduleZone=rule.zone || z
    sessionZone.value=scheduleZone;sessionDay.value=rule.day || chartDate(anchor,scheduleZone,'YYYY-MM-DD')
    sessionFrom.value=rule.fromClock || chartDate(anchor,scheduleZone,'HH:mm:ss')
    sessionTo.value=rule.toClock || chartDate(anchor+span,scheduleZone,'HH:mm:ss')
    sessionFromFold.value=rule.fromFold || clockFold(anchor,scheduleZone)
    sessionToFold.value=rule.toFold || clockFold(anchor+span,scheduleZone)
  }
  pointClock.value = chartDate(t, z, frame.value === '1s' ? 'HH:mm:ss' : 'HH:mm')
  dateError.value = ''
  menu.value = 'dates'
}
function selectView(v) {
  if (v.frame) frame.value = v.frame
  view.value = v
  menu.value = ''
}
function restoreWindow(w){
  if(w.frame==='1s' && !allowSeconds.value){dateError.value='当前行情源不提供秒线';return}
  prefs.zone=w.zone
  if(Number.isInteger(w.anchorPercent)){prefs.anchor='ratio';applyRatio(w.anchorPercent)}
  selectView(windowView(w))
}
const earlierRange = computed(() => adjacentRange(view.value, -1, prefs.zone, Date.now(), allowSeconds.value))
const nextRangeStart = computed(() => adjacentRange({...view.value,fixedFrame:false}, 1, prefs.zone, Infinity)?.start)
const canAdvanceDate = ref(false)
watch([nextRangeStart, pageVisible, view, () => prefs.zone, allowSeconds], ([start, active], previous, onCleanup) => {
  let timer
  function check() {
    const delay = start - Date.now()
    canAdvanceDate.value = active && Number.isFinite(start) && delay <= 0 &&
      !!adjacentRange(view.value, 1, prefs.zone, Date.now(), allowSeconds.value)
    if (active && delay > 0) timer = setTimeout(check, Math.min(delay, 2147483647))
    else if (canAdvanceDate.value && view.value.fixedFrame) timer = setTimeout(check, 60000)
  }
  check()
  onCleanup(() => clearTimeout(timer))
}, { immediate: true })
function moveDateRange(direction) {
  const target = adjacentRange(view.value, direction, prefs.zone, Date.now(), allowSeconds.value)
  if (target) selectView(target)
}
function setPreset(id) {
  try { showDateRange(presetRange(id, Date.now(), prefs.zone, allowSeconds.value)) }
  catch (e) { dateError.value = e.message }
}
function showDateRange(range) {
  try {
    selectView(lockDateFrame.value ? fixedRange(range, dateFrame.value) : range)
  } catch (e) {
    dateError.value = e.message
  }
}
function applyDates() {
  const now = Date.now()
  if (dateMode.value === 'point') {
    const pasted = pointFormat.value === 'timestamp'
    const time = pasted ? stampTime.value : dateInput(pointDay.value, prefs.zone, pointClock.value, pointFold.value)
    if (pasted && !Number.isFinite(time)) {
      dateError.value = '请输入有效的 Unix 时间戳或带时区的 ISO 日期时间'
      return
    }
    if (!Number.isFinite(time) || time < dateInput('2009-01-01', prefs.zone) || time > now) {
      dateError.value = '请选择当前时间以前的有效日期和时间'
      return
    }
    selectView({ kind: 'point', time, pointPercent: prefs.pointPercent,
      barCapacity: visible.value.barCapacity || 64,
      ...(pasted ? { stampInput: stampInput.value.trim() } : {}),
      label: chartClockLabel(time, prefs.zone, pasted ? 'YYYY-MM-DD HH:mm:ss.SSS' : pointClock.value.length > 5 ? 'YYYY-MM-DD HH:mm:ss' : 'YYYY-MM-DD HH:mm') })
    return
  }
  try {
    if (dateMode.value === 'lookback') {
      showDateRange(requestedLookback(now))
      return
    }
    if (dateMode.value === 'bars') {
      selectView(requestedBarWindow(now))
      return
    }
    if (dateMode.value === 'calendar') {
      showDateRange(calendarRange(calendarDay.value, calendarUnit.value, prefs.zone, now, allowSeconds.value))
      return
    }
    if(dateMode.value==='session'){
      const range=requestedSession(now)
      if(lockDateFrame.value && sessionFrame.value==='1s' && !allowSeconds.value)throw Error('当前行情源不提供秒线')
      const session=lockDateFrame.value ? fixedRange(range,sessionFrame.value) : range
      prefs.zone=sessionZone.value
      selectView(session)
      return
    }
    showDateRange(requestedCustomRange(now))
  } catch (e) {
    dateError.value = e.message
  }
}
function fromDepth(level) {
  if (!accountAllowed.value || level.symbol !== props.symbol || level.source !== 'venue-' + props.venue) return
  closeMenu()
  full.value = false
  emit('depth-price', level)
}
function dismiss() {
  if (menu.value) {
    closeMenu()
    return true
  }
  if(conditionPick.value){finishConditionPick('');return true}
  if(exitPick.value){endExitPick();return true}
  if(alertPick.value){endAlertPick();return true}
  if(orderPick.value){endOrderPick();return true}
  if (pen.value) {
    cancelDrawing()
    return true
  }
  if (full.value) {
    full.value = false
    return true
  }
  return false
}
registerChartBack(dismiss)
// #ifdef H5
const onKey = (e) => {
  if (
    full.value &&
    inspection.value &&
    !menu.value &&
    !e.altKey &&
    !e.ctrlKey &&
    !e.metaKey &&
    (e.key === 'ArrowLeft' || e.key === 'ArrowRight') &&
    !e.defaultPrevented
  ) {
    e.preventDefault()
    stepInspection(e.key === 'ArrowLeft' ? -1 : 1)
    return
  }
  if (e.key === 'Escape' && !e.defaultPrevented && dismiss()) e.preventDefault()
}
onMounted(() => window.addEventListener('keydown', onKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))
// #endif
</script>
<style scoped>
.order-actions{display:flex;gap:5px;align-items:center}
.amend-pick-help{display:block;color:#785800}
.personal-toggle {
  border: 1px solid #e5e9ec;
  border-radius: 6px;
  padding: 4px 8px;
}
.personal-strip,
.personal-entry,
.personal-orders-head {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.personal-strip {
  border-top: 1px solid #edf0f2;
  padding: 3px 0;
}
.personal-strip button {
  font-size: 11px;
  gap: 5px;
}
.personal-strip button text {
  font-variant-numeric: tabular-nums;
}
.personal-error {
  color: #a53c4f;
}
.personal-entry,
.personal-orders-head {
  justify-content: space-between;
  width: 100%;
  text-align: left;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
.personal-entry {
  padding: 8px 0;
  gap: 4px 8px;
}
.personal-candle,
.personal-order {
  border-bottom: 1px solid #edf0f2;
  padding-block: 8px;
}
.personal-help {
  display: block;
  font-size: 11px;
  color: #66737e;
  padding: 5px 0;
}
.chart-panel {
  padding: 15px 16px 10px;
  min-width: 0;
  background: #fff;
  color: #202b32;
}
.chart-heading,
.chart-title,
.chart-heading-actions,
.analysis-tools,
.timeframes,
.navigation-group,
.chart-link,
.chart-icon {
  display: flex;
  align-items: center;
}
.chart-heading,
.chart-tools,
.chart-navigation,
.chart-source,
.draw-state {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 7px;
}
.chart-heading {
  margin-bottom: 3px;
}
.chart-title {
  gap: 7px;
}
.bar-density {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 9px;
  color: #57636c;
  font-size: 12px;
}
.density-input {
  width: 68px;
  border: 1px solid #dbe1e5;
  border-radius: 5px;
  padding: 4px 7px;
  color: #24313b;
  font-variant-numeric: tabular-nums;
}
.bar-density .choice {
  margin-left: auto;
  min-width: 54px;
}
.bar-density .choice[disabled] {
  opacity: .45;
}
.chart-heading-actions { gap: 4px; }
.chart-status { display: flex; align-items: center; gap: 6px; color: #8b6015; font-size: 11px; }
.chart-status text { flex: 1; }
.source-list { display: grid; }
.source-list .feed-tab { display: flex; align-items: center; justify-content: space-between; width: 100%; min-height: 42px; padding: 7px 4px; background: #fff; color: #46535f; border-bottom: 1px solid #eceff1; border-radius: 0; font-size: 14px; }
.source-list .feed-tab.chosen { color: #806117; font-weight: 600; }
.chart-tool-grid { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 6px; }
.chart-tool-grid .choice { display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 2px; min-height: 47px; width: 100%; margin: 0; padding: 4px; border-radius: 5px; font-size: 13px; line-height: 1.4; }
.chart-tool-grid .choice[disabled] { color: #939ba5; background: #f7f8fa; }
.chart-tool-grid .choice text { font-size: 10px; color: #677480; }
.chart-pan { margin: 10px 0 0; }

.chart-link,
.chart-icon {
  justify-content: center;
  gap: 4px;
  color: #57636c;
  background: transparent;
  border-radius: 5px;
  font-size: 12px;
  line-height: 1.3;
  min-height: 28px;
  padding: 3px 6px;
  white-space: nowrap;
}
.chart-link:hover,
.chart-icon:hover {
  background: #f4f5f6;
}
.chart-icon {
  min-width: 26px;
  font-size: 20px;
  font-weight: 500;
  line-height: 1;
}
.chart-tools {
  flex-wrap: nowrap;
  gap: 6px;
  border-block: 1px solid #f0f1f3;
  padding: 2px 0;
}
.timeframes,
.analysis-tools {
  gap: 2px;
}
.analysis-tools {
  min-width: 0;
  flex: none;
}
.timeframes .tab {
  font-size: 12px;
  padding: 5px 8px;
  min-height: 29px;
  color: #65717a;
}
.timeframes .tab.on,
.active,
.chosen {
  background: #fff4cc;
  color: #785800;
}
.more-frames {
  display: flex;
  align-items: center;
  gap: 2px;
}
.feed-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-bottom: 8px;
}
.feed-tabs button,
.date-mode button {
  font-size: 12px;
  padding: 6px 10px;
  border-radius: 5px;
}
.quote-line {
  padding: 4px 0 3px;
  color: #5a6570;
}
.stamp {
  font-size: 10px;
  font-variant-numeric: tabular-nums;
}
.ohlc {
  display: flex;
  align-items: center;
  gap: 2px 10px;
  flex-wrap: wrap;
  font-size: 11px;
  line-height: 1.5;
}
.plot-area {
  height: 270px;
  width: 100%;
  position: relative;
}
.plot-area.with-vol {
  height: 327px;
}
.bar-countdown {
  position: absolute;
  z-index: 1;
  box-sizing: border-box;
  height: 17px;
  padding: 0 4px;
  border: 1px solid #d7dce1;
  border-radius: 3px;
  background: #fff;
  color: #404b56;
  font-size: 10px;
  line-height: 15px;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  pointer-events: none;
}
.plot-area.with-osc {
  height: 345px;
}
.plot-area.with-vol.with-osc {
  height: 402px;
}
.chart-empty {
  position: absolute;
  z-index: 1;
  inset: 0;
  display: grid;
  align-content: center;
  justify-items: center;
  gap: 7px;
  background: #ffffffef;
  color: #697680;
  font-size: 13px;
}
.chart-navigation {
  padding: 1px 0;
  border-top: 1px solid #f1f2f3;
}
.navigation-group { gap: 2px; }
.chart-navigation .date-range { min-width: 0; text-align: left; padding: 3px 0; line-height: 1.4; }
.chart-navigation .navigation-group { flex: none; }
.chart-navigation .zone-menu { min-width: 50px; min-height: 32px; margin-left: 3px; padding: 3px 4px; font-variant-numeric: tabular-nums; }
.ohlc > * { white-space: nowrap; }

.latest,
.scale-control {
  font-size: 11px;
}
.chart-source {
  font-size: 10px;
  color: #75828a;
}
.source-details {
  display: grid;
  gap: 2px;
}
.source-time {
  color: #697680;
  font-variant-numeric: tabular-nums;
}
.date-range {
  font-size: 11px;
  color: #566571;
  font-variant-numeric: tabular-nums;
}
.fixed-period-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 4px 10px;
  color: #52616b;
  margin: 3px 0;
}
.date-zone-link{display:flex;justify-content:space-between;align-items:center;gap:8px;width:100%;margin:0 0 9px;background:white;padding:5px 1px 9px;border-radius:0;border-bottom:1px solid #e5e8eb;font-size:13px;line-height:1.45;color:#485663}
.date-zone-link::after{border:0}
.date-zone-link text:last-child{color:#795a13;overflow-wrap:anywhere;text-align:right}
.session-zone{flex-wrap:wrap}
.zone {
  font-size: 10px;
  min-height: 23px;
}
.range-summary {
  min-height: 23px;
  padding: 2px 3px;
  font-size: 10px;
}
.calendar-navigation {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  align-items: center;
  gap: 4px;
  padding: 4px 0;
  border-top: 1px solid #edf0f2;
}
.calendar-window {
  text-align: center;
  color: #4c5b66;
  font-size: 11px;
  font-variant-numeric: tabular-nums;
}
.quote-price-grid { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:6px; margin:12px 0; }
.candle-quote { display:flex; justify-content:space-between; gap:5px; }
.apply-order-price { margin-top:12px; }
.calendar-navigation .chart-link {
  min-height: 29px;
  padding: 1px 6px;
}
.calendar-navigation .chart-link[disabled] {
  opacity: .42;
}
.arrow-open {
  transform: rotate(180deg);
}
.range-stats {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 5px 16px;
  margin: 5px 0;
  padding: 8px 0;
  border-block: 1px solid #edf0f2;
  font-size: 11px;
}
.range-activity {
  grid-column: 1 / -1;
}
.quote-heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.inspect-controls,
.inspect-move {
  display: flex;
  align-items: center;
  gap: 6px;
}
.inspect-controls button {
  min-height: 24px;
  padding: 2px 5px;
  font-size: 11px;
}
.inspect-toggle[aria-pressed='true'],
.inspect-controls button {
  background: #f3f5f6;
  border-radius: 4px;
  color: #34424c;
}
.inspect-controls {
  justify-content: space-between;
  margin: 3px 0;
  padding: 3px 0;
}
.inspect-controls button[disabled] {
  opacity: 0.4;
}
.inspect-message,
.inspect-move {
  font-size: 10px;
  font-variant-numeric: tabular-nums;
}
.inspect-move {
  justify-content: center;
  flex-wrap: wrap;
  gap: 2px 8px;
}
.flow-toggle {
  min-height: 23px;
  padding: 2px 3px;
  font-size: 10px;
}
.execution-link {
  margin-left: auto;
  font-size: 11px;
}
.range-stat {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 2px 5px;
}
.range-stat .stat-label {
  color: #697680;
}
.ruler-readout {
  margin: 4px 0;
  padding: 4px 8px;
  border: 1px solid #dfe5e7;
  border-radius: 6px;
  background: #fff;
  font-size: 11px;
}
.ruler-summary,
.ruler-point,
.ruler-time {
  display: flex;
  align-items: baseline;
  gap: 6px;
}
.ruler-summary {
  align-items: center;
  width: 100%;
  min-height: 26px;
  background: transparent;
  font-size: 12px;
  font-weight: 600;
}
.ruler-summary > :first-child,
.ruler-point > :nth-child(2),
.ruler-time > :first-child {
  flex: 1;
  text-align: left;
}
.ruler-details {
  border-top: 1px solid #edf0f2;
  padding: 4px 0 1px;
}
.ruler-point,
.ruler-time {
  line-height: 1.65;
}
.ruler-point > :first-child {
  color: #617079;
  font-weight: 600;
}
.ruler-time {
  color: #53626c;
}
.chart-source {
  border-top: 1px solid #edf0f2;
  margin-top: 3px;
  padding-top: 5px;
  min-height: 19px;
}
.chart-source .chart-link {
  min-height: 20px;
}
.source-actions { display:flex; flex-wrap:wrap; justify-content:flex-end; gap:4px 8px; flex-shrink:0; }
.chart-full {
  position: fixed !important;
  inset: var(--status-bar-height, 0px) 0 0;
  z-index: 1080;
  display: flex;
  flex-direction: column;
  border-radius: 0;
  padding: 12px 14px calc(9px + env(safe-area-inset-bottom, 0px));
  box-sizing: border-box;
}
.chart-full .plot-area {
  flex: 1;
  min-height: 90px;
  height: auto;
}
.draw-state,
.date-help {
  font-size: 12px;
  color: #795e15;
}
.bar-window { display:grid; gap:8px; }
.bar-window .field input { min-width:0; }
.custom-window-placement { display:grid; grid-template-columns:auto minmax(0,1fr); align-items:center; gap:10px; }
.window-percent-field { display:flex; align-items:center; gap:5px; font-size:12px; }
.window-percent-field input { width:40px; border:1px solid var(--line); border-radius:5px; text-align:center; height:30px; }
.lookback-length { display:flex; gap:12px; align-items:center; color:var(--text); font-size:13px; }
.lookback-length input { width:84px; min-height:32px; padding:0 8px; border:1px solid var(--line); border-radius:6px; }
.choice-grid.lookback-units { grid-template-columns:repeat(5,minmax(0,1fr)); }
.date-mode { flex-wrap:wrap; }
.sheet-label {
  display: block;
  margin-bottom: 6px;
  color: #68747e;
  font-size: 12px;
}
.sheet-label.spaced {
  margin-top: 16px;
}
.choice-grid,
.date-fields {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 6px;
}
.choice-grid.two,
.date-fields {
  grid-template-columns: repeat(2, minmax(0, 1fr));
}
.choice-grid.three {
  grid-template-columns: repeat(3, minmax(0, 1fr));
}
.event-acceptance-window {
  margin-top: 12px;
}
.choice {
  min-height: 36px;
  padding: 7px 5px;
  border-radius: 6px;
  background: #f5f6f7;
  font-size: 12px;
  color: #34414c;
}
.choice.active,
.date-mode .active,
.range-precision .active {
  background: #fff1c1;
  color: #684e04;
  box-shadow: inset 0 0 0 1px #e6c75e;
}
.range-precision {
  display: inline-flex;
  gap: 2px;
  border-radius: 5px;
  background: #f5f6f7;
  margin-bottom: 12px;
}
.range-precision button {
  padding: 5px 9px;
  border-radius: 5px;
  color: #59646f;
  font-size: 11px;
}
.point-timestamp { display: grid; gap: 6px; }
.point-timestamp .field input { flex: 1; min-width: 0; }
.point-timestamp .date-help { margin: 0; }
.timestamp-location { display: block; margin: 6px 0; color: #52606c; }
.calendar-selection,
.ratio-control {
  display: grid;
  gap: 10px;
}
.calendar-units {
  grid-template-columns: repeat(4, minmax(0, 1fr));
}
.calendar-coverage { display: block; margin-top: 9px; color: #485663; }
.ratio-control {
  margin-top: 12px;
}
.ratio-control slider {
  margin: 3px 9px;
}
.volume-choice,
.draw-actions,
.date-mode {
  margin: 13px 0;
}
.volume-choice {
  width: 100%;
}
.study-parameters {
  margin: 12px 0 16px;
  border-top: 1px solid #e8ecee;
}
.study-parameter {
  display: flex;
  align-items: center;
  justify-content: space-between;
  width: 100%;
  min-height: 39px;
  padding: 4px 1px;
  border-bottom: 1px solid #edf0f2;
  font-size: 13px;
  text-align: left;
}
.parameter-summary {
  color: #626e77;
  font-variant-numeric: tabular-nums;
}
.draw-actions,
.date-mode {
  display: flex;
  gap: 8px;
}
.draw-actions > * {
  flex: 1;
}
.date-help {
  display: block;
  margin: 11px 0;
  color: #697680;
}
@media (max-width: 720px) {
  .feed-tabs {
    gap: 3px;
  }
  .feed-tabs .feed-tab {
    padding: 6px;
    font-size: 11px;
  }
  .chart-panel {
    padding: 7px 8px 3px;
  }
  .chart-tools {
    gap: 1px 5px;
  }
  .chart-heading {
    margin-bottom: 2px;
  }
  .chart-title {
    white-space: nowrap;
    gap: 4px;
  }
  .chart-heading-actions {
    gap: 3px;
    margin-left: auto;
  }
  .timeframes .tab {
    font-size: 12px;
    padding: 4px 5px;
  }
  .analysis-tools .chart-link {
    font-size: 12px;
    padding: 4px;
  }
  .ohlc {
    font-size: 10px;
    gap: 0 7px;
  }
  .plot-area {
    height: 215px;
  }
  .plot-area.with-vol {
    height: 272px;
  }
  .plot-area.with-osc {
    height: 290px;
  }
  .plot-area.with-vol.with-osc {
    height: 347px;
  }
  .chart-full {
    padding: 6px 8px calc(4px + env(safe-area-inset-bottom, 0px));
  }
  .chart-full .plot-area {
    height: auto;
  }
}
.event-custom{display:grid;gap:8px;margin:14px 0;padding-top:11px;border-top:1px solid #e8ebee}
.event-custom label{display:grid;gap:4px;color:#626b75;font-size:12px}.event-custom input{height:36px;padding:0 9px;border:1px solid #dce1e6;border-radius:6px;color:#20252b}
.event-custom .chosen{background:#eaedf1;color:#1c2229;font-weight:650}.event-custom .apply-event-range{justify-self:start}
.drawing-modes{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:5px}
.drawing-list-open{display:flex;align-items:center;justify-content:space-between;width:100%;margin:10px 0 5px}
.drawing-list-open text{color:#636e79;font-size:12px}
@media (max-width: 460px) {
  .analysis-tools .chart-link :deep(.glyph) { display: none; }
  .timeframes, .analysis-tools { gap: 0; }
  .chart-tools { gap: 3px; }
  .analysis-tools .chart-link { min-width: 31px; min-height: 32px; }
}
@media (max-width: 359px) {
  .timeframes .tab { padding-inline: 3px; }
  .chart-heading-actions { gap: 1px; }
  .chart-navigation .navigation-group { gap: 0; }
}

.compact-tool { display: none; }
@media (max-width: 720px) {
  .chart-panel:not(.chart-full) .chart-bar {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    column-gap: 3px;
    border-bottom: 1px solid #eff1f3;
  }
  .chart-panel:not(.chart-full) .chart-heading { display: contents; }
  .chart-panel:not(.chart-full) .chart-title,
  .chart-panel:not(.chart-full) .analysis-tools,
  .chart-panel:not(.chart-full) .latest-stamp { display: none; }
  .chart-panel:not(.chart-full) .chart-heading-actions { grid-area: 1 / 2; margin: 0; }
  .chart-panel:not(.chart-full) .chart-tools { grid-area: 1 / 1; min-width: 0; padding: 0; border: 0; }
  .chart-panel:not(.chart-full) .timeframes {
    overflow-x: auto;
    scrollbar-width: none;
    flex-wrap: nowrap;
    min-width: 0;
  }
  .chart-panel:not(.chart-full) .timeframes::-webkit-scrollbar { display: none; }
  .chart-panel:not(.chart-full) .timeframes .tab { flex: none; white-space: nowrap; min-height: 32px; }
  .chart-panel:not(.chart-full) .compact-tool { display: block; }
  .chart-panel:not(.chart-full) .empty-plot { height: 148px; }
}
</style>
