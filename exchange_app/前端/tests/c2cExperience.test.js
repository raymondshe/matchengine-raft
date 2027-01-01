import test from 'node:test'
import assert from 'node:assert/strict'
import {experienceForm, formLimits, validLimits, limitsLabel, validMarketExperience, validExperienceReceipt} from '../utils/c2cExperience.js'
import {adForm, adCommand} from '../utils/merchantAds.js'

const first={min:0,max:0}, range={min:1,max:4}
const current={id:'ad',side:'sell',status:'online',quantity:'20',minimum:'1',maximum:'10',price:'7',revision:4,paymentMinutes:15,methods:['bank'],orderLimits:range}
test('商家可发布、保留与取消交易对手成交条件，含首次与双闭区间',()=>{
  assert.deepEqual(formLimits(experienceForm(first)),first)
  assert.equal(limitsLabel(first),'新手专享 · 已成交 0 单')
  for(const l of [range,{min:0,max:8},{min:4294967295,max:null},{min:9,max:9}]) {
    assert.deepEqual(formLimits(experienceForm(l)),l)
    assert.ok(!limitsLabel(l).includes('待核对'))
  }
  const edit=adForm(current)
  assert.equal(adCommand('edit',current,edit,true).orderLimits,undefined)
  assert.deepEqual(adCommand('edit',current,{...edit,limitMode:'all'},true).orderLimits,{min:0,max:null})
  assert.deepEqual(adCommand('publish',null,{...edit,limitMode:'beginner'},true).orderLimits,first)
  for(const [min,max] of [['3','2'],['1.5',''],['-1',''],['1e2','3'],['0','4294967296'],['','']])
    assert.throws(()=>formLimits({limitMode:'range',minCompleted:min,maxCompleted:max}))
  for(const l of [null,{}, {min:0,max:undefined},{min:-1,max:null},{min:0,max:4294967296}]) assert.equal(validLimits(l),false)
})
const ad={owner:'shop',minimum:'0.1',maximum:'4',remaining:'3',orderLimits:first}
const check=(page,who='me',tradable=false,beginner=false)=>validMarketExperience(page,who,tradable,beginner)
test('个人报价按本人的已放币单数和实际余量核对，访客报价屏蔽新手及私人字段',()=>{
  const zero={completedOrders:'0',items:[{...ad,experienceEligible:true}]}
  assert.equal(check(zero),true)
  assert.equal(check({...zero,beginnerOnly:true},'me',false,true),true)
  assert.equal(check({...zero,completedOrders:'1'}),false)
  assert.equal(check({items:[ad]},''),false)
  assert.equal(check({items:[{...ad,orderLimits:range}]},''),true)
  assert.equal(check({...zero,items:[]},''),false)
  const match={...zero,tradableOnly:true,items:[{...zero.items[0],tradableQuantity:'2.999999'}]}
  assert.equal(check(match,'me',true),true)
  for(const patch of [{owner:'me'},{tradableQuantity:'3.000001'},{tradableQuantity:'0.099999'},{tradableQuantity:'1e1'},{tradeRestriction:'mine'}])
    assert.equal(check({...match,items:[{...match.items[0],...patch}]},'me',true),false)
  assert.equal(check({items:[{...ad,orderLimits:undefined}]}),true)
})
test('限单核验按接单时买卖方向校对，保护对手的累计成交单数',()=>{
  const receipt={adSide:'sell',role:'buyer',offerQuote:{orderLimits:first},experienceAtOrder:{limits:first,completed:'0',eligible:true}}
  assert.equal(validExperienceReceipt(receipt),true)
  assert.equal(validExperienceReceipt({...receipt,adSide:'buy',role:'seller'}),true)
  assert.equal(validExperienceReceipt({...receipt,role:'seller'}),false)
  assert.equal(validExperienceReceipt({...receipt,role:'seller',experienceAtOrder:{limits:first,eligible:true}}),true)
  for(const patch of [{completed:'1'},{completed:'00'},{eligible:false},{limits:range}])
    assert.equal(validExperienceReceipt({...receipt,experienceAtOrder:{...receipt.experienceAtOrder,...patch}}),false)
  assert.equal(validExperienceReceipt({role:'buyer'}),true)
})
