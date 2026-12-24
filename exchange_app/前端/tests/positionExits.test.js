import test from 'node:test'
import assert from 'node:assert/strict'
import { closeFraction, exitDraft, exitCommand, aboveReference, validExitPlan, exitStateText, trailingLevels } from '../utils/positionExits.js'
const lot = {
  id: 'paired',
  side: 'long',
  quantity: '0.051',
  valuation: { ownTriggered: false, pairedTriggered: false }
}
const info = {
  selected: lot,
  exitContract: 'paired',
  exitPlan: null,
  mark: { price: '60000.00000001', fresh: true },
  lastTrade: { price: '61000' },
  frozen: false
}
const armed = {
  id: 'first',
  contract: 'paired',
  symbol: 'BTC',
  side: 'long',
  quantity: null,
  workingType: 'contract',
  state: 'armed',
  order: null,
  observedPrice: null,
  takeProfit: { trigger: '61500', execution: 'limit', price: '61200' },
  stopLoss: null
}

test('条件单按多空方向、触发来源和报价档位校验，保留八位参考价', () => {
  const draft = exitDraft(lot, null, 'mark')
  draft.takeProfit.trigger = '60000.01'
  draft.stopLoss.trigger = '60000.00'
  assert.equal(exitCommand(draft, info, 'BTC').stopLoss.trigger, '60000')
  draft.workingType = 'contract'
  assert.throws(() => exitCommand(draft, info, 'BTC'), /高于/)
  const short = { ...lot, side: 'short' },
    s = exitDraft(short, null, 'contract')
  s.takeProfit.trigger = '59900'
  s.stopLoss.trigger = '61000.01'
  const valid = exitCommand(s, { ...info, selected: short }, 'BTC')
  assert.deepEqual(valid.stopLoss, { trigger: '61000.01', execution: 'market' })
  assert.equal(aboveReference('short', 'takeProfit'), false)
  for (const trigger of ['1e5', '-50', '60000.001', '1000000000.01', '']) {
    const d = exitDraft(lot, null, 'mark')
    d.takeProfit.trigger = trigger
    assert.throws(() => exitCommand(d, info, 'BTC'))
  }
})
test('修改保留原条件编号、执行方式与账户仓位，普通截止与跨端替换使旧确认失效', () => {
  assert.ok(validExitPlan(armed))
  assert.equal(
    validExitPlan({ ...armed, stopLoss: { trigger: '9000', execution: 'limit', price: null } }),
    false
  )
  const d = exitDraft(lot, armed, 'mark')
  assert.equal(d.workingType, 'contract')
  assert.equal(d.takeProfit.price, '61200')
  assert.equal(d.replace, armed.id)
  d.sizeMode = 'fixed'
  d.quantity = '.0500'
  const i = { ...info, exitPlan: armed }
  const body = exitCommand(d, i, 'BTC')
  assert.equal(body.quantity, '0.05')
  assert.deepEqual(body.takeProfit, armed.takeProfit)
  for (const value of ['0.00001', '0.052', '0', 'Infinity']) {
    d.quantity = value
    assert.throws(() => exitCommand(d, i, 'BTC'))
  }
  d.sizeMode = 'all'
  assert.equal('quantity' in exitCommand(d, i, 'BTC'), false)
  for (const change of [
    { exitContract: 'different' },
    { selected: null },
    { exitPlan: { ...armed, id: 'replacement' } },
    { exitPlan: { ...armed, state: 'triggered' } },
    { frozen: true },
    { mark: { price: '60000', fresh: false } },
    { selected: { ...lot, valuation: null } },
    { lastTrade: null }
  ])
    assert.throws(() => exitCommand(d, { ...i, ...change }, 'BTC'))
})
test('空白及无效的限价条件不能悄悄变为市价，触发后的历史记录核对子委托', () => {
  const d = exitDraft(lot, null, 'mark')
  d.stopLoss.execution = 'limit'
  d.stopLoss.price = '59000'
  assert.throws(() => exitCommand(d, info, 'BTC'), /触发价/)
  d.stopLoss.trigger = '59000'
  d.stopLoss.price = '59000.001'
  assert.throws(() => exitCommand(d, info, 'BTC'), /委托价/)
  const p = {
    ...armed,
    state: 'triggered',
    leg: 'takeProfit',
    observedPrice: '61500',
    order: {
      id: 'child',
      quantity: '.05',
      filled: '.01',
      remaining: '.04',
      price: '61200',
      state: 'open'
    }
  }
  assert.ok(validExitPlan(p))
  assert.equal(validExitPlan({ ...p, order: { ...p.order, filled: 'bad' } }), false)
})

test('私有条件历史翻页与成交明细切换账户时丢弃旧请求', async (t) => {
  const { effectScope, ref } = await import('vue'),
    { useExitPages } = await import('../services/exitPages.js')
  const scope = effectScope(),
    path = ref('/positions/exits'),
    token = ref('A'),
    queries = []
  const request = (url) => new Promise((resolve) => queries.push({ url, resolve }))
  const pages = scope.run(() =>
    useExitPages(path, { request, token, validate: (r) => r.items.every((v) => typeof v === 'string') })
  )
  const settle = () => new Promise((resolve) => setImmediate(resolve))
  t.after(() => scope.stop())
  queries[0].resolve({ items: ['A1'], next: 'before-a' })
  await settle()
  pages.forward()
  pages.forward()
  assert.equal(queries.length, 2)
  assert.match(queries[1].url, /before=before-a/)
  token.value = 'B'
  assert.deepEqual(pages.items.value, [])
  assert.equal(pages.trail.value.length, 0)
  queries[2].resolve({ items: ['B1'], next: null })
  await settle()
  queries[1].resolve({ items: ['A2'], next: null })
  await settle()
  assert.deepEqual(pages.items.value, ['B1'])
  path.value = ''
  assert.deepEqual(pages.items.value, [])
})
test('止盈和止损独立选择限价有效方式，保护市价提交时清除限价选项', () => {
  const d=exitDraft(lot,null,'mark')
  Object.assign(d.takeProfit,{trigger:'61000',execution:'limit',price:'60950',timeInForce:'FOK'})
  Object.assign(d.stopLoss,{trigger:'59000',execution:'limit',price:'58950',timeInForce:'IOC'})
  let body=exitCommand(d,info,'BTC')
  assert.equal(body.takeProfit.timeInForce,'FOK')
  assert.equal(body.stopLoss.timeInForce,'IOC')
  d.takeProfit.execution='market'
  body=exitCommand(d,info,'BTC')
  assert.deepEqual(body.takeProfit,{trigger:'61000',execution:'market'})
  d.stopLoss.timeInForce='GTX'
  assert.throws(()=>exitCommand(d,info,'BTC'),/有效方式/)
})

test('部分平仓比例按实时可平数量向下取整到步长', () => {
  assert.equal(closeFraction('0.0503',25),'0.0125')
  assert.equal(closeFraction('0.0503',100),'0.0503')
  assert.equal(closeFraction('0.0001',75),'')
  assert.equal(closeFraction('0',100),'')
})

test('跟踪止损按独立策略更新，检查触发依据、回调率边界和多空激活方向', () => {
  const i = {...info,exitPlan:armed}, d = exitDraft(lot,armed,'contract','trailing')
  assert.equal(d.replace,null)
  for (const rate of ['0.09','0','1.001','20.01','-1','1e0']) {
    d.callbackRate=rate
    assert.throws(()=>exitCommand(d,i,'BTC'),/回调率/)
  }
  for (const rate of ['.1','1.25','20']) {
    d.callbackRate=rate
    const b=exitCommand(d,i,'BTC')
    assert.equal(b.strategy,'trailing')
    assert.equal(b.activationPrice,null)
    assert.ok(!('takeProfit' in b))
  }
  d.activationPrice='61000'
  assert.throws(()=>exitCommand(d,i,'BTC'),/高于/)
  d.activationPrice='61000.01'
  assert.equal(exitCommand(d,i,'BTC').activationPrice,'61000.01')
  assert.throws(()=>exitCommand(d,{...i,selected:{...lot,side:'short'}},'BTC'),/低于/)
  d.activationPrice='60999.999'
  assert.throws(()=>exitCommand(d,i,'BTC'),/0.01/)
  assert.throws(()=>exitCommand(d,{...i,trailingPlan:{id:'other',state:'expired'}},'BTC'),/重新打开/)
})
test('跟踪止损在图上从激活线切换到高低点和回调线，仅显示已验证的行情记录', () => {
  const t = {callbackRate:'1',referencePrice:'100',referenceMs:10,referenceSeq:'1',activationPrice:'102',
    activatedMs:null,activatedPrice:null,activatedSeq:null,extreme:null,stopPrice:null}
  const p = {...armed,strategy:'trailing',takeProfit:null,trailing:t}
  assert.ok(validExitPlan(p))
  assert.equal(exitStateText(p),'待激活')
  assert.deepEqual(trailingLevels(p).map(l=>l.price),['102'])
  const live = {...p,trailing:{...t,activatedMs:20,activatedPrice:'102',activatedSeq:'2',extreme:'105',stopPrice:'103.95'}}
  assert.ok(validExitPlan(live))
  assert.equal(exitStateText(live),'跟踪中')
  assert.deepEqual(trailingLevels(live).map(l=>l.price),['105','103.95'])
  assert.ok(!validExitPlan({...p,trailing:{...t,stopPrice:'90'}}))
  assert.ok(!validExitPlan({...live,workingType:'mark'}))
  const closed={...live,state:'cancelled'}
  assert.ok(validExitPlan(closed))
  assert.deepEqual(trailingLevels(closed),[])
  const copy=exitDraft(lot,live,'mark','trailing')
  assert.equal(copy.replace,live.id)
  assert.equal(copy.callbackRate,'1')
  assert.equal(copy.activationPrice,'102')
  assert.equal(exitDraft(lot,closed,'mark','trailing').expectedLatest,closed.id)
})

const authority = 'd44c5da1-180f-4c93-8549-5cbe754d8453'
const inherited = '75e43926-e87b-48e0-befb-49e7a4cfa93d'
const approved = {
  ...armed, id: authority, quantity: '0.05',
  coverage: {root:authority,parent:null,granted:'0.05',delegated:'0.02',cap:'0.03',sourceSize:null,moved:null,inheritedExtreme:null}
}

test('顾客只在服务端支持换手授权并选择继续保护时发送授权', () => {
  const d=exitDraft(lot,null,'mark')
  d.stopLoss.trigger='59999'
  assert.equal(d.followPosition,true)
  assert.equal(exitCommand(d,info,'BTC').followPosition,undefined)
  assert.equal(exitCommand(d,{...info,exitCoverage:true},'BTC').followPosition,true)
  d.followPosition=false
  assert.equal(exitCommand(d,{...info,exitCoverage:true},'BTC').followPosition,undefined)
  assert.equal(exitDraft(lot,armed,'contract').followPosition,false)
})

test('固定数量修改使用本仓剩余额度，跨端换手后旧确认失效', () => {
  const d=exitDraft(lot,approved,'contract')
  const state={...info,exitPlan:approved,exitCoverage:true}
  assert.deepEqual([d.quantity,d.expectedDelegated],['0.03','0.02'])
  assert.equal(exitCommand(d,state,'BTC').expectedDelegated,'0.02')
  const changed={...approved,coverage:{...approved.coverage,delegated:'0.025',cap:'0.025'}}
  assert.throws(()=>exitCommand(d,{...state,exitPlan:changed},'BTC'),/数量已变化/)
})

test('条件记录拒绝相加不符、错误来源、超量或固定策略携带跟踪价', () => {
  assert.ok(validExitPlan(approved))
  const child={...approved,id:inherited,quantity:'0.02',coverage:{
    ...approved.coverage,parent:authority,granted:'0.02',delegated:'0',cap:'0.02',sourceSize:'0.1',moved:'0.03'
  }}
  assert.ok(validExitPlan(child))
  for(const patch of [{cap:'0.03'},{moved:'0.01'},{sourceSize:'0.01'},{parent:inherited},{root:inherited},{inheritedExtreme:'62000'}]) {
    assert.equal(validExitPlan({...child,coverage:{...child.coverage,...patch}}),false)
  }
})

test('标记价止损复盘分别保留八位实际价格、触发线、毫秒时刻及换周期锚点', async () => {
  const {exitChartSamples, validExitChartPoint} = await import('../utils/positionExits.js')
  const {referenceForFrame} = await import('../utils/orderTicket.js')
  const {bucketStart} = await import('../utils/chart.js')
  const at=Date.UTC(2024,1,29,23,59,59,851)
  const p={...armed,workingType:'mark',state:'triggered',leg:'stopLoss',takeProfit:null,
    stopLoss:{trigger:'60000',execution:'market',price:null},observedMs:at,observedSeq:null,
    observedPrice:'59998.12345678',createdMs:at-65000}
  const samples=exitChartSamples(p)
  assert.deepEqual(samples.map(s=>s.point.price),['59998.12345678','60000'])
  const q=samples[0].point
  assert.ok(validExitChartPoint(q,'BTCUSDT'))
  for(const frame of ['1s','3m','1d','1w','1M']) assert.equal(referenceForFrame(q,'venue-mark',frame).openTime,bucketStart(at,frame))
  assert.equal(referenceForFrame(q,'venue-perp','1m'),null)
  assert.equal(q.windowStart,p.createdMs)
  assert.equal(exitChartSamples({...p,observedSeq:'1'}).length,0)
  assert.equal(exitChartSamples({...p,state:'armed'}).length,0)
})

test('未成交的合约条件仍可复盘真实触发成交，顺序号缺失不显示行情', async () => {
  const {exitChartSamples} = await import('../utils/positionExits.js')
  const at=Date.UTC(2026,10,22,1,14,36,980)
  const p={...armed,state:'expired',leg:'takeProfit',observedPrice:'61600.01',observedSeq:'901',observedMs:at,createdMs:at+10}
  const rows=exitChartSamples(p)
  assert.deepEqual(rows.map(s=>[s.point.source,s.point.sampleSeq,s.point.price]),[
    ['venue-perp','901','61600.01'],['venue-perp','901','61500']])
  assert.equal(rows[0].point.windowStart,null)
  assert.equal(exitChartSamples({...p,observedSeq:null}).length,0)
})

test('接续的跟踪单按原行情展示设单和激活，实际回调触发前不会生成触发历史', async () => {
  const {exitChartSamples}=await import('../utils/positionExits.js')
  const reference=Date.UTC(2026,10,21),activation=reference+1600
  const t={callbackRate:'5',referencePrice:'60000',referenceMs:reference,referenceSeq:null,activationPrice:'61000',
    activatedMs:activation,activatedPrice:'61001.345',activatedSeq:null,extreme:'62000',stopPrice:'58900'}
  const p={...armed,strategy:'trailing',workingType:'mark',takeProfit:null,trailing:t}
  assert.deepEqual(exitChartSamples(p).map(s=>[s.key,s.point.eventTime]),[['activation',activation],['reference',reference]])
  const fired={...p,state:'triggered',leg:'trailingStop',observedPrice:'58850',observedMs:activation+17000,observedSeq:null}
  assert.deepEqual(exitChartSamples(fired).map(s=>s.point.price),['58850','58900','61001.345','60000'])
})
