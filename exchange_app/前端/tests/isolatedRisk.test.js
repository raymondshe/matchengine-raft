import assert from 'node:assert/strict'
import test from 'node:test'
import { boundaryText,marginRiskLines,matchesPolicy,riskLifetime,validPolicy,validRisk,validTopUp } from '../utils/isolatedRisk.js'
import { receiptFromRoute } from '../utils/support.js'

const id='d49d643f-8ffc-4bdf-b1d0-cfbd3a28cbb6'
const policy={enabled:true,revision:'9007199254740994',source:'spot',ruleRevision:'1',callPercent:122,targetPercent:150}
const account={symbol:'BTC',wallet:'margin:BTC',status:'warning',fresh:true,markPrice:'60000',markTime:19000,
  risk:{asOfMs:20000,callPercent:122,liquidationPercent:110,targetPercent:150,call:{direction:'down',price:'59800.00000001'},liquidation:{direction:'down',price:'55000'}}}
const row={id,seq:'1',owner:'customer',wallet:'margin:BTC',symbol:'BTC',status:'applied',policyRevision:'1',
  quotePaid:'199.99',basePaid:'.001',spotQuoteBefore:'199.99',spotBaseBefore:'0.1',beforeRatio:'1.22',afterRatio:'1.50',markPrice:'60000',markTime:19000,createdMs:20000}

test('确认回执绑定当前持有人、交易对、开关、规则及完整整数版本',()=>{
  const body={enabled:true,expectedRevision:'9007199254740993'}
  const r={owner:'u',symbol:'BTC',wallet:'margin:BTC',topUpPolicy:policy}
  assert(matchesPolicy(r,'u','BTC',body))
  for(const other of [{...r,wallet:'margin:SOL'},{...r,owner:'v'},{...r,topUpPolicy:{...policy,revision:body.expectedRevision}},{...r,topUpPolicy:{...policy,enabled:false}}])assert(!matchesPolicy(other,'u','BTC',body))
  assert(!validPolicy({...policy,revision:'0'}))
  assert(validPolicy({...policy,enabled:false,revision:'0'}))
  assert(!validPolicy({...policy,source:'funding'}))
})
test('仅为本人当前逐仓的新鲜标记产生风险线，保留实际价格精度',()=>{
  assert(validRisk(account,'BTC'))
  assert.deepEqual(marginRiskLines(account,'BTC',true).map(r=>r.price),['59800.00000001','55000','60000'])
  assert.deepEqual(marginRiskLines(account,'SOL',true),[])
  assert.deepEqual(marginRiskLines(account,'BTC',false),[])
  assert.deepEqual(marginRiskLines({...account,status:'clear'},'BTC',true),[])
  const flat={...account,risk:{...account.risk,call:{direction:'always',price:null},liquidation:{direction:'none',price:null}}}
  assert.deepEqual(marginRiskLines(flat,'BTC',true).map(l=>l.kind),['mark'])
  assert.equal(boundaryText({direction:'up',price:'999.00000001'}),'≥ 999.00000001 USDT')
  assert.equal(boundaryText(flat.risk.call),'所有有效标记价均触线')
})
test('行情剩余有效时间采用服务器采样年龄',()=>{
  assert.equal(riskLifetime(account),89000)
  assert.equal(riskLifetime({...account,fresh:false}),0)
  assert.equal(riskLifetime({...account,risk:{...account.risk,asOfMs:109001}}),0)
  assert.equal(riskLifetime({...account,markTime:22000}),0)
})
test('自动补仓记录核对资产、方向、可用余额、执行状态及标记采样',()=>{
  const applied={...row,basePaid:'0.001'}
  assert(validTopUp(applied,'customer','BTC'))
  for(const invalid of [{...applied,wallet:'margin:BNB'},{...applied,quotePaid:'200'},{...applied,afterRatio:'1.49'},
    {...applied,createdMs:109001},{...applied,status:'insufficient'},{...applied,seq:1}])assert(!validTopUp(invalid,'customer','BTC'))
  const rejected={...applied,basePaid:'0',quotePaid:'0',afterRatio:'1.22',status:'insufficient'}
  assert(validTopUp(rejected,'customer','BTC'))
  assert(!validTopUp(rejected,'other','BTC'))
  assert.deepEqual(receiptFromRoute({receiptType:'margin_topup',reference:id}),{type:'margin_topup',id})
})
