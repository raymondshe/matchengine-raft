import test from 'node:test'
import assert from 'node:assert/strict'
import { spotPegTerms, spotPegSide, pegPolicyAllowed, validSpotPeg, previewSpotPeg } from '../utils/spotPeg.js'
import { makeOrderTicket, referenceForFrame } from '../utils/orderTicket.js'
import { matchesTradingAck, isTradingRequest } from '../utils/tradingRequests.js'
import { requestedSlots } from '../utils/orderLimits.js'
import {conditionWindow} from '../utils/spotConditions.js'
import { pricingReference } from '../utils/priceMatch.js'
import { reviewAmendment } from '../utils/orderAmendments.js'

const terms=spotPegTerms('MARKET_PEG','2')
const q={source:'venue-spot',symbol:'ETH',side:'buy',bookSide:'sell',...terms,level:2,peggedPrice:'2010',
  atMs:1777802521843,bookRevision:'8',levels:['2000','2010']}
const form={venue:'spot',wallet:'spot',symbol:'ETH',side:'buy',type:'limit',policy:'GTC',price:'2010',quantity:'.03',spotPeg:terms}
const result={id:'one',state:'open',timeInForce:'GTC',remaining:'0.01',filled:'0.02',spotPeg:q}
test('spot ladder passes stable amounts and every selected price is authentic',async()=>{
  assert.deepEqual(spotPegTerms('PRIMARY_PEG',101),{pegPriceType:'PRIMARY_PEG',pegOffsetType:'PRICE_LEVEL',pegOffsetValue:100})
  for(const rank of [0,'01','',null,'1.5',102])assert.throws(()=>spotPegTerms('MARKET_PEG',rank))
  assert.equal(spotPegSide('PRIMARY_PEG','sell'),'sell')
  assert.ok(validSpotPeg(q,'ETH','buy',terms))
  for(const fault of [{source:'venue-perp'},{side:'sell'},{pegOffsetValue:0},{pegOffsetType:null},{level:3},
    {peggedPrice:'2000'},{levels:['2010','2010']},{levels:['2011','2010']},{levels:['2000.005','2010']},{bookRevision:'9999999999999999999'}]) {
    assert.equal(validSpotPeg({...q,...fault},'ETH','buy',terms),false)
  }
  const seen=[]
  assert.equal(await previewSpotPeg(async path=>{seen.push(path);return q},'ETH','buy',terms,'a/b'),q)
  assert.match(seen[0],/pegOffsetValue=1&order=a%2Fb$/)
  await assert.rejects(previewSpotPeg(async()=>({...q,pegOffsetValue:0}),'ETH','buy',terms))
})
test('original depth selection survives lost acknowledgements without pinning the preview price',()=>{
  const body=makeOrderTicket(form)
  assert.equal(body.kind,'spot_peg_order');assert.equal(body.price,undefined);assert.ok(isTradingRequest(body))
  assert.equal(body.pegOffsetValue,1);assert.ok(matchesTradingAck(body,result,'customer'))
  assert.ok(!matchesTradingAck(body,{...result,spotPeg:undefined},'customer'))
  assert.ok(!matchesTradingAck(body,{...result,spotPeg:{...q,submittedPrice:'2000'}},'customer'))
  assert.ok(!matchesTradingAck(body,{...result,timeInForce:'IOC'},'customer'))
  assert.deepEqual(requestedSlots({...body,followUp:{takeProfit:{execution:'maker'},stopLoss:{execution:'market'}}}),{orders:3,algo:1,lists:1})
  assert.throws(()=>makeOrderTicket({...form,policy:'POST_ONLY'}))
  assert.throws(()=>makeOrderTicket({...form,spotPeg:spotPegTerms('PRIMARY_PEG',1),policy:'FOK'}))
  assert.throws(()=>makeOrderTicket({...form,type:'market'}));assert.throws(()=>makeOrderTicket({...form,venue:'perp'}))
  assert.equal(pegPolicyAllowed('PRIMARY_PEG','POST_ONLY'),true)
})
test('explicit same-price repeg requests a replacement; fixed price reduction keeps original time priority',()=>{
  const old={id:'one',uid:'owner',kind:'limit',state:'open',venue:'spot',side:'buy',symbol:'ETH',wallet:'spot',intent:'open',
    edit_revision:'0',price:'2010',quantity:'0.03',remaining:'0.03',reserve:'60.3',time_in_force:'GTC'}
  assert.equal(reviewAmendment(old,old,'2010','.02').method,'keep')
  const re=reviewAmendment(old,old,'2010','.02','',terms)
  assert.equal(re.method,'replace');assert.equal(re.command.kind,'spot_peg_amend');assert.equal(re.command.price,undefined)
  assert.equal(re.command.pegOffsetValue,1)
})
test('K-line replay anchors the admitted millisecond and actual limit to the selected spot candle',()=>{
  const ref=pricingReference(q,'ETH','buy');assert.equal(ref.source,'venue-spot');assert.equal(ref.price,'2010')
  for(const frame of ['1m','4h','1d','1M']){
    const aligned=referenceForFrame(ref,'venue-spot',frame)
    assert.equal(aligned.eventTime,q.atMs);assert.ok(aligned.openTime<=q.atMs)
  }
  const fill={seq:'2',atMs:q.atMs+21002,price:'2000',quantity:'0.01',amount:'20',role:'taker'}
  const point=pricingReference(q,'ETH','buy',1,fill)
  assert.equal(conditionWindow(point,'lastPricingFill').end,fill.atMs)
  assert.equal(conditionWindow(ref,'lastPricingFill'),null)
  assert.equal(pricingReference(q,'ETH','buy',1,{...fill,atMs:q.atMs-1}).windowEnd,undefined)
  const best=pricingReference(q,'ETH','buy',1)
  assert.equal(best.price,'2000');assert.equal(best.label,'卖盘第 1 档');assert.equal(best.eventTime,ref.eventTime)
  for(const rank of [0,3,1.5])assert.equal(pricingReference(q,'ETH','buy',rank),null)
  assert.equal(referenceForFrame(ref,'venue-perp','1h'),null)
  assert.equal(pricingReference({...q,bookSide:'buy'},'ETH','buy'),null)
})
