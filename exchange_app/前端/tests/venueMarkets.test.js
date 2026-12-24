import assert from 'node:assert/strict'
import test from 'node:test'
import { depositNetworks, isolatedAccount, marginSymbol, transferAssets, venueSymbols, quantityStep } from '../utils/venueMarkets.js'
import { conditionTicket } from '../utils/spotConditions.js'

test('现货资产可按原币划转，逐仓与 U 本位合约各自限制抵押币种', () => {
  assert.deepEqual(new Set(venueSymbols.spot), new Set(['BTC', 'ETH', 'BNB', 'SOL']))
  for (const direction of [
    ['spot', 'funding'],
    ['funding', 'spot']
  ])
    assert.deepEqual(
      new Set(transferAssets(...direction)),
      new Set(['BTC', 'ETH', 'BNB', 'SOL', 'USDT'])
    )
  assert.deepEqual(transferAssets('margin:ETH', 'spot'), ['USDT', 'ETH'])
  assert.deepEqual(transferAssets('funding', 'futures'), ['USDT', 'BNB'])
  assert.deepEqual(transferAssets('futures', 'margin:BNB'), ['USDT', 'BNB'])
  assert.deepEqual(transferAssets('futures', 'margin:ETH'), ['USDT'])
  assert.deepEqual(
    ['BTC', 'BSC', 'SOL'].map((n) => depositNetworks[n].asset),
    ['BTC', 'BNB', 'SOL']
  )
})
test('每个现货和逐仓交易对的止损委托保留本市场和基础币', () => {
  const args = {
    wallet: 'spot',
    side: 'sell',
    last: '2000',
    draft: {
      mode: 'stopLoss',
      quantity: '.1',
      stopLoss: { execution: 'market', trigger: '1990', price: '1970', policy: 'GTC' }
    }
  }
  for (const symbol of venueSymbols.spot) {
    const ticket = conditionTicket({ ...args, symbol })
    assert.equal(ticket.asset, symbol)
    assert.equal(ticket.body.symbol, symbol)
    const margin = conditionTicket({ ...args, symbol, wallet: 'margin' })
    assert.equal(margin.body.symbol, symbol)
    assert.equal(margin.body.wallet, 'margin')
    assert.equal(margin.asset, symbol)
  }
  assert.throws(() => conditionTicket({ ...args, symbol: 'UNLISTED' }))
})

test('逐仓划转与账户读取严格匹配本交易对，兼容原 ETH 账户', () => {
  const legacy = {symbol: 'ETH'}
  const book = {marginAccount: legacy, marginAccounts: {BTC: {symbol: 'BTC'}, BNB: legacy}}
  for (const symbol of venueSymbols.margin) {
    const wallet = 'margin:' + symbol
    assert.equal(marginSymbol(wallet), symbol)
    assert.deepEqual(transferAssets('funding', wallet), ['USDT', symbol])
    assert.deepEqual(transferAssets(wallet, 'spot'), ['USDT', symbol])
    for (const other of venueSymbols.margin.filter(v => v !== symbol))
      assert.deepEqual(transferAssets(wallet, 'margin:' + other), ['USDT'])
  }
  assert.equal(isolatedAccount(book, 'BTC').symbol, 'BTC')
  assert.equal(isolatedAccount(book, 'ETH'), legacy)
  assert.equal(isolatedAccount(book, 'BNB'), null)
  assert.equal(isolatedAccount(book, 'SOL'), null)
  assert.deepEqual(transferAssets('margin:OTHER', 'futures'), [])
})

test('普通下单与条件单使用相同的基础币步长',async()=>{
  const {makeOrderTicket}=await import('../utils/orderTicket.js')
  for(const [symbol,qty,price,step] of [['BTC','.00011','60000','0.00001'],['BNB','.021','400','0.001'],['SOL','.101','100','0.001']]){
    assert.equal(quantityStep('spot',symbol),step)
    const body={symbol,venue:'spot',wallet:'spot',side:'buy',type:'limit',policy:'GTC',price,quantity:qty}
    assert.equal(makeOrderTicket(body).quantity,'0'+qty)
    assert.equal(makeOrderTicket({...body,wallet:'margin:'+symbol}).wallet,'margin')
    assert.throws(()=>makeOrderTicket({...body,wallet:'margin:ETH'}))
    assert.throws(()=>makeOrderTicket({...body,quantity:qty+'1'}))
    assert.equal(quantityStep('perp',symbol),'0.0001')
  }
})
