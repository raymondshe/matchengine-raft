import test from 'node:test'
import assert from 'node:assert/strict'
import {validXlanEffect,validXlanPage,xlanLabel} from '../utils/xlan.js'
import {validFillFee} from '../utils/tradeFees.js'
import {receiptFromRoute} from '../utils/support.js'
const id='93be07e9-e894-426c-8649-c84f10b2ee6c',order='409fe770-35e6-40bb-a834-cc0ffccde488'
const spent={id,state:'spent',delta:'-0.01',refund:'0.000005',order,side:'buy',intent:'open',mode:'auto',fill:'12',
  created:1800000000,symbol:'ETH',wallet:'margin:ETH',venue:'spot',rate:'2000',paid:'0.0001',feeAsset:'ETH',balanceAfter:'0'}
const page={mode:'auto',owner:'me',earned:'0.01',spent:'0.01',available:'0',revision:'5',next:null,earnPercent:5,refundPercent:20,
  supply:{issued:'0.1',burned:'0.01',cap:'100000000',circulating:'0.09'},items:[spent]}

test('星澜币页面核对收付、发行上限、交易账户和指定回执',()=>{
  for(const filter of [id,order,''])assert.ok(validXlanPage(page,'me',filter))
  assert.deepEqual(receiptFromRoute({receiptType:'xlan',reference:id}),{type:'xlan',id})
  assert.equal(validXlanPage(page,'other'),false)
  assert.equal(validXlanPage(page,'me','wrong-id'),false)
  for(const props of [{next:'1'},{mode:'constructor'},{spent:'0'},{available:'-1'},{items:[spent,spent]},{supply:{...page.supply,cap:'0.09'}}])
    assert.equal(validXlanPage({...page,...props},'me'),false)
  for(const props of [{paid:'0'},{mode:'earn'},{state:'earned'},{wallet:'margin:BTC'},{rate:'2000.01'},{rate:'0'},{refund:'0.00000499'},{feeAsset:'USDT'}])
    assert.equal(validXlanPage({...page,items:[{...spent,...props}]},'me'),false)
})
test('手续费凭证不会重复计算 BNB 与 XLAN，返还不超过实收五分之一',()=>{
  const f={revision:'3',ratePpm:1000,paid:spent.paid,waived:'0',asset:'ETH',xlan:spent}
  assert.ok(validFillFee(f))
  assert.match(xlanLabel(f),/返还 0.000005 ETH/)
  assert.equal(validFillFee({...f,xlan:{...spent,state:'bnb',delta:'0',refund:'0'}}),false)
  assert.equal(validXlanEffect({...spent,refund:'0.00002001'},spent.paid),false)
  assert.ok(validXlanEffect({...spent,refund:'0.00002'},spent.paid))
  for(const state of ['price','dust','cap','bnb'])assert.equal(validXlanEffect({...spent,state},spent.paid),false)
})
test('八位小数返还和消耗按各自方向取整，接近发行上限时可少发',()=>{
  const row={...spent,rate:'1999.99999999'}
  assert.ok(validXlanPage({...page,items:[row]},'me'))
  assert.equal(validXlanPage({...page,items:[{...row,delta:'-0.00999999'}]},'me'),false)
  const reward={...spent,state:'earned',delta:'0.00000001',refund:'0'}
  assert.ok(validXlanPage({...page,items:[reward]},'me'))
  assert.equal(validXlanPage({...page,items:[{...reward,delta:'0.01000001'}]},'me'),false)
})
