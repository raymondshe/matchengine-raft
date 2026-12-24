import test from 'node:test'
import assert from 'node:assert/strict'
import {adForm,adCommand} from '../utils/merchantAds.js'
import {publicFloat,floatingDraft,sameFloat,marginPoints} from '../utils/floatingPrice.js'
import {publicOfferTerms,selectedReceiptMatches} from '../utils/selectedOffer.js'

const reference={source:'coingecko',rate:'7.005',asOf:1780000000}
test('浮动单价按分取整，采用上游原时间，拒绝过期来源和超出范围的比例',()=>{
  const value={...reference,basisPoints:10000}
  assert.equal(floatingDraft('100',reference).price,'7.01')
  assert.equal(floatingDraft('99.99',reference).price,'7.00')
  assert.deepEqual(publicFloat(value,'7.01',(value.asOf+179)*1000),value)
  assert.throws(()=>publicFloat(value,'7.00'),/单价/)
  assert.throws(()=>publicFloat(value,'7.01',(value.asOf+180)*1000),/过期/)
  assert.throws(()=>publicFloat(value,'7.01',value.asOf*1000-1),/过期/)
  for(const bad of ['0','1000.01','1.234','1e2'])assert.throws(()=>marginPoints(bad))
  assert.equal(marginPoints('0.01'),1)
})
test('商家发布浮动广告须提交刚核对的来源和比例，转固定价、暂停及恢复分别保留原意',()=>{
  const form={...adForm(),pricingMode:'floating',reference,margin:'105.50',quantity:'50',minimum:'1',maximum:'10',methods:['bank']}
  const b=adCommand('publish',null,form,true)
  assert.equal(b.price,undefined)
  assert.deepEqual(b.pricing,{type:'floating',basisPoints:10550,asOf:reference.asOf})
  const current={...form,id:'ad',revision:2,status:'paused',price:'7.39',floatingPrice:{...reference,basisPoints:10550}}
  assert.throws(()=>adCommand('resume',current,adForm(current),true),/参考价/)
  assert.deepEqual(adCommand('resume',current,{...adForm(current),reference},true).pricing,b.pricing)
  assert.equal(adCommand('pause',current,adForm(current),true).pricing,undefined)
  assert.deepEqual(adCommand('edit',current,{...adForm(current),pricingMode:'fixed'},true).pricing,{type:'fixed'})
})
test('自选和断线回执逐项核对浮动参考价，即使四舍五入到相同单价也能区分行情版本',()=>{
  const floatingPrice={...reference,basisPoints:10000}, issued=reference.asOf*1000+1000
  const q={id:'q',ad:'ad',listing:'l',edition:'1',merchant:'m',side:'buy',channel:'bank',unit:'USDT',amount:'1',asset:'USDT',fiatAsset:'CNY',price:'7.01',quantity:'1',fiat:'7.01',bond:'100',paymentMinutes:15,issued,expires:issued+60000,floatingPrice}
  const approved=publicOfferTerms(q), ack={...q,accepted:issued+1000}
  assert.equal(selectedReceiptMatches(ack,approved),true)
  for(const changed of [{rate:'7.006'},{asOf:reference.asOf-1},{basisPoints:10001},{source:'configured'}]){
    assert.equal(sameFloat(floatingPrice,{...floatingPrice,...changed}),false)
    assert.equal(selectedReceiptMatches({...ack,floatingPrice:{...floatingPrice,...changed}},approved),false)
  }
})
