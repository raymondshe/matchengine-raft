import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope, reactive, ref } from 'vue'
import { usePositionMargin } from '../services/positionMargin.js'

const settle = () => new Promise(resolve => setImmediate(resolve))
const tag = 'a'.repeat(64)
const proposal = { direction:'add',amount:'25',quote:tag,marginAfter:'325',freeAfter:'575' }
const result = { id:'payment-reference',contract:'lot',owner:'one',direction:'add',amount:'25',marginAfter:'325' }
const snapshot = (owner='one',contract='lot') => ({owner,contract,margin:'300',free:'600',maxAdd:'600',maxRemove:'0'})
function harness(request, command, stored=new Map(), props=reactive({owner:'one',contract:'lot'})) {
  const scope = effectScope()
  let changes=0
  const store={ getStorageSync:key=>stored.get(key),setStorageSync:(key,value)=>stored.set(key,value),removeStorageSync:key=>stored.delete(key) }
  const state=scope.run(()=>usePositionMargin(props,{token:ref('session'),request,command,origin:'test',store,changed:()=>changes++}))
  return {state,props,stored,close:()=>scope.stop(),changes:()=>changes}
}

test('保证金回报丢失后重新打开可读取原流水，保留的恢复信息只有确认码',async()=>{
  let writes=0,lookups=0
  const stored=new Map()
  const request=async(path,method,body)=>{
    if(path.endsWith('/receipt')) {
      lookups++
      assert.equal(method,'POST');assert.deepEqual(body,{contract:'lot',quote:tag})
      return {owner:'one',contract:'lot',item:result}
    }
    return path.includes('direction=')?{...snapshot(),proposal}:snapshot()
  }
  const first=harness(request,async(body,nonce)=>{
    writes++
    assert.equal(nonce,tag);assert.deepEqual(body,{kind:'position_margin',contract:'lot',direction:'add',amount:'25',quote:tag})
    throw Error('response lost')
  },stored)
  await settle();first.state.amount.value='25';await first.state.preview();await first.state.submit()
  assert.equal(first.state.pending.value,tag);assert.equal(writes,1)
  assert.deepEqual([...stored.values()],[tag]);assert.ok(![...stored.keys()][0].includes('lot'))
  first.close()
  const reopened=harness(request,()=>{throw Error('unexpected write')},stored)
  await settle()
  assert.equal(reopened.state.receipt.value.id,result.id)
  assert.equal(reopened.state.pending.value,'');assert.equal(stored.size,0)
  assert.equal(lookups,1);assert.equal(writes,1);assert.equal(reopened.changes(),1);reopened.close()
})

test('输入、账户或仓位变化会丢弃迟到的预览，账户之间不能串用回报',async()=>{
  let deliver
  const p=reactive({owner:'one',contract:'lot'})
  const h=harness(async path=>{
    if(path.includes('direction='))return new Promise(done=>{deliver=done})
    return snapshot(p.owner,p.contract)
  },()=>{throw Error('unexpected write')},new Map(),p)
  await settle()
  h.state.amount.value='25';const first=h.state.preview();h.state.amount.value='26'
  deliver({...snapshot(),proposal});await first
  assert.equal(h.state.proposed.value,null)
  const second=h.state.preview()
  p.owner='two';p.contract='different'
  deliver({...snapshot(),proposal});await second;await settle()
  assert.equal(h.state.snapshot.value.owner,'two');assert.equal(h.state.snapshot.value.contract,'different')
  assert.equal(h.state.proposed.value,null);assert.equal(h.state.pending.value,'');assert.equal(h.changes(),0)
  h.close()
})

test('刷新仓位已结算和不同回报时保护确认状态',async()=>{
  let closed=false
  const h=harness(async path=>{
    if(closed)throw Object.assign(Error('已结算'),{status:422})
    return path.includes('direction=')?{...snapshot(),proposal}:snapshot()
  },async()=>({...result,amount:'35'}))
  await settle();h.state.amount.value='25';await h.state.preview();await h.state.submit()
  assert.equal(h.state.receipt.value,null);assert.equal(h.state.pending.value,tag)
  assert.match(h.state.error.value,/不一致/)
  h.state.resetPending();await settle()
  closed=true;await h.state.reload()
  assert.equal(h.state.snapshot.value,null);assert.equal(h.changes(),0);h.close()
})
