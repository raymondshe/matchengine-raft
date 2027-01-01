import test from 'node:test'
import assert from 'node:assert/strict'
import {
  readWindows,
  visibleWindow,
  windowKey,
  windowView,
  fetchFixedWindow,
  fetchWindowPages,
  fetchPointContext
} from '../utils/chartWindows.js'
import { DAY, MAX_WINDOW_BARS, adjacentRange, barWindow, calendarRange, chartDate, dailySessionRange, fixedRange, initialQuery, rangeSlotCount } from '../utils/chart.js'
const leap = Date.UTC(2024, 1, 1),
  end = Date.UTC(2024, 2, 1)
test('每日时段按日平移、跨闰月，结束边界只计入下一时段',()=>{
  const now=Date.UTC(2024,2,5),z='UTC'
  const r=fixedRange(dailySessionRange('2024-02-29','22:30','02:15',z,now),'1m')
  assert.equal(r.start,Date.UTC(2024,1,29,22,30))
  assert.equal(r.end,Date.UTC(2024,2,1,2,15)-1)
  assert.equal(rangeSlotCount(r.start,r.end,'1m'),225)
  const next=adjacentRange(r,1,z,now)
  assert.equal(next.start,r.start+DAY);assert.equal(next.end,r.end+DAY)
  assert.equal(next.frame,'1m');assert.deepEqual(adjacentRange(next,-1,z,now),r)
  const localized=adjacentRange(r,1,'Asia/Shanghai',now)
  assert.equal(localized.start,next.start)
  assert.match(localized.label,/06:30:00.*10:14:59/)
})
test('未走完的当日时段保留完整长度和自动周期，再向前可看完整前一天',()=>{
  const now=Date.UTC(2024,1,29,0,1,13)
  const r=dailySessionRange('2024-02-29','08:00:00','12:00:00','Asia/Shanghai',now)
  assert.equal(r.end,now);assert.equal(r.step.span,4*3600000)
  const prev=adjacentRange(r,-1,'Asia/Shanghai',now)
  assert.equal(prev.frame,r.frame);assert.equal(prev.end-prev.start+1,r.step.span)
  assert.deepEqual(adjacentRange(prev,1,'Asia/Shanghai',now),r)
  assert.equal(adjacentRange(r,1,'Asia/Shanghai',now),null)
  assert.equal(adjacentRange(r,1,'Asia/Shanghai',Infinity).start,r.start+DAY)
})
test('日内时段支持精确到秒与整日，并遵守行情源、时间下界和未来限制',()=>{
  const now=Date.UTC(2024,2,1),z='UTC'
  const first=dailySessionRange('2009-01-01','23:59:59','00:00:00',z,now)
  assert.equal(first.step.span,1000);assert.equal(first.frame,'1s')
  assert.equal(adjacentRange(first,-1,z,now),null)
  assert.notEqual(dailySessionRange('2024-02-29','00:00:00','00:00:01',z,now,false).frame,'1s')
  const full=dailySessionRange('2024-02-28','07:00','07:00:00',z,now)
  assert.equal(full.end+1-full.start,DAY)
  assert.throws(()=>fixedRange(full,'1s'),/最多/)
  for(const [day,a,b] of [['2024-02-30','01:00','02:00'],['2024-02-29','25:00','02:00'],['2024-03-01','00:01','01:00'],['2008-12-31','23:59','00:01']])
    assert.throws(()=>dailySessionRange(day,a,b,z,now))
})
test('按周期数回看能固定左右锚点，只读取真实范围，相邻窗口可无重叠往返',()=>{
  const t=Date.UTC(2024,1,29,9,58,12), h=3600000, open=Date.UTC(2024,1,29,9)
  for(const [position,before] of [[0,0],[24,1],[50,3],[76,4],[100,5]]){
    const v=barWindow(t,'1h','6',position,'Asia/Shanghai',end+DAY)
    assert.deepEqual([v.start,v.end,v.frame],[open-before*h,open+(6-before)*h-1,'1h'])
    assert.equal(rangeSlotCount(v.start,v.end,v.frame),6)
    const next=adjacentRange(v,1,'Asia/Shanghai',end+DAY)
    assert.equal(next.start,v.end+1)
    assert.deepEqual(adjacentRange(next,-1,'Asia/Shanghai',end+DAY),v)
  }
  const sparse=barWindow(t,'1h','60',0,'UTC',t)
  assert.equal(sparse.end,t)
  assert.equal(adjacentRange(sparse,1,'UTC',t),null)
  const floor=Date.UTC(2009,0,1)-8*h
  assert.equal(barWindow(floor,'1d','50',100,'Asia/Shanghai',t).start,floor)
  for(const bad of [0,'-1','2.5','1e2',8193,'',true]) assert.throws(()=>barWindow(t,'1h',bad,0,'UTC',t))
  for(const position of [NaN,-1,101,4.5,'25']) assert.throws(()=>barWindow(t,'1h','60',position,'UTC',t))
  for(const time of [NaN,t+1]) assert.throws(()=>barWindow(time,'1h','1',100,'UTC',t))
})
test('周线从 UTC 周一分界，月线保留闰月和原锚点，切换显示时区仍按真实周期翻页',()=>{
  const t=Date.UTC(2024,0,31,21), now=Date.UTC(2025,0,1)
  const jan=barWindow(t,'1M',1,100,'Asia/Shanghai',now)
  const feb=adjacentRange(jan,1,'UTC',now),march=adjacentRange(feb,1,'UTC',now)
  assert.equal(feb.start,Date.UTC(2024,1,1));assert.equal(feb.end,Date.UTC(2024,2,1)-1)
  assert.equal(march.step.time,Date.UTC(2024,2,31,21))
  assert.equal(adjacentRange(feb,-1,'UTC',now).step.time,t)
  const pair=barWindow(Date.UTC(2024,0,7,22),'1w',2,0,'Asia/Shanghai',now)
  assert.equal(pair.start,Date.UTC(2024,0,1))
  assert.equal(pair.end,Date.UTC(2024,0,15)-1)
  const single=barWindow(t,'1s',1,50,'UTC',now)
  assert.equal(single.end-single.start,999)
})
test('固定周期按交易所边界覆盖闰月、跨周和区间两端的不完整蜡烛', () => {
  const feb = fixedRange(calendarRange('2024-02-29','month','UTC',end+32*DAY),'1h')
  assert.equal(rangeSlotCount(feb.start,feb.end,feb.frame),696)
  assert.equal(initialQuery(feb,'1h',end).startTime,leap-120*3600000)
  const march = adjacentRange(feb,1,'UTC',end+32*DAY)
  assert.equal(march.frame,'1h')
  assert.equal(march.start,end)
  assert.equal(rangeSlotCount(march.start,march.end,march.frame),744)
  assert.equal(rangeSlotCount(end-1,end,'1M'),2)
  const week = Date.UTC(2024,2,4)
  assert.equal(rangeSlotCount(week-1,week,'1w'),2)
  assert.equal(rangeSlotCount(week,week+7*DAY-1,'1w'),1)
  assert.equal(rangeSlotCount(feb.start-8*3600000,feb.end-8*3600000,'1d'),30)
  assert.equal(initialQuery({...feb,frame:'1M'},'1M',end).startTime,Date.UTC(2014,1,1))
})
test('固定周期会提示范围上限，逐月翻页遵守当月长度和真实截止', () => {
  const feb = calendarRange('2024-02-01','month','UTC',end)
  const fixed = fixedRange({...feb,start:Date.UTC(2023,1,1),end:Date.UTC(2023,2,1)-1,
    step:{unit:'month',day:'2023-02-01'}},'5m')
  assert.equal(rangeSlotCount(fixed.start,fixed.end,fixed.frame),8064)
  assert.equal(adjacentRange(fixed,1,'UTC',end),null)
  const partial = adjacentRange(fixed,1,'UTC',Date.UTC(2023,2,1,6))
  assert.equal(partial.frame,'5m')
  assert.equal(partial.end,Date.UTC(2023,2,1,6))
  assert.throws(()=>fixedRange(feb,'1m'),/8192/)
  assert.equal(fixedRange({start:leap,end:leap+MAX_WINDOW_BARS*1000-1},'1s').frame,'1s')
  assert.throws(()=>fixedRange({start:leap,end:leap+MAX_WINDOW_BARS*1000},'1s'),/8192/)
  assert.throws(()=>fixedRange(feb,'bad'),/无效/)
})
test('固定周期读完整个区间，跨越空页，保留最后成交的时刻，取消后停止翻页', async () => {
  const params={startTime:leap,endTime:leap+649999}
  const calls=[]
  async function read(p, limit) {
    calls.push([p.startTime-leap, p.endTime-leap, limit])
    const rows=calls.length===2?[]:[[p.startTime]]
    return {rows,asOf:rows.at(-1)?.[0],status:'归档'}
  }
  const result=await fetchFixedWindow(params,'1s',read,()=>true)
  assert.deepEqual(calls,[[0,319999,320],[320000,639999,320],[640000,649999,10]])
  assert.deepEqual(result.rows,[[leap],[leap+640000]])
  assert.equal(result.asOf,leap+640000)
  calls.length=0
  assert.equal(await fetchFixedWindow(params,'1s',read,()=>calls.length<1),null)
  assert.equal(calls.length,1)
  await assert.rejects(fetchFixedWindow(params,'1s',async()=>({rows:[[leap+320000]]}),()=>true),/超出/)
})
test('date positioning reads the actual bars on both sides across page boundaries and gaps', async () => {
  const rows = Array.from({ length: 1600 }, (_, i) => [leap + i * 120000, 1, 1, 1, 1, 1])
  const open = rows[900][0], now = rows.at(-1)[0] + 120
  const requests = []
  async function read(p, limit) {
    requests.push([p, limit])
    const page = p.endTime != null ? rows.filter(r => r[0] <= p.endTime).slice(-limit)
      : rows.filter(r => r[0] >= p.startTime).slice(0, limit)
    return { rows: page, asOf: page.at(-1)?.[0] + 59999, asOfPrecision: 'ms', status: 'history' }
  }
  const view = { time: open + 12000, barCapacity: 800, pointPercent: 25 }
  const page = await fetchPointContext(view, '1m', now, read, () => true)
  assert.deepEqual(page.rows, rows.slice(580, 1503))
  assert.equal(page.status, 'history')
  assert.equal(page.asOf, rows[1502][0] + 59999)
  assert.equal(page.asOfPrecision, 'ms')
  assert.equal(requests.length, 4)
  assert.ok(requests.every(([, limit]) => limit <= 320))
  const gap = await fetchPointContext({ ...view, time: open + 60000 }, '1m', now, read, () => true)
  assert.deepEqual(gap.rows, [])
})
test('month positioning follows real opens and stops on the live candle or an obsolete request', async () => {
  const january = Date.UTC(2024, 0, 1)
  const rows = [january, leap, end].map(t => [t, 1, 1, 1, 1, 1])
  const view = { time: end - 1, pointPercent: 0, barCapacity: 75 }
  const cursors = []
  async function read(p) {
    cursors.push(p)
    return { rows: rows.filter(r => p.endTime != null ? r[0] <= p.endTime : r[0] >= p.startTime) }
  }
  assert.deepEqual((await fetchPointContext(view, '1M', end + 1, read, () => true)).rows, rows)
  assert.deepEqual(cursors, [{ endTime: leap }, { startTime: end }])
  cursors.length = 0
  assert.deepEqual((await fetchPointContext(view, '1M', end - 1, read, () => true)).rows, rows.slice(0, 2))
  assert.deepEqual(cursors, [{ endTime: leap }])
  let current = true
  assert.equal(await fetchPointContext(view, '1M', end + 1, async p => {
    current = false
    return read(p)
  }, () => current), null)
  await assert.rejects(fetchPointContext(view, '1M', end + 1, async () => ({ rows: [rows[0], rows[2]] }), () => true), /边界/)
})
test('visible month spans leap day and restores original frame, clock and millisecond end', () => {
  const w = visibleWindow({ from: leap, to: leap, count: 1 }, '1M', 'Asia/Shanghai', end + DAY)
  assert.deepEqual(w, { start: leap, end: end - 1, frame: '1M', zone: 'Asia/Shanghai' })
  const v = windowView(w)
  assert.equal(v.step.span, 29 * DAY)
  assert.equal(v.frame, '1M')
  assert.equal(v.label.includes('03-01 07:59:59'), true)
  const minute = end + 60000
  const live = visibleWindow({ from: end, to: minute, count: 2 }, '1m', 'UTC', minute + 123)
  const later = visibleWindow({ from: end, to: minute, count: 2 }, '1m', 'UTC', minute + 345)
  assert.equal(live.end, minute + 123)
  assert.equal(windowKey(live), windowKey(later))
  assert.deepEqual(readWindows([{}, later, live, { ...w, sensitive: 'extra' }, null], end + DAY), [
    later,
    w
  ])
  assert.equal(chartDate(windowView(later).end, 'UTC', 'HH:mm:ss.SSS'), '00:01:00.345')
  assert.equal(visibleWindow({ from: end + 1, to: end + 1, count: 1 }, '1m', 'UTC', end), null)
  assert.equal(
    visibleWindow({ from: end + 60000, to: end + 120000, count: 2 }, '15m', 'UTC', end + DAY).start,
    end + 60000
  )
})
test('saved wide windows retrieve the rightmost page and ignore a late response', async () => {
  const base = Date.UTC(2024, 0, 1)
  const rows = Array.from({ length: 320 }, (_, i) => [base + i * 1000])
  const params = { startTime: base, endTime: base + 680999 }
  const calls = []
  const more = async (p) => {
    calls.push(p.startTime)
    const chunk = rows.map((r) => [r[0] + p.startTime - base]).filter((r) => r[0] <= params.endTime)
    return { rows: chunk, asOf: chunk.at(-1)?.[0], asOfPrecision:'ms' }
  }
  const all = await fetchWindowPages({ rows }, params, '1s', more, () => true)
  assert.deepEqual(calls, [base + 320000, base + 640000])
  assert.equal(all.rows.length, 681)
  assert.equal(all.rows.at(-1)[0], base + 680000)
  assert.equal(all.asOf,base+680000)
  assert.equal(await fetchWindowPages({ rows }, params, '1s', more, () => false), null)
  await assert.rejects(
    fetchWindowPages(
      { rows },
      params,
      '1s',
      async () => ({ rows }),
      () => true
    )
  )
})

test('reopening a viewport retains candle density, first candle position and the custom anchor', () => {
  const box = { from: leap, to: leap + 60000, count: 2, barCapacity: 61, firstFraction: 0.43 }
  const w = { ...visibleWindow(box, '1m', 'UTC', end), anchorPercent: 75 }
  const [saved] = readWindows([w], end)
  assert.equal(saved.anchorPercent, 75)
  const restored = windowView(saved)
  assert.equal(restored.barCapacity, 61)
  assert.equal(restored.firstFraction, 0.43)
  const forward=adjacentRange({...restored,frame:'1s'},1,'UTC',end,false)
  assert.equal(forward.frame,'1m')
  assert.equal(forward.start,restored.end+1)
  assert.equal(forward.firstFraction,undefined)
  const [bad] = readWindows([{ ...w, firstFraction: 22, anchorPercent: -3 }], end)
  assert.equal(bad.barCapacity, undefined)
  assert.equal(bad.anchorPercent, undefined)
})
