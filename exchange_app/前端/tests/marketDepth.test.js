import test from 'node:test'
import assert from 'node:assert/strict'
import {
  readDepth,
  depthPlot,
  sweep,
  compareRevision,
  depthMessage,
  depthSource,
  depthSteps,
  groupDepth
} from '../utils/marketDepth.js'
import { chartSubscription, streamUrl } from '../services/chartStream.js'
import { compactBookNumber, bookSettings, ladderRows, bookAverage } from '../utils/tradingBook.js'
const topic = { source: 'venue-spot', symbol: 'ETHUSDT' }
const raw = {
  ...topic,
  event: 'snapshot',
  revision: '90071992547409931',
  checkedAt: 1234,
  asOf: 1233,
  bids: [
    ['99', '1.25'],
    ['98', '0.05']
  ],
  asks: [
    ['101', '0.1'],
    ['102', '0.2']
  ],
  bidLimitReached: false,
  askLimitReached: false
}
test('站内分档按实际挂价算累计金额和均价，切换档距不能复用旧快照', () => {
  const data = {...raw, step:'10', bids:[['0','3']], asks:[['110','3'],['120','2']], bands:{
    bids:[{first:'2',last:'1',count:2,quote:'4'}],
    asks:[{first:'101',last:'109',count:2,quote:'319'},{first:'111',last:'111',count:1,quote:'222'}]
  }}
  const t={...topic,step:'10'}, book=readDepth(data,t)
  assert.equal(book.mid,'51.5')
  assert.equal(book.spread,'99')
  assert.equal(book.asks[1].amount,'541')
  assert.equal(bookAverage(book.asks[1]),'108.2')
  assert.equal(groupDepth(book,'10'),book)
  assert.equal(sweep(book,'buy','1'),null)
  assert.throws(()=>readDepth(data,topic))
  assert.throws(()=>readDepth({...data,bands:{...data.bands,asks:[]}},t))
  for(const patch of [{quote:'502'},{count:0},{first:'100'},{last:'99'}]){
    assert.throws(()=>readDepth({...data,bands:{...data.bands,asks:[{...data.bands.asks[0],...patch},data.bands.asks[1]]}},t))
  }
  assert.throws(()=>depthMessage({...data,event:'heartbeat'},topic,data.revision))
  const cfg=bookSettings({view:'asks',step:'10',measure:'amount',rows:'12',quickSide:true})
  assert.deepEqual(ladderRows(book,'asks',cfg).map(r=>[r.price,r.display,r.bar]),[['120','541',100],['110','319',60]])
  assert.deepEqual(bookSettings({rows:'999',view:'toString',step:'0',quickSide:'true'}),bookSettings(null))
  assert.equal(compactBookNumber('0.00000001'),'1e-8')
  assert.equal(compactBookNumber('1234567.891234'),'≈1.235M')
})
test('盘口以精确小数累计双侧挂单、估算跨档均价与不足的余量', () => {
  const book = readDepth(raw, topic)
  assert.equal(book.mid, '100')
  assert.equal(book.spread, '2')
  assert.deepEqual(book.bids[1], { price: '98', quantity: '0.05', size: '1.3', amount: '128.65' })
  assert.deepEqual(sweep(book, 'buy', '0.25'), {
    quantity: '0.25',
    amount: '25.4',
    remaining: '0',
    average: '101.6',
    worst: '102',
    slippage: '0.5941',
    truncated: false
  })
  const sell = sweep(book, 'sell', '1.5')
  assert.equal(sell.remaining, '0.2')
  assert.equal(sell.amount, '128.65')
  assert.equal(sell.worst, '98')
  assert.equal(sweep({ ...book, bidLimitReached: true }, 'sell', '1.5').truncated, true)
  assert.equal(sweep(book, 'buy', '1e1'), null)
  const tiny = readDepth(
    { ...raw, bids: [['0.0000000000000001', '120000000000.00000001']], asks: [] },
    topic
  )
  assert.equal(tiny.bids[0].amount, '0.000012000000000000000001')
  assert.equal(sweep(tiny, 'buy', '10').quantity, '0')
  assert.equal(sweep(tiny, 'buy', '10').average, null)
})
test('深度曲线按累计数量或金额缩放，保留真实价差、单侧、交叉及截断边界', () => {
  const b = readDepth(raw, topic)
  const all = depthPlot(b, 'all', false)
  assert.equal(all.min, '98')
  assert.equal(all.max, '102')
  assert.equal(all.ceiling, '1.3')
  assert.equal(all.bids[0].x, 0.25)
  assert.equal(all.asks[0].x, 0.75)
  assert.equal(depthPlot(b, 'all', true).ceiling, '128.65')
  assert.equal(depthPlot(b, '0.5', false).ceiling, '0')
  assert.equal(depthPlot(readDepth({ ...raw, bids: [], asks: [] }, topic), 'all', true), null)
  const crossed = readDepth(
    {
      ...raw,
      bids: [
        ['110', '4'],
        ['100', '3']
      ],
      asks: [
        ['90', '2'],
        ['100', '1']
      ]
    },
    topic
  )
  const range = depthPlot(crossed, '1', false)
  assert.equal(range.ceiling, '7')
  assert.deepEqual(range.bids[0], { x: 1, total: '4', y: 4 / 7 })
  assert.equal(range.asks[0].x, 0)
  const capped = readDepth(
    {
      ...raw,
      bids: [['99', '1']],
      asks: [
        ['101', '1'],
        ['110', '2']
      ],
      bidLimitReached: true
    },
    topic
  )
  assert.equal(depthPlot(capped, 'all', false).bids.length, 1)
})
test('盘口按来源隔离并拒绝倒序、重复价格、无效数量、时戳和不可识别版本', () => {
  assert.equal(depthSource('venue-mark', 'spot'), 'venue-spot')
  assert.equal(depthSource('venue-mark', 'perp'), 'venue-perp')
  assert.equal(depthSource('mark-archive', 'perp'), 'perp')
  assert.equal(depthSource('spot', 'perp'), 'spot')
  for (const patch of [
    { source: 'spot' },
    { symbol: 'BTCUSDT' },
    { revision: 9007199254740991 },
    { asOf: -2 },
    {
      asks: [
        ['2', '1'],
        ['1', '1']
      ]
    },
    {
      bids: [
        ['2', '1'],
        ['2', '3']
      ]
    },
    { asks: [['2', '0']] },
    { asks: new Array(101) }
  ]) {
    assert.throws(() => readDepth({ ...raw, ...patch }, topic))
  }
  assert.ok(compareRevision('90071992547409931', '90071992547409930') > 0)
  assert.throws(() => depthMessage(raw, topic, '90071992547409932'))
})
test('共享订阅管理支持空簿零版本和完整跳号快照，只对当前盘口接受心跳', () => {
  const url = streamUrl('/api', { protocol: 'https:', host: 'lan.test' }, topic, '/depth/stream')
  assert.equal(url, 'wss://lan.test/api/depth/stream?source=venue-spot&symbol=ETHUSDT')
  let message,
    closed = 0
  const received = [],
    modes = []
  const sub = chartSubscription({
    url,
    topic,
    validate: depthMessage,
    state: (x) => modes.push(x),
    receive: (m) => received.push(m.revision),
    connect: () => ({
      onError() {},
      onClose() {},
      onMessage(fn) {
        message = fn
      },
      close() {
        closed++
      }
    })
  })
  const push = (m) => message({ data: JSON.stringify(m) })
  push({ ...raw, revision: '0', asks: [], bids: [] })
  assert.equal(sub.healthy, true)
  push(raw)
  push({ ...topic, event: 'heartbeat', revision: raw.revision })
  assert.deepEqual(received, ['0', raw.revision, raw.revision])
  push({ ...topic, event: 'heartbeat', revision: '4' })
  assert.equal(sub.healthy, false)
  assert.equal(closed, 1)
  sub.stop()
  push(raw)
  assert.equal(received.length, 3)
  assert.equal(modes.at(-1), 'fallback')
})

test('合并档距时买价向下、卖价向上，累计金额与跨档估算保留原始价格', () => {
  const book = readDepth(
    {
      ...raw,
      bids: [
        ['1999.99', '0.1'],
        ['1999.01', '0.2'],
        ['1988', '0.5']
      ],
      asks: [
        ['2001.01', '0.1'],
        ['2004.99', '0.2'],
        ['2012', '0.4']
      ]
    },
    topic
  )
  assert.ok(depthSteps(book).every((p) => Number(p) > 0))
  const grouped = groupDepth(book, '10')
  assert.equal(sweep(grouped, 'buy', '0.1'), null)
  assert.deepEqual(grouped.asks[0], {
    price: '2010',
    first: '2001.01',
    last: '2004.99',
    quantity: '0.3',
    size: '0.3',
    amount: '601.099',
    count: 2
  })
  assert.equal(grouped.bids[0].price, '1990')
  assert.equal(grouped.bids[0].last, '1999.01')
  assert.equal(grouped.asks[1].amount, book.asks[2].amount)
  assert.equal(groupDepth(book, 'raw'), book)
  assert.equal(book.asks.length, 3)
  assert.equal(sweep(book, 'buy', '0.3').worst, '2004.99')
  assert.ok(depthPlot(grouped, 'all', true).asks.some((p) => p.price === '2010' && p.total === '601.099'))
})
