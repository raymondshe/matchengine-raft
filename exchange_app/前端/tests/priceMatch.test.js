import test from 'node:test'
import assert from 'node:assert/strict'
import { priceMatchMode,priceMatchSide,priceMatchTerms,priceMatchLabel,validPricing,previewPricing,pricingReference } from '../utils/priceMatch.js'
import { makeOrderTicket,referenceForFrame } from '../utils/orderTicket.js'
import { reviewAmendment } from '../utils/orderAmendments.js'
import { conditionWindow } from '../utils/spotConditions.js'
import { exitCommand,exitDraft,exitExecutionLabel } from '../utils/positionExits.js'
import { validExecutionSummary } from '../utils/tradeActivity.js'

const q={source:'venue-perp',symbol:'BTC',side:'buy',bookSide:'sell',priceMatch:'OPPONENT_5',level:5,
  atMs:Date.UTC(2026,10,21,15,59,59,750),bookRevision:'90071992547409931',levels:['59910','59920','59930','59940','59955'],price:'59955'}

test('全单成交汇总与剩余量、限价和单页成交独立',()=>{
  const s={quoteAsset:'USDT',count:'5',quantity:'0.005',quoteAmount:'299.655',averagePrice:'59931'}
  assert.equal(validExecutionSummary(s,'0.005'),true)
  for(const edits of [{quoteAsset:'BTC'},{quantity:'0.006'},{count:'0'},{count:5},{averagePrice:null},{averagePrice:'1.000000001'}])
    assert.equal(validExecutionSummary({...s,...edits},'0.005'),false)
  assert.equal(validExecutionSummary({quoteAsset:'USDT',count:'0',quantity:'0',quoteAmount:'0',averagePrice:null},'0'),true)
})

test('买卖两侧按对手价或排队价验证四种不同深度和档位顺序',()=>{
  for(const side of ['buy','sell']) for(const group of ['OPPONENT','QUEUE']) for(const n of [1,5,10,20]) {
    const mode=priceMatchMode(group,n), bookSide=priceMatchSide(mode,side)
    const levels=Array.from({length:n},(_,i)=>String(100+(bookSide==='sell'?i:-i)))
    assert.equal(bookSide,group==='QUEUE'?side:side==='buy'?'sell':'buy')
    assert.deepEqual(priceMatchTerms(mode),{group,level:n})
    assert.ok(validPricing({...q,side,bookSide,levels,level:n,price:levels.at(-1),priceMatch:mode},'BTC',side,mode))
  }
  for(const mode of ['QUEUE_1','QUEUE_01','QUEUE_2','OPPONENT_5_5',{},null,undefined]) assert.ok(!priceMatchTerms(mode))
  for(const fields of [{source:'perp'},{bookSide:'buy'},{symbol:'ETH'},{price:'59940'},{bookRevision:12},{atMs:0},
    {levels:['59910','59920','59930','59930','59955']},{levels:['59910','59920','59930','59940.001','59955']},{side:'sell'}]) {
    assert.equal(validPricing({...q,...fields},'BTC','buy','OPPONENT_5'),false)
  }
})
test('确认保存参考盘口，实际下单与改单只发送档位，手动委托仍发送固定限价',async()=>{
  const preview=await previewPricing(async path=>{assert.match(path,/symbol=BTC&side=buy&priceMatch=OPPONENT_5$/);return q},'BTC','buy','OPPONENT_5')
  const base={symbol:'BTC',venue:'perp',wallet:'futures',side:'buy',type:'limit',policy:'GTC',price:preview.price,quantity:'.001',leverage:5}
  const body=makeOrderTicket({...base,priceMatch:preview.priceMatch})
  assert.equal(body.priceMatch,'OPPONENT_5')
  assert.ok(!('price' in body) && !('chartPrice' in body))
  assert.equal(makeOrderTicket(base).price,'59955')
  for(const fields of [{venue:'spot'},{type:'market'},{origin:{}},{priceMatch:'QUEUE_3'}])
    assert.throws(()=>makeOrderTicket({...base,priceMatch:'QUEUE',...fields}))
  await assert.rejects(previewPricing(async()=>({...q,symbol:'ETH'}),'BTC','buy','OPPONENT_5'))
  const old={id:'order',uid:'me',kind:'limit',intent:'open',wallet:'futures',venue:'perp',symbol:'BTC',side:'buy',state:'open',
    edit_revision:'0',quantity:'0.001',remaining:'0.001',price:q.price,lev:5,reserve:'11.991'}
  const review=reviewAmendment(old,old,q.price,old.remaining,'OPPONENT_5')
  assert.equal(review.reserve,'11.991')
  assert.ok(!('price' in review.command))
  assert.equal(review.command.expected.price,q.price)
  assert.throws(()=>reviewAmendment(old,old,q.price,old.remaining))
})
test('盘口取价复盘保留撮合时刻、原始报价和毫秒时间，切换周期重新定位',()=>{
  const point=pricingReference(q,'BTC','buy')
  assert.equal(point.price,'59955')
  assert.equal(point.eventTime,q.atMs)
  assert.equal(referenceForFrame(point,'venue-perp','1h').openTime,Date.UTC(2026,10,21,15))
  assert.equal(referenceForFrame(point,'venue-spot','1m'),null)
  assert.equal(conditionWindow(point,'quarterHour',q.atMs+1000).label,'取价前后 15 分钟')
})
test('止盈和止损分别选择档位，触发前只保存取价规则',()=>{
  const lot={id:'lot',side:'long',quantity:'1',valuation:{}}
  const info={selected:lot,exitContract:'lot',mark:{fresh:true,price:'100'}}
  const d=exitDraft(lot,null,'mark')
  Object.assign(d.takeProfit,{trigger:'101',price:'100.5',priceMatch:'QUEUE_10',execution:'limit',timeInForce:'FOK'})
  Object.assign(d.stopLoss,{trigger:'99',price:'98',priceMatch:'OPPONENT',execution:'limit'})
  const b=exitCommand(d,info,'SOL')
  assert.deepEqual(b.takeProfit,{trigger:'101',execution:'limit',priceMatch:'QUEUE_10',timeInForce:'FOK'})
  assert.equal(b.stopLoss.priceMatch,'OPPONENT')
  assert.equal(exitExecutionLabel(b.takeProfit),'触发时取'+priceMatchLabel('QUEUE_10')+' · FOK')
  assert.equal(b.stopLoss.price,undefined)
  d.stopLoss.execution='market'
  assert.deepEqual(exitCommand(d,info,'SOL').stopLoss,{trigger:'99',execution:'market'})
})
