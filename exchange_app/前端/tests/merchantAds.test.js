import test from 'node:test'
import assert from 'node:assert/strict'
import {adForm,adCommand,adHoldChange} from '../utils/merchantAds.js'

const current={id:'edition',listing:'root',side:'sell',status:'online',quantity:'12.125',minimum:'1',maximum:'15',price:'7.10',revision:4,paymentMinutes:15,methods:['bank'],payAccounts:{bank:'original'}}
test('修改广告核对当前版本、实际余量和按六位小数计量的冻结差额',()=>{
  const form=adForm(current);form.quantity='12.125001';form.price='7.25';form.paymentMinutes=60
  assert.deepEqual(adCommand('edit',current,form,false),{kind:'ad_manage',id:'edition',revision:4,expectedQuantity:'12.125',action:'edit',side:'sell',price:'7.25',quantity:'12.125001',minimum:'1',maximum:'15',paymentMinutes:60})
  assert.equal(adHoldChange('edit',current,form),'0.000001')
  for (const quantity of ['-1','1e3','0','.0000001','']) assert.equal(adHoldChange('edit',current,{...form,quantity}),'')
  assert.equal(adHoldChange('pause',current,form),'-12.125')
  assert.equal(adHoldChange('edit',{...current,status:'paused'},form),'0')
  assert.equal(adHoldChange('resume',{...current,status:'paused'},form),'12.125')
  assert.equal(adHoldChange('resume',{...current,side:'buy',status:'paused'},form),'0')
  assert.equal(adCommand('close',current,form,false).expectedQuantity,'12.125')
})
test('保留旧版通道，修改私有收款说明仅按所选方式提交',()=>{
  const original=adForm(current);original.payAccounts.bank='different';original.methods.push('wechat')
  assert.throws(()=>adCommand('edit',current,original,false),/微信/)
  original.payAccounts.wechat='edited-wechat'
  assert.deepEqual(adCommand('edit',current,original,false).payAccounts,{bank:'different',wechat:'edited-wechat'})
  assert.equal(adCommand('edit',current,original,true).payAccounts,undefined)
  assert.equal(current.payAccounts.bank,'original');assert.deepEqual(current.methods,['bank'])
  const legacy={...current,methods:[],payAccounts:{}}
  assert.equal(adCommand('edit',legacy,adForm(legacy),false).methods,undefined)
})
test('发布、暂停保存及数量和付款时限边界',()=>{
  const form={...adForm(),side:'sell',status:'paused',quantity:'999999999.999999',price:'.01',minimum:'1',maximum:'10'}
  const body=adCommand('publish',null,form,true)
  assert.equal(body.quantity,'999999999.999999');assert.equal(body.status,'paused')
  assert.equal(adHoldChange('publish',null,form),'0')
  for(const bad of [{quantity:'1e2'},{quantity:'.0000001'},{price:'0.001'},{quantity:'2'},{paymentMinutes:20},{methods:[]}]){
    assert.throws(()=>adCommand('publish',null,{...form,...bad},true))
  }
})
import { adNotesHash, merchantNote, validMerchantNote } from '../utils/merchantAdNotes.js'
import { createHash } from 'node:crypto'

test('商家留言保留换行和补充平面字符，旧广告可修改和清空', () => {
  const remarks = '💬'.repeat(1200), autoReply = '第一行\n第二行'
  assert.equal(merchantNote('第一行\r\n第二行 '), autoReply)
  assert.equal(validMerchantNote(remarks), true)
  for (const value of [remarks + '字', '', null, {}, '文字\x00', '\ud800'])
    assert.equal(validMerchantNote(value), false)
  assert.equal(adNotesHash(remarks, autoReply), createHash('sha256').update(JSON.stringify([remarks, autoReply])).digest('hex'))
  const ad = { ...current, remarks, autoReply }, form = adForm(ad)
  assert.equal(form.autoReply, autoReply)
  assert.equal(adCommand('edit', ad, form, false).remarks, undefined)
  form.remarks = '  '
  const changed = adCommand('edit', ad, form, false)
  assert.deepEqual([changed.kind, changed.remarks, changed.autoReply], ['c2c_edit_ad', '', autoReply])
})
