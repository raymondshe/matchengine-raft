import test from 'node:test'
import assert from 'node:assert/strict'
import { marginDebtAtQuotes, marginEstimate, replacementBorrowCap } from '../utils/marginCredit.js'
import { makeOrderTicket } from '../utils/orderTicket.js'

const fields = {
  symbol: 'ETH',
  venue: 'spot',
  wallet: 'margin:ETH',
  side: 'sell',
  type: 'limit',
  policy: 'GTC',
  price: '2000',
  quantity: '.3',
  leverage: 1
}
const account = {
  fresh: true,
  assets: {
    ETH: { free: '.1', maxBorrow: '.2', owed: '.02' },
    USDT: { free: '180', maxBorrow: '420', owed: '30' }
  }
}
test('逐仓卖空只补齐冻结缺口，同时显示实际成交所得的还款币种', () => {
  const order = makeOrderTicket({
    ...fields,
    sideEffectType: 'AUTO_BORROW_REPAY',
    autoRepayAtCancel: false
  })
  assert.equal(order.wallet, 'margin')
  assert.equal(order.autoRepayAtCancel, false)
  assert.deepEqual(marginEstimate(order, account), {
    spend: 'ETH',
    receive: 'USDT',
    borrow: '0.2',
    repay: true
  })
  assert.throws(() => marginEstimate(makeOrderTicket(fields), account), /可用 ETH 不足/)
  assert.throws(() => marginEstimate({ ...order, quantity: '.3001' }, account), /超过当前可借/)
})
test('逐仓买回前核对精确的计价币缺口、池余额和标记价新鲜度', () => {
  const order = makeOrderTicket({ ...fields, side: 'buy', sideEffectType: 'MARGIN_BUY' })
  assert.equal(order.autoRepayAtCancel, true)
  assert.equal(marginEstimate(order, account).borrow, '420')
  assert.throws(() => marginEstimate(order, { ...account, fresh: false }), /标记价待更新/)
  assert.throws(() => marginEstimate(order, null), /尚未同步/)
  const close = makeOrderTicket({
    ...fields,
    side: 'buy',
    quantity: '.05',
    sideEffectType: 'AUTO_REPAY'
  })
  assert.equal(marginEstimate(close, account).repay, true)
  assert.equal(close.autoRepayAtCancel, undefined)
  assert.throws(
    () => makeOrderTicket({ ...fields, wallet: 'spot', sideEffectType: 'MARGIN_BUY' }),
    /只支持逐仓/
  )
  assert.throws(
    () => makeOrderTicket({ ...fields, sideEffectType: 'MARGIN_BUY', autoRepayAtCancel: 1 }),
    /选项无效/
  )
  assert.throws(() => makeOrderTicket({ ...fields, sideEffectType: 'all' }), /有效的借还模式/)
})
test('净资产使用与资产同一价格折算双币负债，缺价时保留未知状态', () => {
  assert.equal(marginDebtAtQuotes(account, { ETH: 1950, USDT: 1 }), 69)
  assert.equal(marginDebtAtQuotes(account, { USDT: 1 }), null)
  assert.equal(marginDebtAtQuotes(null, { USDT: 1 }, '30'), 30)
  assert.equal(marginDebtAtQuotes({ assets: { ETH: { owed: '0' } } }, {}), 0)
})

test('换单按释放后可用本金计算借款上限，保证原确认金额可复用', () => {
  const old = { margin_effect: 'MARGIN_BUY', reserve: '.5', borrow_reserve: '.4', repay_on_cancel: 1 }
  const proposal = { method: 'replace', reserve: '.6' }
  assert.equal(replacementBorrowCap(old, proposal, '.05'), '0.45')
  assert.equal(replacementBorrowCap({ ...old, repay_on_cancel: 0 }, proposal, '.05'), '0.05')
  assert.equal(replacementBorrowCap(old, { ...proposal, method: 'keep' }, '0'), null)
})

test('跨交易对借还回执、旧 ETH 回执及首页负债估值', async () => {
  const { matchesLoanReceipt } = await import('../utils/marginCredit.js')
  const old = {id:'12345678-abcd-4321-9876-abcdef123456',asset:'USDT',amount:'10'}
  const body = {symbol:'BTC',asset:'USDT',quantity:'10',kind:'borrow'}
  const current = {...old,symbol:'BTC',wallet:'margin:BTC'}
  assert.equal(matchesLoanReceipt(current,body),true)
  assert.equal(matchesLoanReceipt(old,{...body,symbol:'ETH'}),true)
  assert.equal(matchesLoanReceipt(old,body),false)
  assert.equal(matchesLoanReceipt({...current,wallet:'margin:SOL'},body),false)
  assert.equal(matchesLoanReceipt({...current,amount:'11'},body),false)
  assert.equal(matchesLoanReceipt({...current,amount:'9'},{...body,kind:'repay'}),true)
  assert.equal(matchesLoanReceipt({...current,amount:'0'},{...body,kind:'repay',repayAll:true}),false)
  const accounts={BTC:{assets:{USDT:{owed:'25'},BTC:{owed:'.001'}}},SOL:{assets:{USDT:{owed:'20'},SOL:{owed:'2'}}}}
  assert.equal(marginDebtAtQuotes(accounts.BTC,{USDT:1,BTC:60000,SOL:100},'25',accounts),305)
  assert.equal(marginDebtAtQuotes(accounts.BTC,{USDT:1,BTC:60000},'25',accounts),null)
})
