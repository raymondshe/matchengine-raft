import {publicFloat,sameFloat} from '../utils/floatingPrice.js'
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { pendingFingerprint } from '../utils/pending.js'
import { publicOfferTerms, selectedReceiptMatches } from '../utils/selectedOffer.js'
import { matchesExpressReceiving, publicExpressReceiving } from '../utils/c2cExpress.js'
import { validCancelId } from '../utils/c2cCancellation.js'
import { fastActions,isFastAction,fastApproval,matchesFastReceipt } from '../utils/c2cFast.js'
import {shortActions,shortAck} from '../utils/c2cShortfall.js'
const customerShortActions = Object.fromEntries(Object.entries(shortActions).filter(([key])=>key!=='dismiss').map(([key,label])=>['short_'+key,label]))
const caseAction = action => /^(appeal_|refund_|short_)/.test(action)
const needsCode = action => action==='release' || isFastAction(action)

import {releaseRemindTerms,matchesReleaseReminder} from '../utils/c2cReleaseWait.js'

export const c2cActions = {
  ...fastActions, ...customerShortActions,
  release_remind:'提醒卖方核收',
  refund_report:'登记原路退款',refund_contest:'提出退款异议',refund_confirm:'确认退款到账',refund_withdraw:'撤回退款登记',
  create: '创建订单',
  testpay: '测试付款',
  paid: '登记付款',
  release: '核实收款并放币',
  cancel: '取消订单',
  cancel_accept:'同意取消',cancel_withdraw:'撤回取消申请',
  dispute: '发起申诉',
  appeal_reply: '回复申诉',
  appeal_escalate: '请求客服介入',
  appeal_withdraw: '撤回申诉'
}
export function operationTerms(body) {
  const fast=body.kind==='c2c_fast_settle' ? fastApproval(body) : null
  const appealActions = {
    ...Object.fromEntries(Object.keys(customerShortActions).map(key=>['c2c_'+key,key])),
    c2c_fast_settle:body.terms?.action,
    c2c_release_remind:'release_remind',
    c2c_refund_report:'refund_report',c2c_refund_contest:'refund_contest',c2c_refund_confirm:'refund_confirm',c2c_refund_withdraw:'refund_withdraw',
    c2c_appeal_reply: 'appeal_reply',
    c2c_appeal_escalate: 'appeal_escalate',
    c2c_appeal_withdraw: 'appeal_withdraw'
  }
  const action =
    ['p2p_order','c2c_take_offer'].includes(body.kind)
      ? 'create'
      : body.kind === 'sandbox_pay'
        ? 'testpay'
        : body.kind === 'p2p_step'
          ? body.step
          : appealActions[body.kind]
  if (!Object.prototype.hasOwnProperty.call(c2cActions, action)) throw Error('未知 C2C 操作')
  const target = action === 'create' ? body.ad : body.id
  if (!target) throw Error('缺少订单或广告编号')
  if (caseAction(action) && !/^[1-9]\d*$/.test(body.review || ''))
    throw Error('缺少有效的托管申诉编号')
  if (action.startsWith('short_') && (!Number.isSafeInteger(body.revision) || body.revision < 0)) throw Error('补款证据版本无效')
  const decision = ['cancel_accept','cancel_withdraw'].includes(action)
  if(decision && !validCancelId(body.request))throw Error('取消申请编号无效')
  const terms = Object.keys(body)
    .filter((k) => k !== 'verification')
    .sort()
    .map((k) => [k, body[k]])
  return {
    action,
    target,
    ...(fast ? {fast}:{}),
    ...(action.startsWith('short_') ? {revision:body.revision} : {}),
    ...(body.kind==='c2c_take_offer'?{approved:publicOfferTerms(body.approved)}:{}),
    ...(body.kind==='p2p_order' && body.remarks ? {remarksHash:pendingFingerprint(body.remarks)} : {}),
    ...(body.kind==='p2p_order' && body.expressReceiving ? {expressReceiving:publicExpressReceiving(body.expressReceiving)} : {}),
    ...(body.kind==='p2p_order' && body.floatingPrice ? {floatingPrice:publicFloat(body.floatingPrice,body.expectedPrice)} : {}),
    ...(action==='release_remind' ? releaseRemindTerms(body) : {}),
    ...(decision ? {request:body.request}:{}),
    ...(action==='cancel' && body.expectedOutcome ? {expectedOutcome:body.expectedOutcome}:{}),
    signature: pendingFingerprint(JSON.stringify(terms)),
    ...(caseAction(action) ? { review: String(body.review) } : {})
  }
}

export function useC2cOperations(owner, { token, origin, request, store, newKey, posted, legacy, forget }) {
  const entries = shallowRef([]),
    error = ref(''),
    result = shallowRef(null),
    busy = ref(false)
  const key = computed(
    () => 'exchange.c2c.operations.v1.' + pendingFingerprint(JSON.stringify([origin, owner.value]))
  )
  const drafts = new Map()
  let generation = 0
  function load() {
    const saved = store.get(key.value)
    return Array.isArray(saved)
      ? saved.filter(
          (e) => e?.nonce && e.target && Object.prototype.hasOwnProperty.call(c2cActions, e.action)
        )
      : []
  }
  function write(entry, remove = false) {
    const rows = load().filter((e) => e.nonce !== entry.nonce)
    if (!remove) rows.push(entry)
    if (rows.length) store.set(key.value, rows)
    else store.remove(key.value)
    entries.value = rows
    if (remove) {
      drafts.delete(entry.nonce)
      if (entry.legacyKey) forget?.(entry.legacyKey, entry.nonce)
    }
  }
  function prepare(body) {
    if (!owner.value || !token.value) throw Error('请先登录当前交易账户')
    const terms = operationTerms(body)
    const existing = load().find((e) => e.action === terms.action && e.target === terms.target)
    if (existing && existing.signature !== terms.signature)
      throw Error('此订单或广告还有一笔待核对操作，请先查询原回执')
    const old = existing ? null : legacy?.(body)
    const item = existing || {
      ...terms,
      nonce: old?.nonce || newKey(),
      phase: 'ready',
      ...(old ? { legacyKey: old.key } : {})
    }
    if (!existing) write(item)
    const intent = { ...body }
    delete intent.verification
    drafts.set(item.nonce, intent)
    return item
  }
  function accepted(entry, ack, order, notify) {
    const id = order || (entry.action === 'create' ? ack?.id : entry.target)
    if (!id) throw Error('未收到有效订单回执')
    if (isFastAction(entry.action) && (id!==entry.target || !matchesFastReceipt(ack,entry,owner.value)))
      throw Error('保证金回执与当前订单、凭证或金额不一致')
    if (
      caseAction(entry.action) &&
      (id !== entry.target ||
        ack?.id !== id ||
        ack?.owner !== owner.value ||
        !/^[1-9]\d*$/.test(ack?.review || '') ||
        (entry.review && ack.review !== entry.review))
    )
      throw Error('申诉回执与当前账户或订单不一致')
    if(entry.approved && (ack?.id!==id || ack?.fiat!==entry.approved.fiat || !selectedReceiptMatches(ack.offerQuote,entry.approved)))throw Error('回执与已确认的广告报价不符')
    if (entry.floatingPrice && !sameFloat(ack?.floatingPrice,entry.floatingPrice))
      throw Error('快捷回执的浮动参考价与原报价不符')
    if (entry.expressReceiving && (ack?.remarks === undefined ? undefined : pendingFingerprint(ack.remarks)) !== entry.remarksHash)
      throw Error('快捷回执与已确认的商家交易条款不一致')
    if (entry.expressReceiving && (ack?.id !== id || !matchesExpressReceiving(ack.expressReceiving, entry.expressReceiving)))
      throw Error('快捷回执与已核对的收款资料不一致，请查询原回执')
    if (entry.action==='release_remind' && !matchesReleaseReminder(ack,entry,owner.value)) throw Error('核收提醒回执与本单不符')
    if (entry.action.startsWith('short_') && !shortAck(ack,entry,owner.value)) throw Error('补款回执与本次证据版本不一致')
    if (entry.action.startsWith('refund_') && (ack.action!==entry.action.slice(7) || !Number.isSafeInteger(ack.revision) || ack.revision<1 || !/^[a-f0-9]{64}$/.test(ack.commitment || '')))
      throw Error('退款回执与本次操作不一致')
    if ((entry.request || entry.expectedOutcome) && (id!==entry.target || ack?.id!==id || ack?.owner!==owner.value ||
        !validCancelId(ack?.request) || (entry.request && entry.request!==ack.request) ||
        (entry.expectedOutcome && ack.outcome!==entry.expectedOutcome) ||
        (entry.action==='cancel_accept' && ack.outcome!=='accepted') || (entry.action==='cancel_withdraw' && ack.outcome!=='withdrawn')))
      throw Error('取消回执与当前账户或申请不一致')
    write(entry, true)
    result.value = { id, action: entry.action, target: entry.target }
    error.value = ''
    posted?.(result.value, ack, notify)
  }
  async function reconcile(entry, close, notify = false) {
    const version = generation
    const receipt = await request(
      '/c2c/operations/' + (close ? 'abandon' : 'receipt'),
      'POST',
      {
        action: entry.action,
        target: entry.target,
        ...(entry.legacyKey && drafts.has(entry.nonce) ? { intent: drafts.get(entry.nonce) } : {})
      },
      entry.nonce
    )
    if (version !== generation) return
    if (
      receipt.owner !== owner.value ||
      receipt.operation !== entry.nonce ||
      receipt.target !== entry.target ||
      receipt.action !== entry.action
    )
      throw Error('回执与当前账户或委托不一致')
    if (receipt.status === 'posted') {
      accepted(entry, receipt.item, receipt.order, notify)
      return 'posted'
    }
    if (receipt.status === 'abandoned') {
      write(entry, true)
      error.value = '本次提交已结束'
      return 'abandoned'
    }
    if (receipt.status === 'needs_terms') {
      write({ ...entry, phase: 'legacy' })
      error.value = '请在原订单或广告输入原操作内容，核对升级前的回执。'
      return 'needs_terms'
    }
    if (receipt.status !== 'missing') throw Error('回执状态无效')
    write({ ...entry, phase: 'missing' })
    return 'missing'
  }
  async function check(entry, close = false) {
    if (busy.value) return
    busy.value = true
    error.value = ''
    const v = generation
    try {
      const status = await reconcile(entry, close)
      if (v === generation && status === 'missing')
        error.value = '尚无已提交回执，可按原编号继续或结束本次提交。'
      return status
    } catch (e) {
      if (v === generation) error.value = e.message
    } finally {
      if (v === generation) busy.value = false
    }
  }
  async function submit(body, proof) {
    if (busy.value) return false
    const version = generation
    let entry
    error.value = ''
    try {
      entry = prepare(body)
      if (entry.phase === 'sending') throw Error('请先查询原回执')
      busy.value = true
      write({ ...entry, phase: 'sending' })
      const ack = await request(
        '/command',
        'POST',
        proof ? { ...body, verification: proof } : body,
        entry.nonce
      )
      if (version !== generation) return false
      accepted(entry, ack, null, true)
      return true
    } catch (e) {
      if (version !== generation) return false
      error.value = e.message
      if (entry && e.status >= 400 && e.status < 500 && e.status !== 401) {
        const message = e.message
        try {
          const state = await reconcile(entry, !needsCode(entry.action))
          if (state === 'posted') return true
          if (version === generation) error.value = message
        } catch {
          if (version === generation) error.value = message + '。请查询原回执。'
        }
      }
      return false
    } finally {
      if (version === generation) busy.value = false
    }
  }
  function retry(entry) {
    const body = drafts.get(entry.nonce)
    if (needsCode(entry.action) || !body) return false
    return submit(body)
  }
  function canRetry(entry) {
    return entry.phase === 'missing' && !needsCode(entry.action) && drafts.has(entry.nonce)
  }
  watch(
    [owner, token],
    async () => {
      const v = ++generation
      drafts.clear()
      error.value = ''
      result.value = null
      busy.value = false
      entries.value = owner.value && token.value ? load() : []
      const unresolved = entries.value.filter((e) => e.phase === 'sending')
      if (unresolved.length) {
        busy.value = true
        try {
          for (const e of unresolved) {
            if (v !== generation) break
            await reconcile(e, false)
          }
        } catch (e) {
          if (v === generation) error.value = e.message
        } finally {
          if (v === generation) busy.value = false
        }
      }
    },
    { immediate: true, flush: 'sync' }
  )
  onScopeDispose(() => {
    generation++
    drafts.clear()
  })
  return { entries, error, result, busy, prepare, submit, check, retry, canRetry }
}
