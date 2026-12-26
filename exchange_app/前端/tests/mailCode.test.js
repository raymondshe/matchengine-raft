import test from 'node:test'
import assert from 'node:assert/strict'
import { beginMailCode, finishMailCode, mailCodeReceipt, validMailCode, validMailCodeStatus } from '../../shared/security/mail-code.js'

const owner='customer', operation='operation-unique-1'
const terms={revision:0,newCode:'Qk4_x3'}
const proof={owner,operation,revision:0,challenge:'12345678-1234-4123-a123-000000000000',
  authenticatorRequired:true,serverNow:10,resendAt:55,expires:610}
const saved={owner,operation,mailCode:{revision:1,enabled:true,changedMs:12450}}

test('邮件防钓鱼码的字符和版本规则在顾客与工作人员入口一致',()=>{
  for(const value of ['aB_123','AB12_3','abc_123','Qk4_x3','Abc_DeFg']) assert.ok(validMailCode(value))
  for(const value of ['abc12','abcdef12','AB12AB12','AA__BB','Ab1\n23','abc1@X','Qk4_雪3','012345678']) assert.ok(!validMailCode(value))
  assert.ok(validMailCodeStatus({revision:0,enabled:false,changedMs:null}))
  assert.ok(validMailCodeStatus(saved.mailCode))
  assert.ok(!validMailCodeStatus({...saved.mailCode,revision:0}))
})
test('邮件授权核对用户、操作编号、版本和有效期',async()=>{
  assert.deepEqual(await beginMailCode(async()=>proof,owner,terms,operation),proof)
  for(const patch of [{owner:'other'},{operation:'other'},{revision:2},{expires:10},{authenticatorRequired:undefined}])
    await assert.rejects(beginMailCode(async()=>({...proof,...patch}),owner,terms,operation))
  await assert.rejects(finishMailCode(()=>{throw Error('unexpected request')},owner,terms,operation,proof,'12345678',''),/动态码/)
})
test('设置确认断线通过非敏感操作编号查回执，不重发候选码和验证码',async()=>{
  const calls=[]
  const request=async (...args)=>{
    calls.push(args)
    if(args[0].endsWith('/confirm'))throw Error('连接中断')
    return {owner,operation,item:saved}
  }
  assert.deepEqual(await finishMailCode(request,owner,terms,operation,proof,'12345678','112233'),saved)
  assert.deepEqual(calls[1],['/auth/mail-code/receipt','POST',{},operation])
  await assert.rejects(mailCodeReceipt(async()=>({owner:'other',operation,item:saved}),owner,operation))
})
