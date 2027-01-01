export const venueSymbols = {
  spot: ['ETH', 'BTC', 'BNB', 'SOL'],
  perp: ['BTC', 'ETH', 'BNB', 'SOL'],
  margin: ['ETH', 'BTC', 'BNB', 'SOL']
}
// uni-app H5 can re-encode the colon in an already escaped margin wallet.
// Only normalize known account identifiers, never arbitrary query text.
export function walletRouteParam(value) {
  if (typeof value !== 'string') return ''
  const match = /^margin%3[Aa]([A-Z]+)$/.exec(value)
  return match && venueSymbols.margin.includes(match[1]) ? 'margin:' + match[1] : value
}

export const depositNetworks = {
  TRC20: { name: 'USDT · TRON（TRC20）', note: '接收 TRON 主网 USDT，按固化交易回执到账。' },
  ERC20: {
    name: 'USDT / ETH · Ethereum',
    note: '接收以太坊主网 USDT 和直接转入的 ETH，区块最终确认后自动到账。可用交易哈希补查。'
  },
  BTC: {
    name: 'BTC · Bitcoin',
    asset: 'BTC',
    note: '接收比特币主网原生 BTC。普通转账达到 6 次确认后自动到账，挖矿奖励需 101 次确认。'
  },
  BSC: {
    name: 'BNB · BNB Smart Chain',
    asset: 'BNB',
    note: '接收 BNB Smart Chain 主网直接转入的原生 BNB，按 finalized 区块到账。'
  },
  SOL: {
    name: 'SOL · Solana',
    asset: 'SOL',
    note: '接收 Solana 主网系统转账的原生 SOL，按 finalized 交易到账。'
  }
}
export const coinNetworks = {
  USDT: ['TRC20', 'ERC20'],
  BTC: ['BTC'],
  ETH: ['ERC20'],
  BNB: ['BSC'],
  SOL: ['SOL']
}
export function marginSymbol(wallet) {
  const symbol = typeof wallet === 'string' && wallet.startsWith('margin:') ? wallet.slice(7) : ''
  return venueSymbols.margin.includes(symbol) ? symbol : ''
}
export function isolatedAccount(data, symbol) {
  const account = data?.marginAccounts?.[symbol] || (symbol === 'ETH' ? data?.marginAccount : null)
  return account && (!account.symbol || account.symbol === symbol) ? account : null
}
export function transferAssets(from, to) {
  const pairs = [from, to].filter(w => typeof w === 'string' && w.startsWith('margin:')).map(marginSymbol)
  if (pairs.includes('')) return []
  if ([from, to].includes('futures')) return pairs.every(s => s === 'BNB') ? ['USDT', 'BNB'] : ['USDT']
  if (pairs.length) return pairs.every(s => s === pairs[0]) ? ['USDT', pairs[0]] : ['USDT']
  return ['USDT', ...venueSymbols.spot]
}

export function quantityStep(venue,symbol){
  if(venue==='spot' && symbol==='BTC')return '0.00001'
  if(venue==='spot' && (symbol==='BNB'||symbol==='SOL'))return '0.001'
  return '0.0001'
}
