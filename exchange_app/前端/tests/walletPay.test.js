import test from 'node:test'
import assert from 'node:assert/strict'
import {parsePayCode,payAmount,recoveryItem,validPayment,validPayments,validPreview,validChallenge} from '../utils/walletPay.js'

const sender='bfe8b79b-9048-44be-9f9f-36da29eae838'
const recipient='6b245482-8581-491b-a1db-5ffc10b6cfd2'
const id='244ecdcc-efea-41c8-b6f7-685873fedc67'
const q={id,recipient,asset:'USDT',expires:987000,amount:'10.00000001'}
const receipt={id,sender,recipient,asset:q.asset,created:q.expires-1,amount:q.amount,owner:sender,fee:'0',movement:'11',seq:'7',state:'sent'}

test('站内收款数量使用十进制最小单位，仅接受站内二维码',()=>{
  assert.equal(payAmount('.00000001'),'0.00000001')
  assert.equal(payAmount('010.12340000'),'10.1234')
  assert.equal(payAmount('1000000000.0'),'1000000000')
  for(const n of ['0','1e-4','+7',123,'1.000000001','1000000000.00000001','1e999','2,100','-1'])assert.equal(payAmount(n),'')
  assert.equal(parsePayCode(' XLP1-'+id+' '),id)
  for(const s of ['https://example.com/'+id,id,'XLP1-'+id+'#1','wxp://XLP1-'+id])assert.equal(parsePayCode(s),'')
})
test('收款人、资金可用和单笔挑战必须与原单一致',()=>{
  const p={owner:sender,terms:q,recipientName:'收款人',available:'10',sufficient:false,whitelist:false,holdUntil:0,serverNow:q.expires-100}
  assert.equal(validPreview(p,sender,id),true)
  assert.equal(validPreview({...p,sufficient:true},sender,id),false)
  assert.equal(validPreview({...p,terms:{...q,recipient:sender}},sender,id),false)
  const code={...p,challenge:recipient,resendAt:q.expires-55,delivery:'smtp',expires:q.expires,authenticatorRequired:true}
  assert.equal(validChallenge(code,sender,q),true)
  assert.equal(validChallenge({...code,expires:q.expires+1},sender,q),false)
  for(const change of [{amount:'10'},{asset:'ETH'},{recipient:sender},{id:sender}]){
    assert.equal(validChallenge(code,sender,{...q,...change}),false)
    assert.equal(validPayment(receipt,sender,{...q,...change}),false)
  }
})
test('收付断线核对只缓存原请求条款和编号，回执严格区分付款和收款',()=>{
  const nonce='device-test-100001'
  assert.deepEqual(recoveryItem(sender,{...q,authenticatorCode:'discard',code:'discard',challenge:recipient},nonce),{owner:sender,nonce,terms:q})
  assert.equal(recoveryItem(recipient,q,nonce),null)
  assert.ok(validPayment(receipt,sender,q))
  const page={owner:sender,items:[receipt],pending:[],next:'7',serverNow:q.expires}
  assert.ok(validPayments(page,sender))
  for(const patch of [{movement:'0'},{state:'received'},{asset:'XLAN'},{fee:'1'},{owner:recipient}]){
    assert.equal(validPayments({...page,items:[{...receipt,...patch}]},sender),false)
  }
  assert.equal(validPayments({...page,pending:[q]},sender),false)
  assert.equal(validPayments({...page,next:'10'},sender),false)
})
