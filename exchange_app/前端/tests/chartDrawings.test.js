import test from 'node:test'
import assert from 'node:assert/strict'
import { drawingTools, rangeRuler } from '../utils/chart.js'
import { drawingAnchor, decodeDrawings, drawingRecord, mergeDrawings } from '../utils/chartDrawings.js'
import { DrawingObjects } from '../components/chart/drawingObjects.js'

const a = { timestamp: 1714003200000, value: 2000 }
const b = { timestamp: a.timestamp + 3600000, value: 2100 }
const line = (id, patch = {}) => drawingRecord({ id, name: 'segment', points: [a, b], ...patch })

test('不同价格轴按屏幕距离吸附开高低收，弱吸附含八像素边界，空白列不能用作锚点', () => {
  const candle = { ...a, open: 100, high: 180, low: 95, close: 105 }
  for (const project of [
    (v) => v * 4,
    (v) => 1000 - v * 4,
    (v) => Math.log(v) * 500,
    (v) => 1000 - Math.log(v) * 500
  ]) {
    const view = {
      getDataList: () => [candle],
      convertFromPixel: (p) => ({ dataIndex: p.x, value: 124.37 }),
      convertToPixel: (p) => ({ y: project(p.value) })
    }
    for (const value of [100, 180, 95, 105])
      assert.equal(drawingAnchor(view, { x: 0, y: project(value) }, 'strong_magnet').value, value)
    const outward = project(180) > project(95) ? 1 : -1
    const point = (offset) => ({ x: 0, y: project(180) + offset * outward })
    assert.equal(drawingAnchor(view, point(8), 'weak_magnet').value, 180)
    assert.equal(drawingAnchor(view, point(8.01), 'weak_magnet').value, 124.37)
    assert.equal(drawingAnchor(view, point(100), 'strong_magnet').value, 180)
    assert.equal(drawingAnchor(view, point(0), 'normal').value, 124.37)
    assert.equal(drawingAnchor(view, { x: -1, y: 380 }, 'strong_magnet'), null)
  }
})

test('旧画线保留原坐标和量尺精度，每一条均有稳定编号，单条无效记录不影响其余画线', () => {
  const legacy = { name: rangeRuler, points: [a, b], digits: 8 }
  const all = decodeDrawings(
    JSON.stringify([legacy, { name: 'invalid', points: [a] }, legacy, { name: 'segment', points: [a] }])
  )
  assert.equal(all.length, 2)
  assert.notEqual(all[0].id, all[1].id)
  assert.deepEqual(all[0].points, [a, b])
  assert.equal(all[0].digits, 8)
  assert.deepEqual(decodeDrawings(JSON.stringify(all)), all)
  for (const [name, , count] of drawingTools) {
    const points = Array.from({ length: count }, (_, i) => ({
      ...a,
      timestamp: a.timestamp + 60000 * i,
      value: a.value + i
    }))
    const record = drawingRecord({ name, id: 'ink-mine', points })
    assert.equal(record.points.length, count)
    if (name === 'horizontalRayLine') assert.equal(record.points[0].value, record.points[1].value)
  }
})

test('两个页面同时操作不同对象与不同字段，保留新线、锁定和已经删除的状态', () => {
  const original = line('ink-one'),
    extra = line('ink-two')
  assert.deepEqual(
    mergeDrawings([original], [{ ...original, visible: false }], [{ ...original, lock: true }, extra]),
    [{ ...original, visible: false, lock: true }, extra]
  )
  assert.deepEqual(mergeDrawings([original], [], [{ ...original, lock: true }, extra]), [
    { ...original, lock: true },
    extra
  ])
  assert.deepEqual(mergeDrawings([original], [{ ...original, points: [b, a] }], []), [])
  assert.deepEqual(
    mergeDrawings([original], [{ ...original, points: [b, a] }], [{ ...original, lock: true }]),
    [{ ...original, lock: true }]
  )
})

test('同页图表共享单条变更，锁定可隐藏、撤销和清空保留锁定线，跨市场隔离，存储恢复后能补存', () => {
  const memory = new Map(),
    oldWindow = globalThis.window,
    oldStorage = globalThis.localStorage
  let fail = false
  globalThis.window = new EventTarget()
  globalThis.localStorage = {
    getItem: (k) => memory.get(k),
    setItem(k, v) {
      if (fail) throw Error('full')
      memory.set(k, v)
    }
  }
  function make() {
    const records = new Map()
    const chart = {
      createOverlay(o) {
        records.set(o.id, o)
        return o.id
      },
      getOverlayById: (id) => records.get(id),
      removeOverlay: ({ id }) => records.delete(id),
      overrideOverlay: (o) => Object.assign(records.get(o.id), o)
    }
    return new DrawingObjects(
      chart,
      () => 'normal',
      () => {},
      () => {}
    )
  }
  const first = make(),
    second = make()
  try {
    memory.set('eth', JSON.stringify([{ name: rangeRuler, points: [a, b], digits: 3 }]))
    first.open('eth')
    second.open('eth')
    const id = first.rulerId
    first.change(id, 'lock', true)
    second.change(id, 'visible', false)
    assert.deepEqual(first.items, second.items)
    assert.equal(first.rulerId, null)
    second.add('segment', [a, b])
    first.clear()
    assert.deepEqual(
      second.items.map((x) => x.id),
      [id]
    )
    first.undo()
    first.change(id, 'delete')
    assert.equal(first.items.length, 1)
    second.change(id, 'visible', true)
    assert.equal(first.rulerId, id)
    first.open('btc')
    assert.equal(first.items.length, 0)
    fail = true
    first.add('horizontalStraightLine', [a])
    assert.ok(first.error)
    fail = false
    first.add('rayLine', [a, b])
    assert.equal(first.items.length, 2)
    assert.equal(first.error, '')
    first.open('eth')
    assert.deepEqual(first.items, second.items)
    first.change(id, 'lock', false)
    first.change(id, 'delete')
    assert.equal(second.items.length, 0)
  } finally {
    first.destroy()
    second.destroy()
    if (oldWindow === undefined) delete globalThis.window
    else globalThis.window = oldWindow
    if (oldStorage === undefined) delete globalThis.localStorage
    else globalThis.localStorage = oldStorage
  }
})
