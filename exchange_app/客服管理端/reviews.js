import {shortfallPanel} from './c2c-shortfalls.js'
import { refundPanel,settlementNote } from './c2c-refunds.js'
import { orderReceipt } from './c2c-order.js'
import {fastNote,fastStates,fastActions} from './c2c-fast.js'
import { api, act } from './api.js'
import { el, button, table, note, date, status, dialog, yuan } from './ui.js'

const issues = {
  account_review: '账户安全复核',
  order_dispute: '订单申诉',
  release_delay: '已付款，卖方尚未放币',
  payment_missing: '标记付款后卖方未到账',
  payment_details: '订单收款信息需要核对',
  amount_difference: '实际金额与订单不符',
  legacy: '原订单申诉',
  paid_after_cancel: '已付款后订单取消或超时',
  not_received: '已放币，卖方未收到款',
  underpaid: '少付',
  overpaid: '多付',
  chargeback: '放币后退单',
  other: '其他问题'
}
export const dispositions = {
  resolve_release: '托管款放给买方',
  resolve_refund: '托管款退回卖方',
  bond_only: '从保证金赔付交易对方'
}
const results = {
  ...fastActions,
  ...dispositions,
  bond_paid: '保证金已赔付',
  staff_closed: '客服已结案',
  agreement: '双方确认和解',
  appeal_withdrawn: '发起人撤回申诉'
}
const lanes = { all: '全部进度', reply: '待对方回应', agreement: '待发起人核对', staff: '客服核验' }
const handoffs = {
  timeout: '交易对方超时未回复',
  failed: '协商失败',
  party: '当事人请求介入',
  agent: '工作人员已接待',
  restriction: '账户安全复核'
}
export function reviewQueue(host, user, openTicket, initial = '') {
  let phase = 'escrow',
    state = 'open',
    lane = 'all',
    selected = initial,
    trail = [],
    generation = 0,
    alive = true,
    timer
  function current(v) {
    return alive && v === generation
  }
  async function run(fn) {
    try {
      await fn()
    } catch (e) {
      if (alive) error.textContent = e.message
    }
  }
  const error = el('p', { class: 'bad', role: 'status' }),
    controls = el('div', { class: 'toolbar' }),
    content = el('div', {})
  host.append(controls, error, content)
  function filter(p, s) {
    phase = p
    state = s
    lane = 'all'
    selected = ''
    trail = []
    render()
  }
  async function guarantees(state='open',cursors=[]) {
    clearTimeout(timer)
    const v=++generation
    error.textContent=''
    controls.replaceChildren(button('返回案件列表',render),...Object.entries({open:'保障中',done:'已解除'}).map(([k,label])=>
      button(label,()=>guarantees(k),k===state?'btn small primary':'btn small')),button('刷新保障记录',()=>guarantees(state,cursors)))
    content.replaceChildren(note('正在核对保证金占用记录…'))
    try{
      const before=cursors.at(-1)
      const page=await api('/c2c/fast?scope=platform&state='+state+'&limit=20'+(before?'&before='+encodeURIComponent(before):''))
      if(!current(v))return
      if(page.scope!=='platform' || page.owner!==user.id || !Array.isArray(page.items))throw Error('保障记录与当前管理员不符')
      content.replaceChildren(el('section',{class:'panel stack'},el('h2',{},'三天保障记录'),
        page.items.length?table(page.items,[['order','原订单'],['action','处理方式',k=>fastActions[k]],['merchant','广告方'],
          ['quantity','原单 USDT'],['held','占用 USDT'],['paid','赔付 USDT'],['state','状态',k=>fastStates[k]],['dueMs','保障截止',v=>date(v/1000)]],
          r=>[button('订单回执',()=>orderReceipt(r.order),'btn small')]):note('此状态下暂无保障记录'),
        el('div',{class:'toolbar'},cursors.length?button('上一页',()=>guarantees(state,cursors.slice(0,-1))):null,
          page.next?button('下一页',()=>guarantees(state,[...cursors,page.next])):null)))
    } catch(e){if(current(v)){content.replaceChildren();error.textContent=e.message}}
  }
  async function reconcile() {
    clearTimeout(timer)
    const v = ++generation
    const refresh = button('重新对账', reconcile)
    refresh.disabled = true
    error.textContent = ''
    controls.replaceChildren(
      button('返回案件列表', () => {
        selected = ''
        render()
      }),
      refresh
    )
    content.replaceChildren(note('正在核对各账户的 USDT 托管款和保证金…'))
    try {
      const { summary: s, items, sampleLimit } = await api('/c2c/reconciliation')
      if (!current(v)) return
      const checks = {
        fiat_amount:'人民币金额与成交价、数量不符',
        fast_guarantee_schema:'三天保障资料表不完整',fast_approved_terms:'快速交易签收条款不一致',fast_shared_evidence:'共享凭证内容不一致',
        fast_collateral_or_settlement:'保证金或订单结算记录不符',fast_bond_coverage:'保证金占用超出实缴余额',
        fast_case_receipt:'售后保障回执未绑定',fast_case_window:'售后保障时间不符',fast_receipt_unbound:'快速交易回执未绑定',fast_event_unbound:'快速交易订单事件未绑定',
        release_followup_schema:'缺少核收记录表', release_interval:'核收阶段与订单状态不符',
        release_interval_missing:'付款记录缺少核收阶段', release_queue_missing:'待收款订单缺少卖方待办',
        release_notice:'核收通知记录不符', release_reminder_missing:'买方提醒缺少通知',
        merchant_trade_timing:'商家付款或放币用时与原单不符',
        fiat_refund_declaration: '退款条款、买方回应或托管结算不符',
        fiat_refund_receipt: '退款事件与独立提交回执不符',
        fiat_refund_link: '退款回执或保证金提案缺少对应记录',
        fiat_refund_evidence: '退款图片内容与凭证摘要不符',
        fiat_refund_history_missing: '已登记的退款缺少历史记录表',
        overpayment_settlement:'多付金额、原收款与结案凭证不符',overpayment_sources_missing:'多付款缺少原收款或退款记录',
        overpayment_bond:'保证金折算或买方确认与赔付不符',overpayment_bond_consent_missing:'保证金回执缺少买方确认记录',
        appeal_escrow: '托管申诉、原付款状态或恢复回执不符',
        taker_slot_schema:'主动下单名额记录或约束缺失',taker_slot_booking:'受理时名额与订单托管状态不符',
        shop_records_missing:'营业记录表不完整',shop_head:'店铺营业状态与最近记录不一致',shop_event:'营业变更未关联前一版本',
        shop_close_queue:'店铺下架任务与营业状态不符',shop_ad_pause:'下架广告与原库存回执不符',shop_outstanding_inventory:'店铺打烊后仍有未处理广告',
        shop_booked_order:'订单接单时的营业版本或时间不符',shop_missing_order_authorization:'缺少下单时的营业回执',
        shop_missing_operation:'操作回执缺少营业记录',shop_schedule_or_authorization:'营业时段、截止时间或授权回执不符',
        ad_edition: '广告上线状态与实际库存不符',
        ad_change: '广告变更条款或冻结流水不符',
        exit_journal: '退保余额、库存或流水不符',
        exit_batch: '退保与下架批次不符',
        after_sale_hold: '缺少待结售后',
        stale_after_sale: '售后占用状态不符',
        express_terms: '快捷报价条款不符',
        selected_offer_schema: '已有自选广告交易记录，缺少原报价回执表',
        counterparty_schema: '交易对手设置的账本或约束缺失',
        counterparty_history: '屏蔽历史与本人的操作回执不一致',
        counterparty_current: '当前屏蔽状态与最近一次变更不一致',
        counterparty_order_missing: '新订单缺少交易对手核对记录',
        counterparty_booking: '下单时的交易对手状态不一致',
        experience_schema:'成交单数核验记录或约束缺失',
        experience_baseline:'升级前历史成交单数不符',
        experience_fill:'成交计数与实际放币不符',
        experience_fill_missing:'放币缺少买卖双方成交计数',
        experience_duplicate_fill:'同一订单重复记作放币成交',
        experience_ad_terms:'广告版本与原成交条件不符',
        experience_order_missing:'受限广告缺少下单资格回执',
        experience_order:'下单时的成交条件或累计单数不符',
        selected_offer_terms: '自选广告原报价与订单或收款资料不符',
        missing_selected_offer: '已受理的自选广告订单缺少原报价回执',
        open_taker_index: '未结订单计数不符',
        channel_quote_book: '支付通道报价索引不符',
        funding_hold: '资金账户冻结额',
        bond_journal: '保证金流水',
        bond_free: '保证金账户可用额',
        bond_reserved: '待赔付占用额'
      }
      content.replaceChildren(
        el(
          'section',
          { class: 'panel case-work' },
          el('h2', {}, 'C2C 托管对账'),
          note(
            '账本快照 ' +
              date(s.asOfMs / 1000) +
              ' · ' +
              s.accounts +
              ' 个相关账户 · ' +
              s.activeSellAds +
              ' 条有效出售广告 · ' +
              s.openOrders +
              ' 笔托管订单'
          ),
          table(
            [
              { item: '出售广告剩余库存', value: s.adStock },
              { item: '未结订单托管款', value: s.orderEscrow },
              { item: '资金账户限价闪兑占用', value: s.convertHold || '0' },
              { item: '库存、订单与闪兑合计应冻结', value: s.expectedHold },
              { item: '资金账户实际冻结', value: s.fundingHeld },
              { item: 'U 商实缴保证金', value: s.bond },
              { item: '保证金流水累计余额', value: s.bondJournal },
              { item: '待复核赔付占用', value: s.reserved }
            ],
            [
              ['item', '核对项目'],
              ['value', 'USDT']
            ]
          ),
          note('订单动态与会话已读记录差异 '+(s.activityDifferences ?? '—')+' 项'),
          note('实缴低于审核额度的 U 商 ' + s.belowRequired + ' 个'),
          note(
            '快捷订单 ' +
              s.expressOrders +
              ' 笔 · 报价差异 ' +
              s.expressDifferences +
              ' 项 · 未结计数差异 ' +
              s.activeTakerDifferences +
              ' 项 · 通道报价索引差异 ' +
              s.channelBookDifferences +
              ' 项'
          ),
          note('人民币金额核对 '+s.fiatOrders+' 笔 · 单价、数量与应付金额差异 '+s.fiatAmountDifferences+' 项'),
          note('自选广告成交 '+s.selectedOfferOrders+' 笔 · 原报价与订单差异 '+s.selectedOfferDifferences+' 项'),
          ...(s.floatingOrders===undefined?[]:[note('浮动定价 · 参考行情 '+s.referenceSamples+' 条 · 在线广告 '+s.floatingAds+' 条 · 成交建单 '+s.floatingOrders+' 笔 · 核对差异 '+s.floatingDifferences+' 项')]),
          ...(s.expressReceivingAtQuote === undefined ? [] : [note('快捷收款资料 · 报价时核对 ' +
            s.expressReceivingAtQuote+' 笔 · 下单时选定 '+s.expressReceivingAtConfirmation+' 笔 · 差异 '+s.expressReceivingDifferences+' 项')]),
          note('生效中的交易对手屏蔽 '+s.blockedRelationships+' 项 · 已核对新订单 '+s.checkedCounterpartyOrders+' 笔 · 交易对手差异 '+s.counterpartyDifferences+' 项'),
          note('有成交条件的广告版本 '+(s.experienceAds??0)+' 个 · 已核验下单资格 '+(s.experienceOrders??0)+' 笔 · 成交单数差异 '+(s.experienceDifferences??0)+' 项'),
          note('三天保证金保障 '+s.fastGuarantees+' 笔 · 担保、赔付与凭证差异 '+s.fastGuaranteeDifferences+' 项'),
          note('主动下单名额回执 '+(s.takerAdmissions??0)+' 笔 · 接单差异 '+(s.takerSlotDifferences??0)+' 项'),
          note('商家营业变更 '+(s.businessEvents??0)+' 次 · 接单、下架与库存差异 '+(s.businessDifferences??0)+' 项'),
          note('广告变更 ' + s.adChanges + ' 次 · 广告版本与库存流水差异 ' + s.adDifferences + ' 项'),
          note('公开交易评价 '+(s.feedbackCount||0)+' 条 · 复核申请 '+(s.feedbackAppeals||0)+' 次 · 评价差异 '+(s.feedbackDifferences||0)+' 项'),
          note('少付款记录 '+(s.shortfallEvents || 0)+' 条 · 已核实补齐 '+(s.shortfallsConfirmed || 0)+' 单 · 差异 '+(s.shortfallDifferences || 0)+' 项'),
          note('人民币退款登记 '+(s.fiatRefunds || 0)+' 笔 · 买方已确认 '+(s.confirmedFiatRefunds || 0)+' 笔 · 退款核对差异 '+(s.fiatRefundDifferences || 0)+' 项'),
          note('单笔多付记录 '+(s.overpayments||0)+' 笔 · 待结差额售后 '+(s.openOverpaymentReviews||0)+' 件 · 对账差异 '+(s.overpaymentDifferences||0)+' 项'),
          note('待卖方核收 '+s.waitingForRelease+' 笔 · 买方主动提醒 '+s.releaseReminders+' 次 · 核收与用时差异 '+s.releaseNoticeDifferences+' 项'),
          note('卖方到账登记 '+(s.incomingRecords || 0)+' 笔 · 已用于放币 '+(s.incomingReleases || 0)+' 笔 · 到账记录差异 '+(s.incomingDifferences || 0)+' 项'),
          note('在用收款方式 '+s.activePaymentMethods+' 个 · 已按保存账户收款 '+s.routedOrders+' 单 · 资料版本差异 '+s.paymentMethodDifferences+' 项'),
          note(
            '商家退保 ' +
              s.merchantExits +
              ' 笔 · 保证金、退回库存和售后记录差异 ' +
              s.exitDifferences +
              ' 项'
          ),
          note(
            '订单取消记录 '+s.cancellations+' 笔 · 取消与到期队列差异 '+s.cancellationDifferences+' 项 · 托管申诉协商 ' + s.escrowAppeals + ' 笔 · 案件与本金状态记录差异 ' + s.appealDifferences + ' 项'
          ),
          el('h3', {}, '核账差异 ' + s.mismatches + ' 项'),
          items.length
            ? table(items, [
                ['user', '账户 ID'],
                ['order', '关联订单'],
                ['reference', '核对参考编号'],
                ['refund', '退款差异线索'],
                ['ad', '关联广告'],
                [
                  'channel',
                  '支付通道',
                  (v) => ({ bank: '银行卡', wechat: '微信支付', alipay: '支付宝' })[v] || '—'
                ],
                ['checks', '差异项', (flags) => flags.map((x) => checks[x] || x).join('、')],
                ['convertHold', '限价闪兑占用'],
                ['expectedHold', '应冻结'],
                ['fundingHeld', '实际冻结'],
                ['bond', '实缴保证金'],
                ['bondJournal', '保证金流水余额'],
                ['bondFree', '保证金可用额'],
                ['journalFree', '流水可用额'],
                ['reserved', '赔付占用']
              ])
            : note('所有相关账户的托管款与保证金均核对一致。'),
          s.mismatches > sampleLimit
            ? note('已显示前 ' + sampleLimit + ' 项，完整差异可用后端 audit-c2c 命令导出。')
            : null
        )
      )
    } catch (e) {
      if (current(v)) {
        content.replaceChildren()
        error.textContent = e.message
      }
    } finally {
      if (current(v)) refresh.disabled = false
    }
  }
  async function render() {
    clearTimeout(timer)
    const v = ++generation
    error.textContent = ''
    controls.replaceChildren(
      ...[
        ['escrow', '托管申诉'],
        ['after_sale', '已结订单售后']
      ].map(([p, label]) =>
        button(label, () => filter(p, 'open'), 'btn small' + (p === phase ? ' primary' : ''))
      ),
      ...[
        ['open', '待处理'],
        ['closed', '已结案']
      ].map(([s, label]) =>
        button(label, () => filter(phase, s), 'btn small' + (s === state ? ' primary' : ''))
      ),
      ...(phase === 'escrow' && state === 'open' && !selected
        ? Object.entries(lanes).map(([k, label]) =>
            button(
              label,
              () => {
                lane = k
                trail = []
                render()
              },
              'btn small' + (lane === k ? ' primary' : '')
            )
          )
        : []),
      ...(user.role === 'admin' ? [button('托管对账', reconcile, 'btn small'),button('三天保障记录',()=>guarantees(),'btn small')] : [])
    )
    await run(async () => {
      if (selected) {
        const r = await api('/c2c/reviews/' + selected)
        if (current(v)) {
          renderDetail(r)
          const bond=r.fiatRefund?.excessBond
          if(r.review.state==='open' && bond?.claim && !bond.accepted) timer=setTimeout(render,5000)
        }
      } else {
        const before = trail[trail.length - 1],
          page = await api(
            '/c2c/reviews?phase=' +
              phase +
              '&state=' +
              state +
              '&limit=30' +
              (phase === 'escrow' && state === 'open' && lane !== 'all' ? '&lane=' + lane : '') +
              (before ? '&before=' + before : '')
          )
        if (!current(v)) return
        content.replaceChildren(
          table(
            page.items,
            [
              ['seq', '案件'],
              ['issue', '事由', (x) => issues[x]],
              ['buyer', '买方'],
              ['seller', '卖方'],
              ['quantity', 'USDT'],
              ['fiat', 'CNY', (amount) => yuan.format(amount)],
              ['method', '支付方式'],
              ['restricted', '安全复核', (v) => (v ? '是' : '—')],
              ...(phase === 'escrow'
                ? [
                    [
                      'appeal',
                      '协商进度',
                      (a, r) =>
                        r.state === 'closed' ? results[r.result] || '已结案' : lanes[a?.stage] || '客服核验'
                    ]
                  ]
                : []),
              ['orderState', '原单', status],
              ['created', '建立时间', date]
            ],
            (r) => [
              button(
                '处理记录',
                () => {
                  selected = r.seq
                  render()
                },
                'btn small'
              )
            ]
          ),
          el(
            'div',
            { class: 'toolbar' },
            trail.length
              ? button('上一页', () => {
                  trail.pop()
                  render()
                })
              : null,
            page.next
              ? button('下一页', () => {
                  trail.push(page.next)
                  render()
                })
              : null
          )
        )
        timer = setTimeout(render, 9000)
      }
    })
  }
  function renderDetail(d) {
    const r = d.review,
      open = r.state === 'open',
      after = r.phase === 'after_sale',
      pending = r.claim?.state === 'pending'
    const rows = el(
      'section',
      { class: 'panel case-work' },
      el('h2', {}, '复核 #' + r.seq + ' · ' + issues[r.issue]),
      note(
        '订单 ' +
          r.order +
          ' · ' +
          status(r.orderState) +
          ' · ' +
          r.quantity +
          ' USDT · ¥' +
          yuan.format(r.fiat) +
          ' · ' +
          r.method
      ),
      note('买方 ' + r.buyer + '　卖方 ' + r.seller + '　U 商 ' + r.merchant),
      d.fastGuarantee ? fastNote(d.fastGuarantee,d.canInspect) : null,
      open && r.appeal ? note('协商进度　' + lanes[r.appeal.stage]) : null,
      user.role === 'admin' || d.assigned
        ? button('订单回执', () => orderReceipt(r.order), 'btn small')
        : null,
      note(
        '建立于 ' +
          date(r.created) +
          (r.restricted ? ' · 安全复核要求独立确认' : '') +
          (r.originState === 'unknown' ? '' : ' · 发起时 ' + status(r.originState))
      ),
      r.paymentReference
        ? note(
            '联调付款回执 ' +
              r.paymentReference +
              (r.refundReference ? ' · 原路退款 ' + r.refundReference : '')
          )
        : null,
      r.conclusion ? note((results[r.result] || '结案') + ' · ' + r.conclusion) : null,
      r.appeal?.replyDueMs ? note('交易对方回复截止 ' + date(r.appeal.replyDueMs / 1000)) : null,
      r.appeal?.response
        ? note(
            '交易对方回复' +
              (r.appeal.response === 'agreed' ? '已达成一致' : '协商失败') +
              ' · ' +
              date(r.appeal.repliedMs / 1000)
          )
        : null,
      r.appeal?.handoff ? note(handoffs[r.appeal.handoff] + ' · ' + date(r.appeal.handoffMs / 1000)) : null,
      r.appeal?.withdrawnMs
        ? note(
            '撤回申诉 ' +
              date(r.appeal.withdrawnMs / 1000) +
              ' · 原申请人可在 ' +
              date(r.appeal.reopenAtMs / 1000) +
              ' 再次申诉'
          )
        : null,
      r.agreement ? note('双方待确认的和解内容　' + r.agreement.terms) : null
    )
    const actions = el('div', { class: 'toolbar' })
    async function room(party, go) {
      const reply = await act({ kind: 'c2c_review_room', review: r.seq, party })
      if (go) openTicket(reply.ticket)
      else await render()
    }
    for (const [party, name] of [
      ['buyer', '买方'],
      ['seller', '卖方']
    ]) {
      if (open && !d.assigned)
        actions.append(button('接待' + name, () => run(() => room(party, false)), 'btn small'))
      actions.append(button(name + '会话', () => run(() => room(party, true)), 'btn small'))
    }
    rows.append(actions, el('h3', {}, '付款凭证'))
    if (d.notices?.length)
      rows.insertBefore(
        el(
          'div',
          { class: 'stack' },
          el('h3', {}, '申诉通知投递'),
          table(d.notices, [
            ['party', '收件方', (v) => (v === 'buyer' ? '买方' : '卖方')],
            [
              'event',
              '通知',
              (v) =>
                ({
                  reply: '待回应',
                  agreement: '已达成一致',
                  staff: '转客服',
                  withdrawn: '已撤回',
                  settled: '已结案'
                })[v]
            ],
            [
              'state',
              '投递进度',
              (v, n) =>
                v === 'sent'
                  ? n.transport === 'local-mailbox'
                    ? '已投递至开发信箱'
                    : '邮件服务已接收'
                  : {
                      queued: n.attempts ? '等待重试' : '等待投递',
                      sending: '投递中',
                      obsolete: '进度已更新',
                      unbound: '尚未绑定邮箱'
                    }[v]
            ],
            ['deliveredMs', '投递时间', (v) => (v ? date(v / 1000) : '—')]
          ])
        ),
        actions
      )
    if(d.shortfall?.check) rows.insertBefore(shortfallPanel(d,{admin:user.role==='admin',act,refresh:render,current:()=>alive && selected===r.seq}),actions)
    if(d.fiatRefund) rows.insertBefore(refundPanel(d,{admin:user.role==='admin',act,refresh:render,current:()=>alive && selected===r.seq}),actions)
    if (!d.evidence.length)
      rows.append(
        note(d.assigned || user.role === 'admin' ? '尚无图片凭证' : '接待案件后可核对当事人提交的图片。')
      )
    const images = el('div', { class: 'toolbar' }),
      preview = el('div', { class: 'proof-preview' })
    for (const item of d.evidence)
      images.append(
        button(
          item.sender + ' · ' + date(item.created),
          () =>
            run(async () => {
              const v = generation,
                data = await api('/c2c/reviews/' + r.seq + '/evidence/' + item.id)
              if (current(v) && data.mime === 'image/jpeg')
                preview.replaceChildren(
                  el('img', { src: 'data:image/jpeg;base64,' + data.base64, alt: '当事人提交的订单凭证' }),
                  button('收起图片', () => preview.replaceChildren())
                )
            }),
          'btn small'
        )
      )
    rows.append(images, preview)
    const settle = el('div', { class: 'toolbar' })
    if (r.claim)
      rows.append(
        note(
          '最近方案　' +
            dispositions[r.claim.disposition] +
            ' · 保证金 ' +
            r.claim.amount +
            ' USDT · ' +
            ({ pending: '待复核', approved: '已通过', withdrawn: '已撤回', rejected: '已退回' }[
              r.claim.state
            ] || r.claim.state)
        )
      )
    if (open && d.assigned && !pending && (!d.fiatRefund?.excessDue || (d.fiatRefund.excessBond && !d.fiatRefund.active)))
      settle.append(
        button(after ? '提出保证金赔付' : '提出结算方案', () => {
          const opts = after
            ? [['bond_only', dispositions.bond_only]]
            : [
                ['resolve_release', dispositions.resolve_release],
                ['resolve_refund', dispositions.resolve_refund]
              ]
          dialog(
            '提出独立复核方案',
            [
              { key: 'disposition', label: '处理方式', options: opts },
              {
                key: 'quantity',
                value: d.fiatRefund?.excessBond?.quantity,
                label: '赔付保证金 USDT',
                placeholder: r.restricted && !after ? '仅结算托管款时填 0' : '填写实际赔付数量'
              },
              { key: 'reason', label: '内部核验依据', area: true }
            ],
            '提交复核',
            async (fields) => {
              await act({ kind: 'bond_propose', order: r.order, review: r.seq, refundCheck:d.fiatRefund?.check??null, shortfallCheck:d.shortfall?.check??null, ...fields })
              await render()
            }, settlementNote(d)
          )
        })
      )
    if (open && pending && r.claim.proposer === user.id)
      settle.append(
        button('撤回方案', () => {
          dialog('撤回待复核方案', [{ key: 'reason', label: '原因', area: true }], '确认撤回', async (f) => {
            await act({ kind: 'bond_withdraw', id: r.claim.id, ...f })
            await render()
          })
        })
      )
    if (open && pending && user.role === 'admin' && r.claim.proposer !== user.id) {
      for (const [key, label] of [
        ['approved', '批准执行'],
        ['rejected', '退回方案']
      ].filter(([key])=>key!=='approved'||!d.fiatRefund?.excessDue||d.fiatRefund.excessBond?.accepted))
        settle.append(
          button(label, () => {
            dialog(
              label + ' · ' + dispositions[r.claim.disposition] + ' · 保证金 ' + r.claim.amount + ' USDT',
              [{ key: 'reason', label: '独立核验意见', area: true }],
              label,
              async (f) => {
                await act({ kind: 'bond_review', id: r.claim.id, decision: key, refundCheck:d.fiatRefund?.check??null, shortfallCheck:d.shortfall?.check??null, ...f })
                await render()
              }, settlementNote(d)
            )
          })
        )
    }
    if (open && after && !pending && (d.assigned || user.role === 'admin') && (!d.fiatRefund?.excessDue || d.fiatRefund.expected.state==='confirmed'))
      settle.append(
        button('记录核验结果并结案', () => {
          dialog(
            '售后核验结案',
            [{ key: 'reason', label: '双方可见的结案说明', area: true }],
            '确认结案',
            async (f) => {
              await act({ kind: 'c2c_review_close', review: r.seq, refundCheck:d.fiatRefund?.check??null, shortfallCheck:d.shortfall?.check??null, ...f })
              await render()
            }, settlementNote(d)
          )
        })
      )
    rows.append(settle)
    content.replaceChildren(
      el(
        'div',
        { class: 'toolbar' },
        button('返回案件列表', () => {
          selected = ''
          render()
        }),
        button('刷新进度', render)
      ),
      rows
    )
  }
  render()
  return () => {
    alive = false
    generation++
    clearTimeout(timer)
    host.replaceChildren()
  }
}
