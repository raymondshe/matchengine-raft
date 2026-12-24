import test from 'node:test'
import assert from 'node:assert/strict'
import {callThreshold,validCallSettings,validMarginCall,mailLabel} from '../utils/marginCalls.js'
import {marginRiskLines} from '../utils/isolatedRisk.js'
import {accountUpdate,accountSnapshot} from '../utils/accountUpdates.js'
import {validAlertReference} from '../utils/priceAlerts.js'
import {referenceForFrame} from '../utils/orderTicket.js'
import {conditionWindow, customEventWindow} from '../utils/spotConditions.js'
import {bucketStart} from '../utils/chart.js'
import {receiptFromRoute} from '../utils/support.js'

const id='6303f27f-b050-4bef-ac0d-8793135412ef'
const defaults={revision:'0',minPercent:111,maxPercent:200,thresholdPercent:122,repeatHours:24,changedMs:null,nextChangeMs:null}
test('提醒比例输入精确到百分之一，修改后锁定一小时',()=>{
  for(const [value,n] of [['1.11',111],['1.30',130],[' 2 ',200],['1.10',null],['2.01',null],['1.221',null],['1e0',null],['',null]]) assert.equal(callThreshold(value),n)
  assert.ok(validCallSettings(defaults))
  const changed={...defaults,revision:'1',thresholdPercent:135,repeatHours:12,changedMs:100,nextChangeMs:3600100}
  assert.ok(validCallSettings(changed))
  for(const other of [{nextChangeMs:100},{repeatHours:3},{revision:'0'},{thresholdPercent:110}])assert.equal(validCallSettings({...changed,...other}),false)
})
test('风险通知严格绑定账户、币对、采样时间和邮件状态',()=>{
  const event={id,owner:'a',symbol:'ETH',seq:'3',cycle:'1',ruleRevision:'0',severity:'call',thresholdPercent:122,repeatHours:24,
    markPrice:'1200',ratio:'1.19',assetValue:'1200',debtValue:'1000.001',markTime:101,createdMs:111,outcome:null,closedMs:null,read:false,mail:{state:'sent',transport:'local-mailbox'}}
  assert.ok(validMarginCall(event,'a','ETH'))
  for(const bad of [{owner:'b'},{symbol:'SOL'},{markTime:112},{markPrice:'NaN'},{ratio:'1.23'},{outcome:'repaid'}, {mail:{state:'sent',transport:'unknown'}}])
    assert.equal(validMarginCall({...event,...bad},'a','ETH'),false)
  assert.equal(mailLabel(event.mail),'已投递本地测试信箱')
  assert.deepEqual(receiptFromRoute({receiptType:'margin_call',reference:id}),{type:'margin_call',id})
})
test('自定风险线与补仓和强平同时按各自价格绘制',()=>{
  const boundary=price=>({direction:'down',price})
  const a={symbol:'ETH',wallet:'margin:ETH',status:'warning',markPrice:'1400',risk:{callPercent:122,targetPercent:150,liquidationPercent:110,call:boundary('1220'),liquidation:boundary('1100')},
    callSettings:{...defaults,thresholdPercent:155},noticeBoundary:boundary('1550')}
  assert.deepEqual(marginRiskLines(a,'ETH',true).map(r=>r.price),['1220','1100','1550','1400'])
  assert.deepEqual(marginRiskLines(a,'ETH',false),[])
  assert.equal(marginRiskLines({...a,callSettings:defaults},'ETH',true).length,3)
})
test('私有风险推送支持丢包后合并和迟到的账户快照',()=>{
  const cursor={orders:'0',fills:'0',movements:'0',risk:'0'}
  const start={user:{id:'a'},marginCallUnread:false,accountStream:{owner:'a',cursor,executions:[],latestOrder:null}}
  const msg={event:'update',owner:'a',from:cursor,cursor:{...cursor,risk:'3'},marginCallUnread:true}
  const next=accountUpdate(start,msg)
  assert.equal(next.marginCallUnread,true)
  assert.equal(accountUpdate(next,msg),next)
  assert.equal(accountSnapshot(next,{...start},start).marginCallUnread,true)
  assert.throws(()=>accountUpdate(start,{...msg,owner:'b'}))
  assert.throws(()=>accountUpdate(start,{...msg,marginCallUnread:'true'}))
})

test('跨周期复盘锁定通知原始采样及本站标记价',()=>{
  const time=Date.UTC(2026,10,23,12,31,47,400)
  const ref={eventKind:'margin-call',eventTime:time,label:'触线标记价',source:'venue-mark',symbol:'ETHUSDT',interval:'1m',openTime:bucketStart(time,'1m'),price:'1450'}
  assert.ok(validAlertReference(ref,ref.symbol))
  const latest = time + 32_000
  const quarterHour = conditionWindow(ref, 'quarterHour', latest)
  assert.equal(quarterHour.label, '预警采样前后 15 分钟')
  assert.equal(quarterHour.end, latest)
  const custom = customEventWindow(ref, '20', '1', 'minute', 'Asia/Shanghai', latest)
  assert.equal(custom.start, Math.floor(time / 1000) * 1000 - 20 * 60_000)
  assert.equal(custom.end, latest)
  assert.equal(custom.label, '事件前 20 分钟 · 后 1 分钟')
  for(const other of [{source:'mark'},{symbol:'DOTUSDT'},{eventTime:time+60000},{openTime:ref.openTime-60000}])
    assert.equal(validAlertReference({...ref,...other},other.symbol||ref.symbol),false)
  const four=referenceForFrame(ref,'venue-mark','4h')
  assert.equal(four.openTime,bucketStart(time,'4h'));assert.equal(four.price,'1450')
  assert.equal(referenceForFrame(ref,'mark','4h'),null)
})
