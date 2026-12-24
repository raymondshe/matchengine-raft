import test from 'node:test'
import assert from 'node:assert/strict'
import { chartSubscription, streamUrl } from '../services/chartStream.js'

const topic = { source: 'venue-spot', symbol: 'ETHUSDT', interval: '1m' }
function client() {
  const sockets = [],
    states = [],
    events = []
  let time = 1000
  const sub = chartSubscription({
    url: 'ws://localhost/api/klines/stream',
    topic,
    now: () => time,
    random: () => 0,
    state: (s) => states.push(s),
    receive: (m) => events.push(m),
    connect: () => {
      const socket = {
        onError(fn) {
          this.error = fn
        },
        onClose(fn) {
          this.closed = fn
        },
        onMessage(fn) {
          this.message = fn
        },
        close() {
          this.count = (this.count || 0) + 1
        }
      }
      sockets.push(socket)
      return socket
    }
  })
  function emit(id, event, revision, vars = {}) {
    sockets[id].message({
      data: JSON.stringify({ ...topic, event, revision, transport: 'ledger', rows: [], ...vars })
    })
  }
  return {
    sub,
    sockets,
    events,
    states,
    emit,
    advance(ms) {
      time += ms
      sub.tick()
    }
  }
}

test('浏览器同源与真机内网使用相同的只读 K 线订阅路径', () => {
  assert.equal(
    streamUrl('/api', { protocol: 'https:', host: 'example.test:8080' }, topic),
    'wss://example.test:8080/api/klines/stream?source=venue-spot&symbol=ETHUSDT&interval=1m'
  )
  assert.equal(
    streamUrl('http://192.168.1.2:9386/api', null, topic),
    'ws://192.168.1.2:9386/api/klines/stream?source=venue-spot&symbol=ETHUSDT&interval=1m'
  )
  assert.equal(streamUrl('', null, topic), '')
})

test('重连重取快照，忽略旧连接及重复数据，漏掉更新后拒绝继续叠加', () => {
  const c = client()
  c.emit(0, 'snapshot', 8)
  c.emit(0, 'update', 9)
  c.emit(0, 'update', 9)
  c.emit(0, 'heartbeat', 9)
  assert.equal(c.sub.healthy, true)
  assert.equal(c.events.length, 3)
  c.emit(0, 'update', 11)
  assert.equal(c.sub.healthy, false)
  assert.equal(c.states.at(-1), 'fallback')
  c.advance(1000)
  assert.equal(c.sockets.length, 2)
  c.emit(0, 'snapshot', 12)
  c.sockets[0].closed()
  c.emit(1, 'snapshot', 2)
  assert.equal(c.sub.healthy, true)
  assert.deepEqual(
    c.events.map((e) => e.revision),
    [8, 9, 9, 2]
  )
  c.emit(1, 'snapshot', 6)
  assert.equal(c.events.at(-1).revision, 6)
  c.sub.stop()
  c.emit(1, 'update', 7)
  c.advance(70000)
  assert.equal(c.sockets.length, 2)
  assert.equal(c.events.length, 5)
})

test('订阅校验市场、序号与心跳，断开使用退避且遵守上游限额', () => {
  const c = client()
  c.emit(0, 'snapshot', 1, { source: 'venue-perp' })
  c.advance(1000)
  c.emit(1, 'update', 2)
  c.advance(2000)
  c.emit(2, 'snapshot', 1)
  c.advance(25000)
  assert.equal(c.sub.healthy, true)
  c.emit(2, 'heartbeat', 1)
  c.advance(25000)
  assert.equal(c.sub.healthy, true)
  c.advance(1001)
  assert.equal(c.sub.healthy, false)
  c.advance(1000)
  c.emit(3, 'unavailable', 0, { code: 429 })
  c.advance(59000)
  assert.equal(c.sockets.length, 4)
  c.advance(1000)
  assert.equal(c.sockets.length, 5)
  c.sub.stop()
})
