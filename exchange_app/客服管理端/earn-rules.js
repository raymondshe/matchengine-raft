export const earnStates = {
  subscribe: '活期申购',
  redeem: '主动赎回',
  collect: '领取奖励',
  reward: '自动发放',
  mature: '到期转回',
  publish: '产品发布',
  pause: '暂停申购',
  resume: '恢复申购',
  close: '期末结清'
}
export const earnRate = (n) => (n / 100).toFixed(2) + '%'
export const earnAssets = ['USDT', 'BTC', 'ETH', 'BNB', 'SOL']
export function units(s) {
  if (typeof s !== 'string' || !/^\d{1,11}(?:\.\d{1,8})?$/.test(s)) throw Error('数量最多保留 8 位小数')
  const [whole, fraction = ''] = s.split('.')
  return BigInt(whole + fraction.padEnd(8, '0'))
}
function fixed(n) {
  const s = n.toString().padStart(9, '0')
  return (s.slice(0, -8) + '.' + s.slice(-8)).replace(/0+$/, '').replace(/\.$/, '')
}
export function publication({ asset, cap, personal, percent, minutes }) {
  if (!earnAssets.includes(asset)) throw Error('请选择支持的币种')
  const total = units(cap),
    limit = units(personal)
  if (total < 1n || total > 100000000000000000n || limit < 1n || limit > total)
    throw Error('个人上限须大于零且不超过总额度，总额度最多 10 亿')
  if (!/^\d{1,2}(?:\.\d{1,2})?$/.test(percent)) throw Error('百分比最多保留两位小数')
  const bps = Number(units(percent) / 1000000n)
  if (bps < 1 || bps > 2000) throw Error('年化奖励率应为 0.01% 至 20%')
  if (!Number.isInteger(minutes) || minutes < 1 || minutes > 525600) throw Error('期限为 1 分钟至 365 天')
  const numerator = total * BigInt(bps) * BigInt(minutes)
  const denominator = 5256000000n
  return {
    kind: 'earn_publish',
    asset,
    cap: fixed(total),
    personal: fixed(limit),
    bps,
    minutes,
    budget: fixed((numerator + denominator - 1n) / denominator)
  }
}
