import { incomingCents, incomingReference, incomingTime } from './c2cIncoming.js'

export const refundStates = {
  reported: '等待买方核实到账',
  contested: '买方有异议',
  confirmed: '买方已确认到账',
  withdrawn: '卖方已撤回',
  dismissed: '管理员已驳回',
  applied: '已随案件结案',
}
export const refundPurposes = { full: '整笔原路退款', combined:'首次实收与补款合计原路退款', excess: '原付款的多付差额', additional: '单独一笔重复付款' }

export function refundCommand(info, action, form, now = Date.now()) {
  if (!info?.open || !info.expected) throw Error('请刷新当前复核案件')
  const body = {
    kind: 'c2c_refund_' + action,
    id: info.order,
    review: info.review,
    expected: { ...info.expected },
  }
  if (['withdraw', 'contest', 'dismiss'].includes(action)) {
    const reason = String(form.reason || '').trim()
    if (!reason || reason.length > 500) throw Error('请填写 500 字内的核验说明')
    return { ...body, reason }
  }
  if (!['confirm', 'report'].includes(action)) throw Error('退款操作无效')
  const reporting = action === 'report'
  const amount = incomingCents(form.amount)
  const evidence = String(form.evidence || '')
  if (!/^[1-9]\d*$/.test(evidence)) throw Error('请选择本人在本案上传的凭证图片')
  if (!form.checked) throw Error(reporting ? '请核实已原路汇出' : '请核实原付款账户实际到账')
  const at = incomingTime(form.time)
  const earliest = reporting ? info.paired?.received || info.original?.received || info.earliest : info.latest?.sentAt
  if (!Number.isInteger(at) || !earliest || at < earliest || at > Math.floor(now / 1000))
    throw Error('请填写本单可核验范围内的北京时间，精确到秒')
  if (amount === null) throw Error('请填写精确到分的实际退款金额')
  const common = { ...body, channel: info.channel, amount: String(form.amount).trim(), evidence }
  if (!reporting) {
    const ref = incomingReference(form.receivedReference)
    if (!ref || amount !== incomingCents(info.latest?.amount))
      throw Error('请核对买方入账流水和实际收到的退款金额')
    return { ...common, receivedReference: ref, receivedAt: at, checked: true }
  }
  const basis = form.basis || 'original'
  if (info.excessDue && (basis !== 'original' || amount !== incomingCents(info.excessDue)))
    throw Error('本案须按原收款流水原路退回订单差额')
  const paid = incomingCents(form.paidAmount)
  const paidReference = incomingReference(form.paidReference),
    sentReference = incomingReference(form.sentReference)
  if (!paidReference || !sentReference || paidReference === sentReference)
    throw Error('请填写原收款和退款汇出的两笔流水号')
  const pair=info.paired
  if(pair){
    const first=incomingCents(pair.original),supplement=incomingCents(pair.supplement)
    if(!first || !supplement || first+supplement!==incomingCents(info.orderFiat) || !pair.firstReference || !pair.secondReference ||
      !/^[1-9]\d*$/.test(pair.review) || !Number.isSafeInteger(pair.revision) || pair.revision<1 ||
      [pair.firstReference,pair.secondReference].includes(sentReference))throw Error('请重新核对两笔原收款凭证')
    if((pair.refundBasis ?? (info.purpose==='excess'?'additional':'combined'))==='additional' ? (basis!=='additional' || [pair.firstReference,pair.secondReference].includes(paidReference)) :
        (basis!=='combined' || paid!==first+supplement || paidReference!==pair.firstReference))throw Error('退款依据与已核收的两笔流水不一致')
  }else if(basis!=='original' && basis!=='additional')throw Error('退款依据无效')
  if (
    !pair && basis === 'additional' &&
    !(info.purpose === 'excess' && info.original && paidReference !== info.original.reference)
  )
    throw Error('单独多付的一笔须使用与原订单收款不同的流水')
  if (
    !pair && basis === 'original' &&
    info.original &&
    (paidReference !== info.original.reference || paid !== incomingCents(info.original.amount))
  )
    throw Error('原收款金额和流水须与本单已登记的到账记录一致')
  const due = info.purpose === 'excess' && basis === 'original' ? paid - incomingCents(info.orderFiat) : paid
  if (!paid || amount !== due)
    throw Error(
      info.purpose === 'excess' && basis === 'original'
        ? '退款金额须等于原付款超出订单的差额'
        : '退款金额须覆盖本笔实收全额',
    )
  return {
    ...common,
    basis,
    paidReference,
    sentReference,
    paidAmount: String(form.paidAmount).trim(),
    sentAt: at,
    originalRoute: true,
    ...(pair?{shortfallSource:{review:pair.review,revision:pair.revision,original:pair.original,supplement:pair.supplement}}:{}),
  }
}
