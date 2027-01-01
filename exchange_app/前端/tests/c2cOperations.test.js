import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope, ref } from 'vue'
import { operationTerms, useC2cOperations } from '../services/c2cOperations.js'
import {orderTopup} from '../utils/c2cFast.js'

const draft = {
  kind: 'p2p_order',
  ad: 'ad-one',
  channel: 'wechat',
  quantity: '10.1',
  payment: 'private merchant instructions'
}
function setup() {
  const storage = new Map(),
    posted = [],
    server = new Map(),
    calls = []
  let id = 0,
    mode = 'success'
  const owner = ref('seller'),
    token = ref('session')
  const wait = () => new Promise((r) => setImmediate(r))
  async function request(path, method, body, nonce) {
    const key = owner.value + '/' + nonce
    calls.push({ path, nonce })
    if (path === '/command') {
      if (mode === 'before') throw Error('disconnected before commit')
      if (mode === 'wrong') {
        const e = Error('验证码无效')
        e.status = 422
        throw e
      }
      const action = operationTerms(body)
      const receipt = {
        owner: owner.value,
        operation: nonce,
        action: action.action,
        target: action.target,
        status: 'posted',
        order: action.action === 'create' ? 'order-1' : action.target,
        item: { id: action.action === 'create' ? 'order-1' : action.target }
      }
      if(action.approved) Object.assign(receipt.item,{fiat:action.approved.fiat,offerQuote:{...action.approved,accepted:action.approved.issued+10}})
      if(action.expressReceiving) receipt.item.expressReceiving={...action.expressReceiving}
      if (action.action==='release_remind') Object.assign(receipt.item,{owner:owner.value,period:action.period,previousReminder:action.previousReminder,reminder:'91',atMs:310000,nextAtMs:610000})
      if (action.review) Object.assign(receipt.item, {owner:owner.value,review:action.review})
      if(action.fast){
        const {review,party,quantity,fiat,channel,proof,replyDueMs}=action.fast
        receipt.item.fastGuarantee={review,party,quantity,fiat,channel,proof,merchant:owner.value,action:action.action,
          order:action.target,proofDigest:proof?'b'.repeat(64):null,startedMs:replyDueMs+1,dueMs:replyDueMs+259200001,
          state:'held',held:quantity,paid:'0',endedMs:null,event:'200',termsDigest:'f'.repeat(64)}
      }
      server.set(key, receipt)
      if (mode === 'after') throw Error('response lost')
      return receipt.item
    }
    const result = server.get(key) || {
      owner: owner.value,
      operation: nonce,
      ...body,
      status: 'missing',
      item: null,
      order: null
    }
    if (path.endsWith('/abandon') && result.status === 'missing') {
      result.status = 'abandoned'
      server.set(key, result)
    }
    return result
  }
  const api = () => {
    const scope = effectScope(),
      service = scope.run(() =>
        useC2cOperations(owner, {
          token,
          origin: '/api',
          request,
          store: {
            get: (k) => storage.get(k),
            set: (k, v) => storage.set(k, structuredClone(v)),
            remove: (k) => storage.delete(k)
          },
          newKey: () => 'op-' + ++id,
          posted: (r) => posted.push(r)
        })
      )
    return { scope, service }
  }
  return { api, storage, calls, posted, server, owner, token, wait, mode: (v) => (mode = v) }
}

const guarantee={kind:'c2c_fast_settle',id:'order-1',confirmed:true,terms:{order:'order-1',review:'9',
  party:'counterparty',merchant:'seller',action:'fast_release',quantity:'1.001',fiat:'7.11',channel:'bank',
  holdMs:259200000,capPercent:80,replyDueMs:12000,bond:'100'},evidence:'19',shareProof:true}
test('本单补款只使用当前商家确认的金额和申诉条款',()=>{
  const q={kind:'merchant_bond_topup',forOrder:guarantee.terms,quantity:'0.000002',expectedPosted:'100',expectedRequired:'100'}
  const offer={terms:guarantee.terms,available:false,topup:q}
  assert.deepEqual(orderTopup(offer,'seller'),q)
  assert.equal(orderTopup(offer,'counterparty'),null)
  assert.equal(orderTopup({...offer,available:true},'seller'),null)
  for(const change of [{quantity:'0'},{quantity:'0.0000001'},{expectedPosted:'99'},{kind:'transfer'},{forOrder:{...q.forOrder,review:'10'}}])
    assert.equal(orderTopup({...offer,topup:{...q,...change}},'seller'),null)
})
test('快速收币丢失回执后绑定原金额和已授权的凭证，验证码仅留在内存',async()=>{
  const f=setup(), first=f.api(), proof={challenge:'private-mail-challenge',code:'13245768'}
  f.mode('after')
  assert.equal(await first.service.submit(guarantee,proof),false)
  const e=first.service.entries.value[0],saved=JSON.stringify([...f.storage])
  assert.ok(!saved.includes(proof.challenge) && !saved.includes(proof.code));first.scope.stop()
  const record=f.server.get('seller/'+e.nonce), original=structuredClone(record)
  record.item.fastGuarantee.quantity='1.01'
  const next=f.api();await f.wait()
  assert.equal(next.service.entries.value.length,1)
  assert.match(next.service.error.value,/保证金回执/)
  f.server.set('seller/'+e.nonce,original)
  assert.equal(await next.service.check(e),'posted')
  assert.equal(next.service.entries.value.length,0)
  assert.equal(f.calls.filter(x=>x.path==='/command').length,1)
  next.scope.stop()
})
test('快速取消不公开图片，验证码错误必须在原设备上按相同编号重试',async()=>{
  const body={kind:guarantee.kind,confirmed:true,id:guarantee.id,terms:{...guarantee.terms,action:'fast_cancel'}}
  assert.throws(()=>operationTerms({...guarantee,shareProof:false}))
  assert.throws(()=>operationTerms({...body,evidence:'23'}))
  assert.throws(()=>operationTerms({...body,terms:{...body.terms,holdMs:10}}))
  const f=setup(),run=f.api()
  f.mode('wrong')
  assert.equal(await run.service.submit(body,{code:'00000000',challenge:'c'}),false)
  const e=run.service.entries.value[0]
  assert.equal(e.phase,'missing');assert.equal(run.service.canRetry(e),false)
  assert.equal(run.service.retry(e),false)
  f.mode('success');assert.equal(await run.service.submit(body,{code:'12345678',challenge:'c'}),true)
  assert.deepEqual(f.calls.filter(x=>x.path==='/command').map(x=>x.nonce),[e.nonce,e.nonce])
  run.scope.stop()
})

test('lost checkout response is found on remount without persisting payment information or resubmitting', async () => {
  const f = setup(),
    first = f.api()
  f.mode('after')
  assert.equal(await first.service.submit(draft), false)
  const serialized = JSON.stringify([...f.storage])
  assert.ok(!serialized.includes(draft.payment))
  assert.ok(!serialized.includes(draft.quantity))
  assert.equal(first.service.entries.value[0].phase, 'sending')
  first.scope.stop()
  const next = f.api()
  await f.wait()
  assert.equal(next.service.entries.value.length, 0)
  assert.equal(next.service.result.value.id, 'order-1')
  assert.equal(f.calls.filter((c) => c.path === '/command').length, 1)
  next.scope.stop()
})
test('uncommitted request keeps its identifier, mismatched edited terms require reconciliation', async () => {
  const f = setup(),
    { scope, service } = f.api()
  f.mode('before')
  await service.submit(draft)
  const [op] = service.entries.value
  await service.check(op)
  const matched = service.entries.value[0]
  assert.ok(service.canRetry(matched))
  assert.throws(() => service.prepare({ ...draft, quantity: '11' }), /待核对/)
  f.mode('success')
  await service.retry(matched)
  assert.equal(f.calls.filter((c) => c.path === '/command').at(-1).nonce, op.nonce)
  assert.equal(service.result.value.action, 'create')
  scope.stop()
})
test('unknown operation can be conclusively closed and restarted without carrying data between accounts', async () => {
  const f = setup(),
    { scope, service } = f.api()
  f.mode('before')
  await service.submit(draft)
  const [op] = service.entries.value
  f.owner.value = 'other'
  assert.equal(service.entries.value.length, 0)
  f.owner.value = 'seller'
  await f.wait()
  await service.check(service.entries.value[0], true)
  assert.equal(service.entries.value.length, 0)
  assert.equal(f.server.get('seller/' + op.nonce).status, 'abandoned')
  assert.notEqual(service.prepare(draft).nonce, op.nonce)
  scope.stop()
})

test('lost appeal replies retain the original case and nonce after remount and reject a mismatched receipt', async () => {
  const f=setup(),body={kind:'c2c_appeal_reply',id:'order-2',review:'12',response:'agreed'}
  const first=f.api()
  f.mode('after')
  assert.equal(await first.service.submit(body),false)
  const [entry]=first.service.entries.value
  assert.equal(entry.review,'12')
  assert.throws(()=>first.service.prepare({...body,review:'13'}),/待核对/)
  assert.throws(()=>operationTerms({...body,review:'0'}),/申诉编号/)
  first.scope.stop()
  const receipt=f.server.get('seller/'+entry.nonce)
  for (const wrong of [{review:'13'}, {id:'foreign'}, {owner:'other'}]) {
    receipt.item={id:body.id,owner:'seller',review:body.review,...wrong}
    const mounted=f.api()
    await f.wait()
    assert.match(mounted.service.error.value,/不一致/)
    assert.equal(mounted.service.entries.value[0].nonce,entry.nonce)
    mounted.scope.stop()
  }
  receipt.item={id:body.id,owner:'seller',review:body.review}
  const final=f.api()
  await f.wait()
  assert.equal(final.service.result.value.action,'appeal_reply')
  assert.deepEqual(final.service.entries.value,[])
  assert.equal(f.calls.filter(x=>x.path==='/command').length,1)
  final.scope.stop()
})
test('authorization is ephemeral and bound to one financial operation across bad-code retries', async () => {
  const f = setup(),
    { scope, service } = f.api(),
    body = { kind: 'p2p_step', id: 'order-2', step: 'release' },
    proof = { challenge: 'mail-proof', code: '99242424' }
  const original = service.prepare(body)
  f.mode('wrong')
  await service.submit(body, proof)
  assert.match(service.error.value, /验证码/)
  assert.equal(service.entries.value[0].nonce, original.nonce)
  assert.equal(service.canRetry(service.entries.value[0]), false)
  assert.ok(!JSON.stringify([...f.storage]).includes(proof.code))
  assert.ok(!JSON.stringify([...f.storage]).includes(proof.challenge))
  assert.equal(operationTerms({ ...body, verification: proof }).signature, operationTerms(body).signature)
  f.mode('success')
  await service.submit(body, proof)
  assert.equal(f.calls.filter((x) => x.path === '/command').at(-1).nonce, original.nonce)
  scope.stop()
})

test('recognizes an earlier client operation identifier and verifies its original terms without storing them', async () => {
  const storage = new Map(),
    calls = [],
    cleared = [],
    scope = effectScope()
  const owner = ref('owner'),
    key = 'sha256:old-command',
    nonce = 'existing-checkout-operation'
  const service = scope.run(() =>
    useC2cOperations(owner, {
      token: ref('active'),
      origin: '/api',
      newKey: () => {
        throw Error('must reuse old key')
      },
      legacy: (intent) => (intent.ad === draft.ad ? { key, nonce } : null),
      forget: (key, n) => cleared.push([key, n]),
      store: {
        get: (k) => storage.get(k),
        set: (k, v) => storage.set(k, structuredClone(v)),
        remove: (k) => storage.delete(k)
      },
      request: async (path, method, body, n) => {
        calls.push({ path, body, n })
        return {
          owner: 'owner',
          operation: n,
          action: 'create',
          target: draft.ad,
          order: 'original-order',
          item: { id: 'original-order' },
          status: 'posted',
          historical: true
        }
      }
    })
  )
  const entry = service.prepare(draft)
  assert.equal(entry.nonce, nonce)
  assert.ok(!JSON.stringify([...storage]).includes(draft.payment))
  assert.equal(await service.check(entry), 'posted')
  assert.deepEqual(calls, [
    {
      path: '/c2c/operations/receipt',
      body: { action: 'create', target: draft.ad, intent: draft },
      n: nonce
    }
  ])
  assert.deepEqual(cleared, [[key, nonce]])
  assert.equal(service.entries.value.length, 0)
  scope.stop()
})

test('an acknowledgement arriving after an account change cannot replace another customer’s view', async () => {
  const store = new Map(),
    owner = ref('first'),
    token = ref('session-1')
  let complete
  const scope = effectScope()
  const service = scope.run(() =>
    useC2cOperations(owner, {
      token,
      origin: '/api',
      newKey: () => 'customer-operation',
      store: { get: (k) => store.get(k), set: (k, v) => store.set(k, v), remove: (k) => store.delete(k) },
      request: () =>
        new Promise((done) => {
          complete = done
        })
    })
  )
  const pending = service.submit(draft)
  owner.value = 'second'
  token.value = 'session-2'
  complete({ id: 'first-order' })
  assert.equal(await pending, false)
  assert.equal(service.result.value, null)
  assert.deepEqual(service.entries.value, [])
  scope.stop()
})

test('a lost cancellation request is reconciled against the originally reviewed outcome after restart', async () => {
  const f = setup()
  const body = { kind: 'p2p_step', id: 'order-17', step: 'cancel', unpaid: true, cancelReason: 'seller_details', expectedOutcome: 'waiting' }
  f.mode('after')
  const first = f.api()
  assert.equal(await first.service.submit(body), false)
  const [entry] = first.service.entries.value
  assert.equal(entry.expectedOutcome, 'waiting')
  assert.ok(!JSON.stringify([...f.storage]).includes(body.cancelReason))
  assert.throws(() => first.service.prepare({ ...body, expectedOutcome: 'direct' }), /待核对/)
  first.scope.stop()
  const receipt = f.server.get('seller/' + entry.nonce)
  const good = { id: body.id, owner: 'seller', request: '9007199254740993', outcome: 'waiting' }
  for (const wrong of [{ outcome: 'direct' }, { request: 12 }, { owner: 'another' }, { id: 'other-order' }]) {
    receipt.item = { ...good, ...wrong }
    const found = f.api()
    await f.wait()
    assert.match(found.service.error.value, /申请不一致/)
    assert.equal(found.service.entries.value[0].nonce, entry.nonce)
    found.scope.stop()
  }
  receipt.item = good
  const next = f.api()
  await f.wait()
  assert.deepEqual(next.service.entries.value, [])
  assert.equal(next.service.result.value.id, body.id)
  assert.equal(f.calls.filter(c => c.path === '/command').length, 1)
  next.scope.stop()
})

test('confirmation and withdrawal bind the exact attempt to the active account', async () => {
  for (const [step, outcome] of [['cancel_accept', 'accepted'], ['cancel_withdraw', 'withdrawn']]) {
    const f = setup()
    const body = { kind: 'p2p_step', id: 'order-42', step, request: '9007199254740993' }
    assert.throws(() => operationTerms({ ...body, request: 9007199254740992 }), /编号无效/)
    f.mode('after')
    const first = f.api()
    await first.service.submit(body)
    const [entry] = first.service.entries.value
    const receipt = f.server.get('seller/' + entry.nonce)
    const original = { id: body.id, owner: 'seller', request: body.request, outcome }
    receipt.item = { ...original, request: '9007199254740992' }
    assert.throws(() => first.service.prepare({ ...body, request: '9007199254740995' }), /待核对/)
    f.owner.value = 'new-user'
    assert.deepEqual(first.service.entries.value, [])
    first.scope.stop()
    f.owner.value = 'seller'
    const remount = f.api()
    await f.wait()
    assert.equal(remount.service.result.value, null)
    assert.equal(remount.service.entries.value[0].nonce, entry.nonce)
    receipt.item = { ...original, outcome: 'automatic' }
    await remount.service.check(entry)
    assert.equal(remount.service.result.value, null)
    receipt.item = original
    assert.equal(await remount.service.check(entry), 'posted')
    assert.equal(remount.service.result.value.action, step)
    assert.equal(f.calls.filter(c => c.path === '/command').length, 1)
    remount.scope.stop()
  }
})

test('an acknowledged reminder survives a lost response and remount without sending twice', async () => {
  const f=setup(), first=f.api()
  f.mode('after')
  await first.service.submit({kind:'c2c_release_remind',id:'order',period:'7',previousReminder:'0'})
  assert.equal(first.service.entries.value[0].phase,'sending')
  first.scope.stop()
  const next=f.api()
  await f.wait()
  assert.equal(next.service.entries.value.length,0)
  assert.equal(next.service.result.value.id,'order')
  assert.equal(f.calls.filter(c=>c.path==='/command').length,1)
  next.scope.stop()
})

test('快捷订单断线恢复须匹配原报价和收款版本，设备存储只保留核对字段', async () => {
  const f=setup(), first=f.api()
  const approved={quoteId:'fb7e3d46-8535-4fa8-be9f-becda4213a38',listing:'ad-one',edition:'1',stage:'quote',kind:'saved',revision:3}
  const body={kind:'p2p_order',ad:'ad-one',channel:'alipay',expectedPrice:'7',quantity:'2',
    expressQuote:'opaque-private-signature',payee:{id:'private-method-identity',revision:3},
    expressReceiving:{...approved,account:'private-account'}}
  f.mode('after')
  assert.equal(await first.service.submit(body),false)
  const stored=JSON.stringify([...f.storage])
  for (const text of ['opaque-private-signature','private-method-identity','private-account']) assert.ok(!stored.includes(text))
  assert.deepEqual(first.service.entries.value[0].expressReceiving,approved)
  const reply=[...f.server.values()][0].item
  reply.expressReceiving={...approved,revision:4}
  first.scope.stop()
  const remount=f.api();await f.wait()
  assert.equal(remount.service.entries.value.length,1)
  assert.equal(remount.service.result.value,null)
  reply.expressReceiving=approved
  await remount.service.check(remount.service.entries.value[0]);await f.wait()
  assert.equal(remount.service.entries.value.length,0)
  assert.equal(remount.service.result.value.id,'order-1')
  assert.equal(f.calls.filter(c=>c.path==='/command').length,1)
  remount.scope.stop()
})

test('自选广告断线重启只恢复同一报价，不保存在途凭证和收款资料', async () => {
  const f=setup(), first=f.api()
  const approved={id:'quote-1',ad:'ad-one',listing:'ad-one',edition:'1',merchant:'shop',side:'sell',channel:'wechat',unit:'CNY',amount:'70',asset:'USDT',fiatAsset:'CNY',price:'7',quantity:'10',fiat:'70',bond:'100',paymentMinutes:15,issued:200000,expires:260000}
  const body={...draft,kind:'c2c_take_offer',quoteId:approved.id,offerQuote:'private-proof',quantity:'10',approved:{...approved,internal:'private-extra'}}
  f.mode('after');assert.equal(await first.service.submit(body),false)
  const snapshot=JSON.stringify([...f.storage])
  for(const secret of ['private-proof','private-extra',draft.payment])assert.ok(!snapshot.includes(secret))
  assert.deepEqual(first.service.entries.value[0].approved,approved)
  const stored=[...f.server.values()][0].item
  const original=stored.offerQuote
  stored.offerQuote={...original,fiat:'69.99'}
  first.scope.stop()
  const next=f.api();await f.wait()
  assert.equal(next.service.entries.value.length,1)
  assert.equal(next.service.result.value,null)
  stored.offerQuote=original
  await next.service.check(next.service.entries.value[0]);await f.wait()
  assert.equal(next.service.entries.value.length,0)
  assert.equal(next.service.result.value.id,'order-1')
  assert.equal(f.calls.filter(c=>c.path==='/command').length,1)
  next.scope.stop()
})

test('快捷浮动价重启后仍按原行情时间和汇率查回同一笔成交',async()=>{
  const f=setup(), first=f.api()
  const price={basisPoints:10000,rate:'7.005',asOf:1780000000,source:'configured'}
  const body={kind:'p2p_order',ad:'shop',expectedPrice:'7.01',channel:'bank',quantity:'2',
    expressQuote:'private-original-proof',floatingPrice:price}
  f.mode('after')
  assert.equal(await first.service.submit(body),false)
  assert.deepEqual(first.service.entries.value[0].floatingPrice,price)
  assert.ok(!JSON.stringify([...f.storage]).includes('private-original-proof'))
  const ack=[...f.server.values()][0].item
  ack.floatingPrice={...price,rate:'7.006',asOf:price.asOf+10}
  first.scope.stop()
  const next=f.api();await f.wait()
  assert.equal(next.service.entries.value.length,1)
  assert.equal(next.service.result.value,null)
  ack.floatingPrice=price
  await next.service.check(next.service.entries.value[0])
  assert.equal(next.service.result.value.id,'order-1')
  assert.equal(f.calls.filter(c=>c.path==='/command').length,1)
  next.scope.stop()
})
