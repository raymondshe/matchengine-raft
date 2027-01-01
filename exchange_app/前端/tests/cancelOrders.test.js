import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope,ref } from 'vue'
import { validCancelOrderQuote, validCancelResult, validCancelDetail, useCancelOrders } from '../services/cancelOrders.js'

const batch='bc838f23-9536-4e57-91e2-0534e225db3a'
const scope={wallet:'margin:ETH',symbol:'ETH',side:'sell',category:'all'}
const assets=[{asset:'ETH',reserved:'0.75',repayCap:'0.125'}]
const quote={id:batch,owner:'m',scope,serverTime:100,expiresMs:60100,count:3,orders:2,conditions:1,assets,
  authorization:{signature:'a'.repeat(64),terms:{id:batch,scope,expiresMs:60100,reviewed:3,orders:'9007199254740993',spotPlans:'7',exitPlans:'0',revision:'0',
    preview:{orders:2,conditions:1,assets:structuredClone(assets)}}}}
const result={id:batch,owner:'m',scope,createdMs:200,reviewed:3,result:{count:2,orders:1,conditions:1,assets:[
  {asset:'ETH',released:'0.30000002',repaid:'0.1',available:'0.20000002'}]}}
const tick=()=>new Promise(r=>setImmediate(r))

test('bulk confirmation binds the displayed account, signed scope, caps and exact database frontiers',()=>{
  assert.ok(validCancelOrderQuote(quote,'m',scope))
  for(const mutate of [q=>q.scope={...scope,symbol:'BTC'},q=>q.assets[0].reserved='1',q=>q.assets[0].repayCap='0.76',
    q=>q.count++,q=>q.authorization.terms.id='other',q=>q.authorization.terms.orders=9007199254740992,
    q=>q.authorization.terms.listRevision='-1',q=>q.authorization.terms.listRevision='0',
    q=>q.authorization.terms.expiresMs++,q=>q.authorization.signature='short']){
    const q=structuredClone(quote);mutate(q)
    assert.ok(!validCancelOrderQuote(q,'m',scope))
  }
  assert.ok(!validCancelOrderQuote(quote,'different',scope))
  assert.ok(!validCancelOrderQuote(quote,'m',{...scope,side:'buy'}))
  assert.ok(validCancelOrderQuote({...quote,authorization:null,count:0,orders:0,conditions:0,assets:[]},'m',scope))
})

test('actual refunds after partial fills use exact decimals and link each child to the reviewed batch',()=>{
  assert.ok(validCancelResult(result,'m',batch))
  for(const mutate of [r=>r.owner='other',r=>r.result.assets[0].available='0.20000003',r=>r.result.count=4,r=>r.result.conditions++,r=>r.result.assets.push(r.result.assets[0])]){
    const r=structuredClone(result);mutate(r);assert.ok(!validCancelResult(r,'m',batch))
  }
  const row={kind:'spot_condition',id:batch,order:null,symbol:'ETH',side:'sell',asset:'ETH',quantity:'.1',filled:'0',released:'0.1',repaid:'0',loanReceipt:null}
  const page={viewer:'m',batch:result,result:result.result,items:[row]}
  assert.equal(validCancelDetail(page,'m',batch),false)
  row.quantity='0.1';assert.ok(validCancelDetail(page,'m',batch));assert.ok(!validCancelDetail({...page,viewer:'other'},'m',batch))
})

test('lost response after application teardown recovers the original batch without resubmitting its signature',async()=>{
  const owner=ref('m'),token=ref('t'),saved=new Map(),record=[],taken=[]
  let forged=true
  const api=async (path,method,body,key)=>{
    taken.push({path,key})
    if(path==='/command')throw Error('response lost')
    return {owner:owner.value,operation:key,id:forged?'swapped-id':key,status:'posted',batch:result}
  }
  const mount=()=>{
    const root=effectScope(),svc=root.run(()=>useCancelOrders(owner,{token,origin:'/api',request:api,accepted:r=>record.push(r.id),store:{
      get:k=>saved.get(k),set:(k,v)=>saved.set(k,v),remove:k=>saved.delete(k)}}))
    return {root,svc}
  }
  const first=mount();assert.ok(!await first.svc.submit(quote));assert.equal(first.svc.pending.value,batch)
  assert.deepEqual([...saved.values()],[batch]);first.root.stop()
  const second=mount();await tick();assert.ok(second.svc.error.value);assert.equal(second.svc.pending.value,batch)
  owner.value='another';assert.equal(second.svc.pending.value,'');assert.deepEqual(record,[])
  forged=false;owner.value='m';await tick()
  assert.equal(second.svc.pending.value,'');assert.deepEqual(record,[batch])
  assert.equal(taken.filter(r=>r.path==='/command').length,1);assert.equal(taken[0].key,batch)
  second.root.stop()
})
