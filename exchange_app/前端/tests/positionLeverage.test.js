import test from 'node:test'
import assert from 'node:assert/strict'
import {leverageAction,leverageReceipt,verifyLeverageQuote} from '../utils/positionLeverage.js'
const id='e844d894-df40-4b2c-9eb7-2350cf1b5d81'
const q={owner:'user',contract:id,side:'long',symbol:'SOL',mark:{fresh:true,price:'100.00000001'},leverage:10,
  quantity:'1',free:'190',margin:'10',ownTrigger:'90.45226131',serverMs:100000,
  proposal:{target:3,initial:'33.33333334',release:false,direction:'add',amount:'23.33333333',marginAfter:'33.33333333',
    freeAfter:'166.66666667',triggerAfter:'67.00167504',expiresMs:160000,quote:'b'.repeat(64)}}
test('调杠杆按初始保证金向上取整，拒绝错误试算、过期授权和错配账户',()=>{
  const valid=t=>verifyLeverageQuote(t,'user',id,3,false)
  assert.equal(valid(q),true)
  for(const change of [{target:10},{initial:'33.33333333'},{amount:'23.33'},{release:true},{freeAfter:'166.66666666'},
      {quote:'0'},{expiresMs:q.serverMs},{expiresMs:q.serverMs+60001}])
    assert.equal(valid({...q,proposal:{...q.proposal,...change}}),false)
  assert.equal(valid({...q,owner:'other'}),false)
  assert.equal(valid({...q,mark:{price:q.mark.price,fresh:false}}),false)
  assert.deepEqual(leverageAction(q),{kind:'position_leverage',contract:id,target:3,release:false,expiresMs:160000,quote:'b'.repeat(64)})
})
test('余额不足不签发调整授权，已完成回执与试算逐项核对',()=>{
  const notEnough={...q,free:'0',proposal:{...q.proposal,blocked:'可用不足',freeAfter:null,quote:null}}
  assert.ok(verifyLeverageQuote(notEnough,'user',id,3,false))
  const r={...q.proposal,id,contract:id,symbol:'SOL',owner:'user',side:'long',previous:10,marginBefore:q.margin,
    triggerBefore:q.ownTrigger,freeBefore:q.free,mark:q.mark.price,quantity:q.quantity,createdMs:111000,movement:'22'}
  assert.ok(leverageReceipt(r,'user',id,q))
  for(const change of [{previous:5},{movement:null},{triggerAfter:null},{side:'short'},{direction:'keep'},{quantity:'2'}])
    assert.equal(leverageReceipt({...r,...change},'user',id,q),false)
  const kept={...r,target:10,previous:5,amount:'0',direction:'keep',freeAfter:q.free,marginAfter:q.margin,movement:null,triggerAfter:q.ownTrigger}
  assert.ok(leverageReceipt(kept,'user',id))
  assert.equal(leverageReceipt({...kept,movement:'55'},'user',id),false)
})
