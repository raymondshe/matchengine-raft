import { incomingCents, incomingReference, incomingTime } from './c2cIncoming.js'
export const shortStates = {
  reported: '等待买方核对差额',
  accepted: '等待买方补付',
  sent: '等待卖方核收入账',
  confirmed: '卖方已确认足额',
  contested: '存在异议',
  withdrawn: '卖方已撤回',
  dismissed: '管理员已驳回',
}
export const shortActions = {
  report: '登记少付款',
  accept: '确认差额',
  sent: '登记补付流水',
  confirm: '确认补款到账',
  contest: '提出补款异议',
  withdraw: '撤回少付款登记',
  dismiss: '驳回补款申请',
}
const states = {
  report: 'reported',
  accept: 'accepted',
  sent: 'sent',
  confirm: 'confirmed',
  contest: 'contested',
  withdraw: 'withdrawn',
  dismiss: 'dismissed',
}
const owns = (v, k) => Object.prototype.hasOwnProperty.call(v, k)
const seq = (s) => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
export function validShortfall(info, order, review) {
  if (
    !info ||
    info.order !== order ||
    info.review !== review ||
    !seq(review) ||
    !['alipay', 'wechat', 'bank'].includes(info.channel) ||
    !['escrow', 'after_sale'].includes(info.phase) ||
    !incomingCents(info.fiat) ||
    !Number.isSafeInteger(info.earliest) ||
    !['open', 'restricted', 'refundActive', 'alreadySettled'].every((k) => typeof info[k] === 'boolean')
  )
    return false
  if (!info.check)
    return (
      info.original === null &&
      info.sent === null &&
      info.confirmed === null &&
      info.latest === null &&
      info.outstanding === null
    )
  const due = incomingCents(info.outstanding),
    first = incomingCents(info.original?.amount)
  return (
    Number.isSafeInteger(info.check.revision) &&
    info.check.revision > 0 &&
    owns(shortStates, info.check.state) &&
    info.latest?.revision === info.check.revision &&
    info.latest.state === info.check.state &&
    !!first &&
    !!due &&
    first + due === incomingCents(info.fiat) &&
    info.original.state === 'reported' &&
    (!info.sent || (info.sent.state === 'sent' && incomingCents(info.sent.amount) === due)) &&
    (!info.confirmed ||
      (info.sent &&
        info.check.state === 'confirmed' &&
        info.confirmed.state === 'confirmed' &&
        incomingCents(info.confirmed.amount) === due))
  )
}
export function shortCommand(info, action, form, now = Date.now()) {
  if (!validShortfall(info, info?.order, info?.review) || !info.open || !owns(shortActions, action))
    throw Error('请刷新当前复核案件')
  const body = {
    kind: 'c2c_short_' + action,
    id: info.order,
    review: info.review,
    revision: info.check?.revision ?? 0,
  }
  if (['withdraw', 'contest', 'dismiss'].includes(action)) {
    const reason = String(form.reason || '').trim()
    if (!reason || reason.length > 500) throw Error('请填写 500 字内的核验说明')
    return { ...body, reason }
  }
  if (!form.checked) throw Error('请先逐项核对订单和本人实际账单')
  if (action === 'accept')
    return { ...body, original: info.original.amount, amount: info.outstanding, checked: true }
  const cents = incomingCents(form.amount),
    reference = incomingReference(form.reference),
    happened = incomingTime(form.time)
  if (
    !cents ||
    (action === 'report' ? cents >= incomingCents(info.fiat) : cents !== incomingCents(info.outstanding))
  )
    throw Error('请核对本次实际人民币金额，最多保留两位小数')
  if (!reference || !seq(form.evidence)) throw Error('请填写流水号并选择本人在本案上传的凭证')
  if (
    !Number.isSafeInteger(happened) ||
    happened < (action === 'confirm' ? info.sent?.happened : info.earliest) ||
    happened > Math.floor(now / 1000)
  )
    throw Error('请填写原支付账单上的北京时间，精确到秒')
  if (
    action === 'confirm' &&
    (reference === info.original?.reference || form.evidence === info.original?.evidence)
  )
    throw Error('补款须使用另一笔入账流水和凭证')
  if (action === 'report' && info.priorFull && (!form.correctsFull || info.priorFull.reference !== reference))
    throw Error('请核实先前的足额记录并确认更正同一笔流水')
  return {
    ...body,
    channel: info.channel,
    amount: String(form.amount).trim(),
    reference,
    happened,
    evidence: form.evidence,
    checked: true,
    ...(action === 'confirm' ? { checkedDifference: form.checkedDifference === true } : {}),
    ...(info.priorFull && action === 'report' ? { correctsFull: true } : {}),
  }
}
export function shortAck(ack, entry, owner) {
  return (
    ack?.id === entry.target &&
    ack.owner === owner &&
    ack.review === entry.review &&
    ack.state === states[entry.action.slice(6)] &&
    ack.revision === entry.revision + 1 &&
    seq(ack.event) &&
    Number.isSafeInteger(ack.round) &&
    ack.round > 0 &&
    ack.round <= ack.revision &&
    /^[a-f0-9]{64}$/.test(ack.commitment || '')
  )
}
export function shortPayment(p, info, owner) {
  return (
    !!p &&
    info?.check?.state === 'accepted' &&
    p.owner === owner &&
    p.order === info.order &&
    p.review === info.review &&
    p.revision === info.check.revision &&
    p.channel === info.channel &&
    p.amount === info.outstanding &&
    typeof p.instructions === 'string' &&
    Number.isSafeInteger(p.serverNow) &&
    (p.payee == null || p.payee.channel === p.channel) &&
    (!p.qr ||
      (p.payee?.hasQr &&
        p.qr.mime === 'image/png' &&
        typeof p.qr.base64 === 'string' &&
        p.qr.base64.length > 0))
  )
}

export function validReleaseAmounts(terms, order) {
  const proof = order?.shortfall
  if (!terms) return !proof?.confirmed
  const first = incomingCents(terms.original),
    supplement = incomingCents(terms.supplement)
  return (
    seq(terms.review) &&
    Number.isSafeInteger(terms.revision) &&
    terms.revision > 0 &&
    !!first &&
    !!supplement &&
    first + supplement === incomingCents(order?.fiat) &&
    (!proof ||
      (proof.check?.state === 'confirmed' &&
        proof.review === terms.review &&
        proof.check.revision === terms.revision &&
        proof.original?.amount === terms.original &&
        proof.confirmed?.amount === terms.supplement))
  )
}
