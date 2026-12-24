import test from 'node:test'
import assert from 'node:assert/strict'
import {makeOrderTicket} from '../utils/orderTicket.js'
import {quotePreviewBody,readQuotePreview,validQuoteReceipt} from '../utils/quoteMarket.js'
import {matchesTradingAck,tradeIntentKey} from '../utils/tradingRequests.js'
import {marginEstimate} from '../utils/marginCredit.js'

const draft={venue:'spot',wallet:'spot',symbol:'ETH',side:'buy',type:'market',policy:'GTC',price:'2000',quoteOrderQty:'100.01',leverage:1}
const body=makeOrderTicket(draft)
const preview={owner:'owner',wallet:'spot',symbol:'ETH',side:'buy',mode:'EXPIRE_MAKER',effect:'NO_SIDE_EFFECT',price:'2000',requested:'100.01',
  sizedBase:'0.0501',base:'0.0501',gross:'100',unfilled:'0.01',preventedQuote:'0',levelCount:2,levels:[{price:'1990',quantity:'0.02'},{price:'2000',quantity:'0.0301'}],
  outcome:'step',atMs:1795000000000,feeSchedule:{revision:'5',makerPpm:500,takerPpm:1000},fee:'0.0000501',net:'0.0500499',feeAsset:'ETH',locked:'100.01',lockAsset:'USDT',available:'1000',shortfall:'0'}
const quote={requested:'100.01',asset:'USDT',sizedBase:'0.0501',estimatedBase:'0.0501',estimatedQuote:'100',gross:'100',unfilled:'0.01',baseFilled:'0.0501',
  preventedQuote:'0',fee:'0.0000501',net:'0.0500499',feeAsset:'ETH',atMs:1795000000001,maxSellQuantity:null,holdMovement:'917',returnMovement:'921',returned:'0.01',outcome:'step'}
const ack={id:'order',state:'filled',timeInForce:'IOC',filled:'0.0501',remaining:'0',preventedQuantity:'0',quoteOrder:quote}

test('a USDT ticket authorizes exactly one amount and survives request fingerprinting',()=>{
  assert.equal(body.quoteOrderQty,'100.01');assert.ok(!('quantity' in body))
  assert.equal(quotePreviewBody(body).quoteOrderQty,'100.01');assert.ok(!('kind' in quotePreviewBody(body)))
  for(const invalid of [{quantity:'0.05'},{type:'limit'},{venue:'perp',wallet:'futures'},{quoteOrderQty:'4.99999999'},{quoteOrderQty:'5.000000001'}]){
    assert.throws(()=>makeOrderTicket({...draft,...invalid}))
  }
  assert.notEqual(tradeIntentKey(body),tradeIntentKey({...body,quoteOrderQty:'100'}))
  assert.ok(matchesTradingAck(body,ack,'owner'))
  assert.ok(!matchesTradingAck({...body,quoteOrderQty:'100'},ack,'owner'))
  assert.ok(!matchesTradingAck({...body,maxSellQuantity:'0.1'},ack,'owner'))
  assert.ok(!matchesTradingAck(body,{...ack,filled:'0.0502'},'owner'))
  assert.ok(!matchesTradingAck({...body,quantity:'0.0501',quoteOrderQty:undefined},ack,'owner'))
})

test('owner, level priority, fees, limits, lot size and reserve must match the live preview',()=>{
  assert.equal(readQuotePreview(preview,body,'owner'),preview)
  for(const patch of [{owner:'else'},{wallet:'margin:ETH'},{base:'0.050101'},{gross:'100.01'},{unfilled:'0'},{fee:'0.00005'},
    {net:'0.05'},{locked:'100'},{shortfall:'0.01'},{feeAsset:'USDT'},{levelCount:3},{outcome:'target'},{levels:[...preview.levels].reverse()},
    {levels:[preview.levels[0],{price:'2000.01',quantity:'0.0301'}]}])assert.throws(()=>readQuotePreview({...preview,...patch},body,'owner'))
})

test('receipts distinguish quote dust, frozen funds and commission in the incoming asset',()=>{
  assert.ok(validQuoteReceipt(quote,'ETH','buy'))
  for(const patch of [{feeAsset:'USDT'},{gross:'100.02'},{fee:'0'},{unfilled:'0.02'},{sizedBase:'0.05'},
    {holdMovement:'0'},{returnMovement:null},{returnMovement:'917'},{returned:'0.011'},{maxSellQuantity:'1'}])
    assert.equal(validQuoteReceipt({...quote,...patch},'ETH','buy'),false)
  const sell={...quote,feeAsset:'USDT',fee:'0.1',net:'99.9',maxSellQuantity:'0.0501',returnMovement:null,returned:'0'}
  assert.ok(validQuoteReceipt(sell,'ETH','sell'))
  assert.equal(validQuoteReceipt({...sell,maxSellQuantity:'0.05'},'ETH','sell'),false)
  assert.equal(validQuoteReceipt({...sell,net:'100'},'ETH','sell'),false)
})

test('margin uses the exact hold and currently observed free balance for its borrowing ceiling',()=>{
  const margin={...body,wallet:'margin',sideEffectType:'AUTO_BORROW_REPAY'}
  const account={symbol:'ETH',fresh:true,assets:{ETH:{free:'0'},USDT:{free:'150',maxBorrow:'50'}}}
  const q={...preview,available:'70',shortfall:'30.01'}
  assert.deepEqual(marginEstimate(margin,account,q),{spend:'USDT',receive:'ETH',borrow:'30.01',repay:true})
  assert.throws(()=>marginEstimate({...margin,sideEffectType:'NO_SIDE_EFFECT'},account,q))
  assert.throws(()=>marginEstimate(margin,{...account,fresh:false},q))
  assert.throws(()=>marginEstimate(margin,{...account,assets:{...account.assets,USDT:{maxBorrow:'30'}}},q))
})
