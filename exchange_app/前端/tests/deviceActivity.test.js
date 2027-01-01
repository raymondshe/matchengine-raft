import test from 'node:test'
import assert from 'node:assert/strict'
import {deviceRequestPage,noticeText,validDeviceDecline} from '../utils/deviceActivity.js'

const request={id:'ab'.repeat(16),peerIp:'127.0.0.1',label:'值班手机',requestedAtMs:1000,expiresAtMs:601000,status:'ready'}
const page={owner:'owner',checkedAtMs:4000,items:[request]}
test('换机申请核对当前账户、有效期、独立公开编号及发送状态',()=>{
  assert.deepEqual(deviceRequestPage(page,'owner'),[request])
  for(const p of [{...page,owner:'another'},{...page,items:[request,request]},{...page,checkedAtMs:601000},
    {...page,items:[{...request,id:'original-mail-code'}]},{...page,items:[{...request,status:'used'}]},
    {...page,items:[{...request,label:''}]}])assert.throws(()=>deviceRequestPage(p,'owner'))
  assert.deepEqual(deviceRequestPage({...page,items:[]},'owner'),[])
})
test('兼容未记录的旧来源和 IPv4、IPv6 直接连接地址',()=>{
  for(const peerIp of [null,'0.0.0.0','192.168.1.100','::1','::','2001:db8::7','fd01:0:1:2:3:4:5:6']){
    const item={...request,peerIp,label:null,status:'sending'}
    assert.deepEqual(deviceRequestPage({...page,items:[item]},'owner'),[item])
  }
  for(const peerIp of ['','300.1.1.1','::1::2','client.invalid','ab','192.168.0.1:443','<unknown>'])
    assert.throws(()=>deviceRequestPage({...page,items:[{...request,peerIp}]},'owner'))
})
test('拒绝结果绑定已确认的申请、账户和安全记录，不把旧会话的回包显示在新账户',()=>{
  const r={owner:'owner',state:'declined',event:'71',request:request.id,declinedAtMs:1001}
  assert.equal(validDeviceDecline(r,'owner',request),true)
  for(const v of [{...r,owner:'other'},{...r,state:'used'},{...r,request:'aa'.repeat(16)},
    {...r,event:71},{...r,event:'01'},{...r,declinedAtMs:999},null])
    assert.equal(validDeviceDecline(v,'owner',request),false)
})
test('通知回执区分邮件服务接收、本地投递、等待重试和未知状态',()=>{
  assert.equal(noticeText(null),'')
  assert.equal(noticeText({state:'sent',transport:'smtp'}),'邮件服务已接收')
  assert.equal(noticeText({state:'sent',transport:'local-mailbox'}),'已投递本地调试信箱')
  assert.match(noticeText({state:'queued',attempts:0}),/待投递/)
  assert.match(noticeText({state:'queued',attempts:2}),/重试/)
  assert.match(noticeText({state:'sending'}),/正在投递/)
  assert.match(noticeText({state:'sent',transport:'unrecognized'}),/待核对/)
})
