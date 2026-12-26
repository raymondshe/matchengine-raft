import Decimal from 'decimal.js'

export const channelNames = { alipay: '支付宝', wechat: '微信支付', bank: '银行卡' }
const Money = Decimal.clone({ precision: 64 })
export function p2pQuote(offer, input, byFiat = false) {
  if (!offer || !input) return null
  const valid = byFiat ? /^(?:\d{1,12}(?:\.\d{1,2})?|\.\d{1,2})$/ : /^(?:\d{1,12}(?:\.\d{1,6})?|\.\d{1,6})$/
  if (typeof input !== 'string' || !valid.test(input))
    return { error: byFiat ? '人民币金额最多两位小数' : 'USDT 数量最多六位小数' }
  const entered = new Money(input)
  if (!entered.gt(0) || entered.gt('1000000000')) return { error: '输入金额超出范围' }
  try {
    const price = new Money(offer.price),
      min = new Money(offer.minimum),
      max = Money.min(offer.maximum, offer.remaining)
    if (!price.isFinite() || !price.gt(0) || min.lte(0) || min.dp() > 6 || max.dp() > 6 || max.lt(min))
      return { error: '报价已失效，请重新选择' }
    const cash = (q) => q.times(price).toDecimalPlaces(2, Decimal.ROUND_HALF_UP)
    let units = entered
    if (byFiat) {
      const floor = entered.div(price).toDecimalPlaces(6, Decimal.ROUND_DOWN)
      units = Money.max(min, Money.min(max, floor))
      if (cash(units).lt(entered) && units.plus('0.000001').lte(max)) units = units.plus('0.000001')
      if (!cash(units).eq(entered)) return { error: '此广告无法按输入的人民币金额整笔成交' }
    }
    const total = cash(units)
    if (units.lt(min) || units.gt(max) || !total.gt(0))
      return { error: '本单可交易 ' + min.toFixed() + ' – ' + max.toFixed() + ' USDT' }
    return { quantity: units.toFixed(), fiat: total.toFixed(2), error: '' }
  } catch {
    return { error: '报价已失效，请重新选择' }
  }
}
