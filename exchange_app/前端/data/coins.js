const metadata = {
  BTC: ['Bitcoin', '#f7931a'],
  ETH: ['Ethereum', '#6579b5'],
  BNB: ['BNB', '#edb90b'],
  SOL: ['Solana', '#191a24'],
  XRP: ['XRP', '#252831'],
  DOGE: ['Dogecoin', '#bc9d39'],
  ADA: ['Cardano', '#2b5bcc'],
  TRX: ['TRON', '#e93e44'],
  AVAX: ['Avalanche', '#e84142'],
  LINK: ['Chainlink', '#2957d5'],
  LTC: ['Litecoin', '#35609a'],
  BCH: ['Bitcoin Cash', '#57b87d'],
  SUI: ['Sui', '#4fa4de'],
  DOT: ['Polkadot', '#e6007a'],
  TON: ['Toncoin', '#0088cc'],
  UNI: ['Uniswap', '#ff007a'],
  AAVE: ['Aave', '#8674bd'],
  NEAR: ['NEAR Protocol', '#151719'],
  ATOM: ['Cosmos', '#343652'],
  ARB: ['Arbitrum', '#286eaa'],
  XLM: ['Stellar', '#16181c'],
  FIL: ['Filecoin', '#1681ea'],
  OP: ['Optimism', '#ff0420'],
  USDT: ['Tether', '#28a184'],
  USDC: ['USD Coin', '#2775ca']
}

export const coins = Object.fromEntries(
  Object.entries(metadata).map(([code, [name, color]]) => [code, { code, name, color }])
)
export const featured = ['BTCUSDT', 'ETHUSDT', 'BNBUSDT', 'SOLUSDT']
export const accountNames = { spot: '现货账户', funding: '资金账户', futures: '合约账户' }
export const terms = { market: '市价', limit: '限价', stop: '止损限价' }
export const rates = { USDT: 0.018, ETH: 0.012, BNB: 0.009, SOL: 0.024 }
