import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope, ref } from 'vue'
import { usePositionRisk } from '../services/positionRisk.js'

const delay = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms))
const lot = (id) => ({
  id,
  side: 'long',
  quantity: '0.05',
  margin: '300',
  entry: '60000',
  pendingClose: '0.02',
  closeable: '0.03',
  ownTrigger: '54271.3567838',
  pairedTrigger: '71641.7910448',
  valuation: { pnl: '0', riskEquity: '300', maintenance: '15', ownTriggered: false, pairedTriggered: false }
})
function live(t) {
  const effect = effectScope(),
    context = ref({ owner: 'a', symbol: 'BTCUSDT' }),
    token = ref('one')
  const queue = [],
    pending = []
  const risk = effect.run(() =>
    usePositionRisk(context, ref('1'), {
      token,
      refresh() {},
      request: (path) =>
        new Promise((resolve) => {
          const params = new URL(path, 'http://localhost').searchParams
          const call = {
            params,
            reply(body = {}) {
              const at = Date.now()
              resolve({
                symbol: params.get('symbol'),
                serverTime: at,
                revision: '1',
                tag: 'tag-a',
                frozen: false,
                mark: { price: '60000', atMs: at, fresh: true },
                positions: [lot('a')],
                selected: lot('a'),
                count: 1,
                next: null,
                ...body
              })
            }
          }
          if (pending.length) pending.shift()(call)
          else queue.push(call)
        })
    })
  )
  t.after(() => effect.stop())
  return {
    risk,
    token,
    context,
    call: () => new Promise((resolve) => (queue.length ? resolve(queue.shift()) : pending.push(resolve)))
  }
}

test('仓位翻页固定所选仓位，新增或结算后须由用户选择另一笔', { timeout: 4000 }, async (t) => {
  const { risk, call } = live(t)
  ;(await call()).reply({ count: 3, next: 'a' })
  await delay()
  assert.equal(risk.selectedId.value, 'a')
  risk.next()
  risk.next()
  const second = await call()
  assert.deepEqual(
    [second.params.get('before'), second.params.get('selected'), risk.page.value],
    ['a', 'a', 2]
  )
  second.reply({ positions: [lot('b')], selected: lot('a'), count: 3 })
  await delay()
  risk.select(lot('b'))
  const selected = await call()
  assert.equal(selected.params.get('selected'), 'b')
  selected.reply({ positions: [lot('b')], selected: lot('b'), count: 3, tag: 'tag-b' })
  await delay()
  risk.retry()
  const again = await call()
  assert.equal(again.params.get('known'), 'tag-b')
  again.reply({ unchanged: true, tag: 'tag-b' })
  await delay()
  assert.equal(risk.snapshot.value.selected.id, 'b')
  risk.previous()
  const removed = await call()
  assert.equal(removed.params.get('selected'), 'b')
  assert.equal(removed.params.has('known'), false)
  removed.reply({ positions: [lot('new')], selected: null, tag: 'tag-c' })
  await delay()
  assert.equal(risk.snapshot.value.selected, null)
  assert.equal(risk.selectedId.value, 'b')
})

test('切账户或离开页面时清空持仓，迟到的旧响应不能恢复私有图层', { timeout: 4000 }, async (t) => {
  const { risk, call, token, context } = live(t)
  const older = await call()
  context.value = null
  token.value = 'two'
  context.value = { owner: 'b', symbol: 'ETHUSDT' }
  const current = await call()
  current.reply({ selected: lot('b'), positions: [lot('b')] })
  await delay()
  older.reply()
  await delay()
  assert.equal(risk.snapshot.value.symbol, 'ETHUSDT')
  assert.equal(risk.selectedId.value, 'b')
  risk.retry()
  const last = await call()
  context.value = null
  last.reply()
  await delay()
  assert.equal(risk.snapshot.value, null)
  assert.equal(risk.fresh.value, false)
})

test('客户端按服务端时钟让标记价过期，拒绝无效估值后可重试恢复', { timeout: 4000 }, async (t) => {
  const { risk, call } = live(t)
  const server = Date.now() + 7200000
  ;(await call()).reply({ serverTime: server, mark: { price: '60000', atMs: server - 89850, fresh: true } })
  await delay()
  assert.equal(risk.fresh.value, true)
  await delay(175)
  assert.equal(risk.fresh.value, false)
  risk.retry()
  const corrupt = lot('a')
  corrupt.valuation.maintenance = 'invalid'
  ;(await call()).reply({ selected: corrupt })
  await delay()
  assert.ok(risk.error.value)
  assert.equal(risk.fresh.value, false)
  risk.retry()
  ;(await call()).reply()
  await delay()
  assert.equal(risk.error.value, '')
  assert.equal(risk.fresh.value, true)
})
