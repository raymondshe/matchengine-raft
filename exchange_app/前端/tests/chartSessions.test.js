import test from 'node:test'
import assert from 'node:assert/strict'
import {sessionPreset,sessionKey,saveSession,readSessions,sessionClockLabel,sessionRuleLabel} from '../utils/chartSessions.js'
import {dailySessionRange,fixedRange,rangeSlotCount,adjacentRange} from '../utils/chart.js'

test('常用时段规范化秒数，保留时区和固定或自动周期',()=>{
  const p=sessionPreset('22:30','02:15:00','UTC','1m')
  assert.deepEqual(p,{from:'22:30:00',to:'02:15:00',zone:'UTC',frame:'1m'})
  assert.equal(sessionClockLabel(p),'22:30 至 次日 02:15')
  assert.equal(sessionRuleLabel(p),'UTC · 固定 1分')
  const all=sessionPreset('08:00','08:00:00','Asia/Shanghai',null)
  assert.equal(sessionClockLabel(all),'08:00 至 次日 08:00')
  assert.match(sessionRuleLabel(all),/北京时间.*自动/)
  assert.equal(sessionClockLabel(sessionPreset('07:00:01','07:01:02','UTC','1s')),'07:00:01 至 07:01:02')
  assert.notEqual(sessionKey(p),sessionKey({...p,frame:null}))
})
test('收藏跨交易对复用，只保留时段设置，淘汰损坏或重复记录',()=>{
  const p=sessionPreset('20:00','21:30','UTC',null)
  const raw=[{...p,owner:'private',day:'2024-02-29',symbol:'ETH'},null,{...p,to:'28:00'},{...p,frame:'3d-bad'},p]
  assert.deepEqual(readSessions(raw),[p])
  for(const input of [['8:0','09:00','UTC',null],['08:00','09:00','EST','1m'],['08:00','09:00','UTC',{}]])
    assert.equal(sessionPreset(...input),null)
  assert.deepEqual(readSessions('old data'),[])
})
test('同一收藏可在额度已满时更新，移除后可收藏新时段',()=>{
  let rows=[]
  for(let i=0;i<8;i++)rows=saveSession(rows,sessionPreset('0'+i+':00','12:00','UTC','5m'))
  const first=rows[7],extra=sessionPreset('18:01','19:00','UTC','5m')
  assert.equal(saveSession(rows,first).length,8)
  assert.equal(sessionKey(saveSession(rows,first)[0]),sessionKey(first))
  assert.throws(()=>saveSession(rows,extra),/8 个/)
  assert.deepEqual(saveSession(rows.slice(0,-1),extra)[0],extra)
})
test('换日期再应用收藏，交易所归档按新日期和原时区复盘',()=>{
  const [p]=readSessions(saveSession([],sessionPreset('22:30','02:15','UTC','1m')))
  const now=Date.UTC(2024,2,10)
  for(const day of ['2024-02-29','2024-03-03']){
    const v=fixedRange(dailySessionRange(day,p.from,p.to,p.zone,now,false),p.frame)
    assert.equal(new Date(v.start).toISOString().slice(0,16),day+'T22:30')
    assert.equal(rangeSlotCount(v.start,v.end,p.frame),225)
    assert.equal(adjacentRange(v,1,p.zone,now).start-v.start,86400000)
  }
})
