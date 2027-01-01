import test from 'node:test'
import assert from 'node:assert/strict'
import {
  scheduleDraft,
  scheduleTerms,
  validSchedule,
  sameSchedule,
  businessAck,
  validBusiness,
  businessTime
} from '../utils/merchantBusiness.js'

test('营业日程往返保留时区、次日结束、全天和休息日', () => {
  const terms = { zone: 'Asia/Shanghai', days: [[0, 1440], null, [540, 1080], null, null, null, [1380, 0]] }
  assert.deepEqual(scheduleTerms(scheduleDraft(terms)), terms)
  assert.equal(scheduleDraft(terms).days[0].end, '24:00')
  assert.ok(validSchedule(terms))
  assert.equal(scheduleTerms(scheduleDraft(null)), null)
  assert.equal(sameSchedule(terms, { ...terms, zone: 'UTC' }), false)
})
test('不接收格式错误、重复午夜或下周重叠的营业时间', () => {
  const week = () => scheduleDraft({ zone: 'UTC', days: Array(7).fill([60, 1000]) })
  for (const invalid of ['12', '7:00', '23:60', '24:00', '-01:30']) {
    const f = week()
    f.days[0].start = invalid
    assert.throws(() => scheduleTerms(f))
  }
  const f = week()
  Object.assign(f.days[6], { start: '23:00', end: '02:00' })
  assert.throws(() => scheduleTerms(f), /跨午夜/)
  f.days[0].start = '02:00'
  assert.ok(validSchedule(scheduleTerms(f)))
  f.days.forEach((d) => (d.enabled = false))
  assert.throws(() => scheduleTerms(f), /营业日/)
  assert.equal(validSchedule({ zone: 'UTC', days: Array(7).fill([0, 1441]) }), false)
})
test('变更回执必须匹配商家、原版本和提交的星期时段', () => {
  const schedule = { zone: 'UTC', days: Array(7).fill([0, 1440]) },
    body = { action: 'schedule', expected: '52', schedule }
  const event = {
    owner: 'A',
    revision: '97',
    previous: '52',
    action: 'schedule',
    mode: 'open',
    atMs: 1,
    schedule
  }
  const ack = { owner: 'A', id: '97', businessEvent: event }
  assert.ok(businessAck(ack, body, 'A'))
  for (const changed of [
    { owner: 'B' },
    { revision: '0' },
    { previous: '51' },
    { action: 'break' },
    { atMs: null },
    { schedule: null }
  ])
    assert.equal(businessAck({ ...ack, businessEvent: { ...event, ...changed } }, body, 'A'), false)
  assert.equal(businessAck(ack, body, 'B'), false)
})
test('店铺历史核对实际退回库存、时间和商家身份', () => {
  const snapshot = {
    owner: 'A',
    revision: '4',
    mode: 'closed',
    processing: false,
    serverTime: 99,
    schedule: null,
    dueMs: null,
    windowEndsMs: null,
    nextOpensMs: null,
    onlineAds: 0,
    inventoryUSDT: '0',
    items: [
      {
        revision: '4',
        previous: '2',
        action: 'close',
        atMs: 85,
        schedule: null,
        releasedUSDT: '12.35',
        pausedAds: 2
      }
    ]
  }
  assert.ok(validBusiness(snapshot, 'A'))
  assert.equal(validBusiness(snapshot, 'B'), false)
  assert.equal(
    validBusiness({ ...snapshot, items: [{ ...snapshot.items[0], releasedUSDT: '-12.35' }] }, 'A'),
    false
  )
  assert.equal(validBusiness({ ...snapshot, onlineAds: -1 }, 'A'), false)
  assert.match(businessTime(Date.UTC(2026, 0, 2, 0), 'Asia/Shanghai'), /08:00/)
})

test('在缺少时区数据库的设备按服务器给出的历史 UTC 偏移显示两个重叠的本地时刻', () => {
  const first = Date.UTC(2026, 10, 1, 5, 30),
    second = first + 3600000
  assert.equal(
    businessTime(first, 'America/New_York', -240),
    '2026-11-01 01:30 America/New_York (UTC-04:00)'
  )
  assert.equal(
    businessTime(second, 'America/New_York', -300),
    '2026-11-01 01:30 America/New_York (UTC-05:00)'
  )
  assert.equal(businessTime(first, undefined, 480), '2026-11-01 13:30 Asia/Shanghai')
})
