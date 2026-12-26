import test from 'node:test'
import assert from 'node:assert/strict'
import {exitBody,exitLabel,holdDuration,latestExit,validExit} from '../utils/merchantExit.js'
const owner='shop',ref='12345678-1234-4123-8123-123456789012'
const active={reference:ref,owner,status:'closing',bondAtRequest:'100',inventoryReleased:'.5',closedAds:128,requestedMs:1750000000123,earliestRefundMs:1750000000123,finishedMs:null,returned:null,hold:null}
test('退出申请绑定用户已核对的商家轮次和保证金金额',()=>{
  const bond={posted:'93.000001',refundHoldSeconds:86400,exit:{reference:ref}}
  assert.deepEqual(exitBody(bond,'  调整业务  '),{kind:'merchant_exit',defer:true,previousExit:ref,expectedBond:'93.000001',expectedHoldSeconds:86400,reason:'调整业务'})
  assert.deepEqual(exitBody({posted:'0',refundHoldSeconds:0},'撤回'),{kind:'merchant_exit',defer:true,previousExit:'',expectedBond:'0',expectedHoldSeconds:0,reason:'撤回'})
  for(const [b,reason] of [[bond,' '],[bond,'币'.repeat(241)],[{posted:10},'撤回']])assert.throws(()=>exitBody(b,reason))
})
test('退保回执区分在途冻结、实际到账、扣除赔付与零额申请',()=>{
  const open={...active,inventoryReleased:'0.50'}
  assert.ok(validExit(open,owner))
  assert.ok(validExit({...open,status:'held',hold:'after_sale'},owner))
  for(const returned of ['0','93','99.99999999']) assert.ok(validExit({...open,status:'done',returned,finishedMs:open.requestedMs+1},owner))
  for(const bad of [{owner:'elsewhere'},{returned:'100'},{status:'held'},{status:'done',returned:'0'},{inventoryReleased:'-0.5'},{closedAds:1.5},{status:'constructor'}])assert.equal(validExit({...open,...bad},owner),false)
})

test('售后保障期按实际时长显示，退款日期保留到秒',()=>{
  assert.deepEqual([86400,7200,180,17].map(holdDuration),['1 天','2 小时','3 分钟','17 秒'])
  const entry={...active,inventoryReleased:'0',status:'held',hold:'window',earliestRefundMs:active.requestedMs+7200000}
  assert.ok(validExit(entry,owner));assert.equal(exitLabel(entry),'售后保障期内')
  assert.equal(validExit({...entry,earliestRefundMs:active.requestedMs-1},owner),false)
  assert.throws(()=>exitBody({posted:'10',refundHoldSeconds:-1},'退出'),/保障期/)
})

test('账户刷新与原申请回执交错返回时，已退金额和下架进度不会倒退',()=>{
  const partial={...active,closedAds:256}
  const held={...partial,status:'held',hold:'window'}
  const contested={...held,hold:'claim'}
  const done={...held,status:'done',hold:null,returned:'93'}
  const later={...active,reference:'next',requestedMs:active.requestedMs+30}
  assert.equal(latestExit(null,active),active)
  assert.equal(latestExit(active,partial),partial)
  assert.equal(latestExit(active,held),held)
  assert.equal(latestExit(contested,held),contested)
  assert.equal(latestExit(contested,done),done)
  assert.equal(latestExit(done,held),done)
  assert.equal(latestExit(later,done),later)
  assert.equal(latestExit(done,later),later)
})
