import {shortfallNote} from './c2c-shortfalls.js'
import {refundNote} from './c2c-refunds.js'
import {fastActions,fastNote} from './c2c-fast.js'
import { api, session } from './api.js'
import { orderLimitLabel } from './merchant-ads.js'
import { el, button, note, table, date, status, beijingTime } from './ui.js'

const events = {
  ...fastActions,
  create: '创建托管订单',
  paid: '买方标记已付款',
  appeal_withdrawn:'撤回申诉，恢复原订单',
  testpay: '联调付款到账',
  release: '卖方邮箱验证放币',
  cancel: '买方取消',cancel_accept:'卖方同意取消',cancel_timeout:'卖方确认到期',
  expiry: '付款到期',
  restriction: '账户安全复核',
  dispute: '提交申诉',
  resolve_release: '裁决放币',
  resolve_refund: '裁决退款'
}
const cancelStates={waiting:'等待卖方确认',direct:'买方取消',accepted:'卖方同意取消',automatic:'卖方超时确认',unanswered:'订单聊天未回复',withdrawn:'买方撤回申请',paid:'已登记付款',review:'进入托管复核',expired:'付款到期'}
const cancelReasons={buyer_cancel:'买方取消',buyer_changed:'改变计划',buyer_payment:'付款方式问题',seller_requested:'卖方要求取消',seller_details:'卖方收款信息有问题',seller_silent:'卖方未回复',unpaid_expiry:'付款到期'}
const roles = { buyer: '买方', seller: '卖方', staff: '工作人员' }
function mailState(n) {
  if (!n) return '—'
  if (n.state === 'sent') return n.transport === 'local-mailbox' ? '开发信箱已接收' : '邮件服务已接收'
  if (n.state === 'queued') return n.attempts ? '等待重试' : '等待投递'
  return {obsolete:'进度已更新',sending:'投递中',unbound:'未绑定邮箱'}[n.state] || '—'
}
function cancellationMail(items = []) {
  const events = {confirm:'确认请求',accepted:'同意取消',automatic:'确认到期',withdrawn:'撤回申请'}
  return items.map(n => [roles[n.party], events[n.event], mailState(n)].join(' · ')).join(' / ') || '—'
}
const destinations = {
  buyer: '买方资金账户',
  seller: '卖方资金账户可用余额',
  ad: '卖方广告库存',
  escrow: '平台托管中'
}
export function orderReceipt(order) {
  const modal = el('dialog', { class: 'c2c-receipt-dialog', 'aria-label': 'C2C 订单回执' })
  const content = el('div', { class: 'stack' })
  const sessionAtOpen = session()
  const pages=[],cancelPages=[],incomingPages=[],releasePages=[]
  let version=0
  function close() {
    modal.close()
  }
  modal.append(
    el('div', { class: 'panel-head' }, el('h2', {}, 'C2C 订单回执'), button('关闭', close, 'btn small')),
    content
  )
  document.body.append(modal)
  modal.addEventListener(
    'close',
    () => {
      removeEventListener('staff-logout', close)
      modal.remove()
    },
    { once: true }
  )
  addEventListener('staff-logout', close)
  modal.showModal()
  async function read() {
    const current=++version
    content.replaceChildren(note('正在读取订单…'))
    try {
      const cursor=pages[pages.length-1]
      const cc=cancelPages[cancelPages.length-1]
      const incoming=incomingPages[incomingPages.length-1]
      const release=releasePages[releasePages.length-1]
      const query=[release && 'releaseBefore='+encodeURIComponent(release),incoming && 'incomingBefore='+encodeURIComponent(incoming),cursor && 'before='+encodeURIComponent(cursor),cc && 'cancelBefore='+encodeURIComponent(cc)].filter(Boolean).join('&')
      const r = await api('/c2c/orders/' + encodeURIComponent(order)+(query?'?'+query:''))
      if (!modal.open || current!==version || sessionAtOpen !== session()) return
      if (r.id !== order || r.role !== 'staff') throw Error('回执与当前订单不一致')
      content.replaceChildren(
        el('strong', {}, r.quantity + ' USDT · ' + status(r.state)),
        note('订单 ' + r.id),
        ...(r.remarks ? [note('下单时的商家交易条款 · '+r.remarks)] : []),
        ...(r.experienceAtOrder ? [note('下单时的成交条件 · '+orderLimitLabel(r.experienceAtOrder.limits)+' · '+
          (r.experienceAtOrder.completed===undefined?'已核验下单资格':'当时已成交 '+r.experienceAtOrder.completed+' 单'))] : []),
        ...(r.fastGuarantee ? [fastNote(r.fastGuarantee,true)] : []),
        ...(r.shortfall?.original ? [shortfallNote(r.shortfall)] : []),
        ...(r.fiatRefund || (!r.sandbox && r.state==='refunded') ? [refundNote(r.fiatRefund)] : []),
        note('买方 ' + r.buyer + '　卖方 ' + r.seller),
        ...(r.adEdition ? [note('成交广告第 '+r.adEdition+' 版 · 付款时限 '+r.paymentMinutes+' 分钟')] : []),
        note(r.method + ' · ¥' + r.fiat + ' · 单价 ¥' + r.price),
        ...(r.floatingPrice?[note('浮动 '+(r.floatingPrice.basisPoints/100).toFixed(2)+'% · 参考价 ¥'+r.floatingPrice.rate+' · '+date(r.floatingPrice.asOf))]:[]),
        ...(r.receivingMethod ? [note('成交时收款方式 · 第 '+r.receivingMethod.revision+' 版'+(r.receivingMethod.masked?' · '+r.receivingMethod.masked:''))] : []),
        ...(r.offerQuote ? [note('自选广告报价 · 原输入 '+r.offerQuote.amount+' '+r.offerQuote.unit+' · 商家已缴担保 '+r.offerQuote.bond+' USDT'),
          note('报价编号 '+r.offerQuote.id+' · 确认时间 '+date(r.offerQuote.accepted/1000))] : []),
        ...(r.express ? [note('快捷报价 · 输入 ' + r.express.amount + ' ' + r.express.unit + ' · 商家担保 ' + r.express.bond + ' USDT'),
          note('报价编号 ' + r.express.id + ' · 确认时间 ' + date(r.express.accepted / 1000)),
          note(r.express.receiving ? (r.express.receiving.stage === 'quote' ? '报价时已核对' : '下单时选定') +
            ' · ' + (r.express.receiving.kind === 'saved' ? '常用收款方式第 '+r.express.receiving.revision+' 版' :
              r.express.receiving.kind === 'sandbox' ? '联调通道' : '本单收款说明') : '历史快捷报价')] : []),
        el('p', {}, '本金去向 · ' + (destinations[r.destination] || '查阅历史本金流水')),
        r.legacy ? note('历史订单记录始于 ' + date(r.created)) : document.createTextNode(''),
        table(r.events, [
          ['at', '时间', (v) => date(v / 1000)],
          ['action', '进度', (v, e) => events[v] || status(e.state)],
          ['actor', '操作方', (v) => roles[v] || '系统'],
          ['review','托管申诉编号'],
          ['reference', '买方填写的付款流水号']
        ]),
        r.nextEvent || pages.length ? el('div',{class:'toolbar'},
          r.nextEvent ? button('更早进度',()=>{pages.push(r.nextEvent);read()},'btn small') : null,
          pages.length ? button('较新进度',()=>{pages.pop();read()},'btn small') : null) : document.createTextNode(''),
        r.payment
          ? note(
              '联调通道回执 ' +
                r.payment.reference +
                (r.payment.refund ? ' · 原路退款 ' + r.payment.refund : '')
            )
          : document.createTextNode(''),
        ...(r.cancellations?.length ? [el('h3',{},'订单取消记录'),table(r.cancellations,[
          ['id','申请号'],['reason','取消原因',v=>cancelReasons[v]],['state','进度',v=>cancelStates[v]],
          ['openedMs','开始时间',v=>date(v/1000)],['dueMs','确认截止',v=>v?date(v/1000):'—'],
          ['endedMs','处理时间',v=>v?date(v/1000):'—'],['chat','留言序号'],['bucket','主动买单计数',v=>roles[v]||'—'],
          ['notices','交易通知',cancellationMail]
        ]),el('div',{class:'toolbar'},r.nextCancellation?button('更早取消记录',()=>{cancelPages.push(r.nextCancellation);read()},'btn small'):null,
          cancelPages.length?button('较新取消记录',()=>{cancelPages.pop();read()},'btn small'):null)] : []),
        ...(r.releaseWait ? [
          el('h3',{},'卖方核收进度'),
          note((r.releaseWait.active?'待核实到账':'本轮已结束')+' · '+(r.releaseWait.startedMs?beijingTime(r.releaseWait.startedMs):'历史付款时间未留存')),
          table(r.releaseWait.items,[
            ['atMs','时间',beijingTime],['event','记录',v=>({paid:'买方已报告付款',resumed:'恢复待核收',remind:'买方请求核实进度'})[v]],
            ['delivery','发给卖方的邮件',mailState]
          ]),
          el('div',{class:'toolbar'},
            r.releaseWait.next?button('更早核收通知',()=>{releasePages.push(r.releaseWait.next);read()},'btn small'):null,
            releasePages.length?button('较新核收通知',()=>{releasePages.pop();read()},'btn small'):null,
            button('刷新核收进度',read,'btn small'))
        ] : []),
        ...(r.incoming?.revision ? [el('h3',{},'卖方到账核对'),
          r.incoming.buyerReference ? note('买方填写的流水号　'+r.incoming.buyerReference) : null,
          table(r.incoming.history,[
            ['revision','版本'],['source','登记来源',v=>v==='statement'?'卖方账单':'卖方录入'],['amount','实收 CNY'],
            ['overpayment','多付差额',v=>v?'¥'+v.excess+(v.review?' · 售后 #'+v.review+(v.bondPaid?' 已用 USDT 赔付':v.reviewState==='closed'?' 已核对退款':' 待核对'):''):'—'],
            ['received','到账时间（北京时间）',v=>new Date(v*1000).toLocaleString('zh-CN',{timeZone:'Asia/Shanghai',hour12:false})],['reference','收款流水号',v=>v || '受限'],
            ['comparison','双方流水号',v=>({same:'一致',different:'不同',absent:'买方未填写'})[v]],
            ['reason','进度',(v,x)=>v?({wrong_entry:'录入有误已撤回',wrong_order:'订单有误已撤回',reversed:'已冲正'})[v]:x.usedForRelease?'已用于卖方放币':'已登记']
          ]),el('div',{class:'toolbar'},r.incoming.next?button('更早到账记录',()=>{incomingPages.push(r.incoming.next);read()},'btn small'):null,
            incomingPages.length?button('较新到账记录',()=>{incomingPages.pop();read()},'btn small'):null)].filter(Boolean) : []),
        el('h3', {}, '本单 USDT 流水'),
        table(r.movements, [
          ['seq', '流水号'],
          ['role', '账户', (v) => roles[v]],
          ['free', '可用变化'],
          ['held', '冻结变化'],
          ['reason', '原因']
        ])
      )
    } catch (e) {
      if (modal.open && current===version && sessionAtOpen === session())
        content.replaceChildren(el('p', { class: 'bad' }, e.message), button('重试', read, 'btn small'))
    }
  }
  read()
}
