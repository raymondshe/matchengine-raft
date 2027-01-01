import test from 'node:test'
import assert from 'node:assert/strict'
import { bookTerms, usableAt, matchesBookReceipt, validBookPolicy } from '../utils/withdrawalBook.js'
const a={network:'ERC20',asset:'*',address:'0x'+'2a'.repeat(20),label:' 冷钱包 ',listed:true}
test('地址变更仅绑定选定币种、网络、白名单和地址，验证码和身份资料留在验证表单',()=>{
 const t=bookTerms(0,'add',{...a,token:'session',code:'00001111'})
 assert.deepEqual(t,{revision:0,action:'add',entry:{...a,label:'冷钱包'}})
 assert.throws(()=>bookTerms(-1,'add',a));assert.throws(()=>bookTerms(0,'add',{...a,address:'0x1234'}))
 assert.throws(()=>bookTerms(0,'add',{...a,label:'A\nB'}))
 assert.deepEqual(bookTerms(5,'settings',{enabled:false,lockHours:72}),{revision:5,action:'settings',enabled:false,lockHours:0})
})
test('收执核对完整原地址及版本，TRON、BTC 和 SOL 地址保留原大小写',()=>{
 const policy={revision:1,enabled:true,lockHours:24,holdUntil:0}
 const terms=bookTerms(0,'add',a)
 const r={owner:'u',operation:'key',action:'add',policy,entry:{...terms.entry,id:'1',listedAt:10,removed:false}}
 assert.ok(matchesBookReceipt(r,'u','key',terms));assert.equal(usableAt(r.entry,policy),86410)
 for(const props of [{owner:'other'},{operation:'other'},{action:'edit'},{policy:{...policy,revision:2}},{entry:{...r.entry,address:'0x'+'12'.repeat(20)}}])assert.equal(matchesBookReceipt({...r,...props},'u','key',terms),false)
 assert.ok(!validBookPolicy({...policy,enabled:false}));assert.ok(!validBookPolicy({...policy,lockHours:12}))
 const tr={...terms,entry:{...terms.entry,network:'TRC20',address:'TCaseSensitive'}}
 assert.equal(matchesBookReceipt({...r,entry:{...r.entry,...tr.entry,address:'TCASESENSITIVE'}},'u','key',tr),false)
})
