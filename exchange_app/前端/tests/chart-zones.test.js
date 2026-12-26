import test from 'node:test'
import assert from 'node:assert/strict'
import moment from 'moment-timezone'
import { chartZones, zoneName, searchChartZones, chartDate, chartClockLabel, chartZoneParam, chartZoneFromParam,
  clockInstants, dateInput, clockFold, repeatedClock, zoneOffsetLabel } from '../utils/chartTime.js'
import { calendarRange, presetRange, adjacentRange, fixedRange, customRange, dailySessionRange,
  sessionEndChoices, rangeCoverageLabel, bucketStart } from '../utils/chart.js'
import { windowView, readWindows, visibleWindow, windowKey } from '../utils/chartWindows.js'
import { sessionPreset, readSessions, saveSession } from '../utils/chartSessions.js'
import { priceOriginLabel, validOrigin } from '../utils/orderTicket.js'

const ny = 'America/New_York', fall = '2024-11-03', spring = '2024-03-10'
const first = Date.parse(fall+'T05:30:00Z'), second = Date.parse(fall+'T06:30:00Z')
const now = Date.UTC(2025, 0, 1), minute = 60_000

test('所有地区都有中文名称，支持国家、城市、IANA 旧名和指定时刻的精确偏移检索', () => {
  const ids = new Set(moment.tz.countries().flatMap(c => moment.tz.zonesForCountry(c)))
  ids.add('UTC')
  assert.deepEqual(new Set(chartZones), ids)
  assert.equal(chartZones.length, ids.size)
  for (const z of chartZones) {
    assert.equal(chartZoneFromParam(chartZoneParam(z)), z)
    if (z !== 'UTC') assert.match(zoneName(z), /\p{Script=Han}/u, z)
    assert.ok(searchChartZones(z, first).includes(z), z)
  }
  for (const q of ['北京','上海','中国']) assert.ok(searchChartZones(q, first).includes('Asia/Shanghai'))
  for (const q of ['纽约','美国','new york','US/Eastern','UTC−04:00','GMT-4','-0400'])
    assert.ok(searchChartZones(q, first).includes(ny), q)
  assert.ok(!searchChartZones('UTC-4', second).includes(ny))
  assert.ok(searchChartZones('UTC-05:00', second).includes(ny))
  assert.ok(searchChartZones('+0545', first).includes('Asia/Kathmandu'))
  assert.ok(searchChartZones('ＵＴＣ＋０５：４５', first).includes('Asia/Kathmandu'))
  assert.ok(searchChartZones('GMT', first).includes('UTC'))
  assert.deepEqual(searchChartZones('UTC+14:99', first), [])
  assert.ok(searchChartZones('豪勋爵岛', first).includes('Australia/Lord_Howe'))
  assert.equal(zoneOffsetLabel(first, 'Nonexistent/Zone'), '—')
})

test('回拨两次相同的时分秒在轴、读数、收藏窗口和不可变订单来源中始终保留各自的 UTC 时刻', () => {
  assert.deepEqual(clockInstants(fall, ny, '01:30'), [first, second])
  const keys = []
  for (const [time, fold, offset, compact, close] of [[first,'earlier','UTC-4','①','68484.83'],[second,'later','UTC-5','②','68479.99']]) {
    assert.equal(dateInput(fall, ny, '01:30', fold), time)
    assert.equal(chartClockLabel(time+832, ny, 'HH:mm:ss.SSS'), '01:30:00.832 '+offset)
    assert.equal(chartClockLabel(time, ny, 'HH:mm', true), '01:30'+compact)
    assert.equal(chartClockLabel(time, ny, 'YYYY-MM-DD', true), fall)
    assert.equal(clockFold(time, ny), fold)
    assert.equal(bucketStart(time, '1m'), time)
    assert.equal(bucketStart(time, '1d'), Date.UTC(2024,10,3))
    const w = visibleWindow({from:time,to:time,count:1}, '1m', ny, now)
    const [saved] = readWindows([JSON.parse(JSON.stringify(w))], now)
    assert.equal(windowView(saved).start, time)
    assert.ok(windowView(saved).label.includes(offset))
    keys.push(windowKey(w))
    const origin = {source:'spot',symbol:'BTCUSDT',interval:'1m',field:'close',price:close,openTime:time}
    assert.ok(validOrigin(origin, 'BTC'))
    assert.ok(priceOriginLabel(origin, ny).includes('01:30:00 '+offset+' 纽约'))
    assert.ok(priceOriginLabel({...origin,field:'drawing',drawing:{tool:'segment',atMs:time,point:0}},ny).includes(offset))
    assert.ok(priceOriginLabel({...origin,execution:{atMs:time+832,precision:'ms',seq:1}},ny).includes('00.832 '+offset))
  }
  assert.notEqual(keys[0], keys[1])
  assert.equal(chartClockLabel(first, 'UTC'), fall+' 05:30')
})

test('日历按当地日界，固定分钟周期在跳时、回拨、半小时和午夜跳变日连续覆盖', () => {
  for (const [day,z,hours,slots] of [[spring,ny,'23小时','1,380'],[fall,ny,'25小时','1,500'],
    ['2024-10-06','Australia/Lord_Howe','23小时 30分','1,410'],
    ['2024-04-07','Australia/Lord_Howe','24小时 30分','1,470'],
    ['2018-11-04','America/Sao_Paulo','23小时','1,380'],['2024-02-29','Asia/Kathmandu','24小时','1,440']]) {
    const v = fixedRange(calendarRange(day,'day',z,now), '1m')
    assert.equal(v.label, day)
    assert.equal(rangeCoverageLabel(v, v.frame), '实际时长 '+hours+' · 覆盖 '+slots+' 个1分周期')
    assert.equal(adjacentRange(v, 1, z, now).start, v.end+1)
    assert.equal(adjacentRange(v, -1, z, now).end+1, v.start)
  }
  assert.deepEqual(clockInstants(spring, ny, '02:30'), [])
  assert.deepEqual(clockInstants('2024-10-06','Australia/Lord_Howe','02:15'), [])
  const half = clockInstants('2024-04-07','Australia/Lord_Howe','01:45')
  assert.equal(half[1] - half[0], 30*minute)
  assert.deepEqual(half.map(t => chartClockLabel(t,'Australia/Lord_Howe','HH:mm')), ['01:45 UTC+11','01:45 UTC+10:30'])
})

test('删除整日的地区按日与多日窗口可逆翻页，包含缺失日期的自定义窗口保留原名义边界', () => {
  for (const z of ['Pacific/Apia','Pacific/Fakaofo']) {
    const before=calendarRange('2011-12-29','day',z,now)
    assert.throws(()=>calendarRange('2011-12-30','day',z,now),/跳过了 2011-12-30/)
    assert.throws(()=>customRange({fromDay:'2011-12-30',toDay:'2011-12-31',zone:z,now}),/跳过了 2011-12-30/)
    const after=adjacentRange(before,1,z,now)
    assert.equal(after.label,'2011-12-31')
    assert.equal(before.end+1,after.start)
    assert.deepEqual(adjacentRange(after,-1,z,now),before)
    assert.equal(presetRange('yesterday',after.start+1000,z).start,before.start)
    const v=customRange({fromDay:'2011-12-28',toDay:'2011-12-29',zone:z,now})
    const next=adjacentRange(v,1,z,now)
    assert.equal(next.step.day,'2011-12-30')
    assert.equal(next.label,'2011-12-31')
    assert.deepEqual(adjacentRange(next,-1,z,now),v)
    assert.equal(adjacentRange(next,1,z,now).step.day,'2012-01-01')
    const overnight=dailySessionRange('2011-12-29','22:00','02:00',z,now)
    assert.equal(overnight.step.span,4*60*minute)
    assert.equal(overnight.end+1,dateInput('2011-12-31',z,'02:00'))
  }
})

test('时段结束可选回拨后的当日或次日，并在跨夜和收藏恢复时使用选中的实际时刻', () => {
  const options=sessionEndChoices(fall,'01:50','01:10',ny,'earlier')
  assert.deepEqual(options.map(v=>[v.day,v.fold]),[[fall,'later'],['2024-11-04','earlier']])
  for(const [i,minutes] of [20,1460].entries()) {
    const [p]=readSessions(saveSession([],sessionPreset('01:50','01:10',ny,'1m','earlier',options[i].fold)))
    const v=dailySessionRange(fall,p.from,p.to,p.zone,now,false,p.fromFold,p.toFold)
    assert.equal(v.end+1,options[i].at)
    assert.equal(v.step.span, minutes*minute)
  }
  assert.deepEqual(sessionEndChoices('2024-11-02','22:00','01:30',ny).map(v=>v.at),[first,second])
  assert.equal(dailySessionRange(fall,'01:30','01:30',ny,now,false,'earlier','later').step.span,60*minute)
  assert.throws(()=>dailySessionRange(spring,'01:50','02:10',ny,now),/实际存在/)
})

test('转换规则每次回拨两端毫秒边界与当地时钟的双向解析一致', () => {
  for(const zone of chartZones) {
    const rules=moment.tz.zone(zone)
    for(const [i,edge] of rules.untils.entries()) {
      if(edge<Date.UTC(2009,0,1) || edge>Date.UTC(2030,0,1)) continue
      const span=(rules.offsets[i+1]-rules.offsets[i])*minute
      if(!(span>0)) continue
      for(const [at,fold] of [[edge-span-1,null],[edge-span,'earlier'],[edge-1,'earlier'],[edge,'later'],[edge+span-1,'later'],[edge+span,null]]) {
        const day=chartDate(at,zone,'YYYY-MM-DD'), clock=chartDate(at,zone,'HH:mm:ss')
        const times=clockInstants(day,zone,clock)
        assert.equal(times.length,fold?2:1,zone+' '+day)
        assert.equal(repeatedClock(at,zone),Boolean(fold),zone)
        assert.equal(clockFold(at,zone),fold || 'earlier',zone)
        assert.equal(times[fold==='later'?1:0],Math.floor(at/1000)*1000)
      }
    }
  }
})
