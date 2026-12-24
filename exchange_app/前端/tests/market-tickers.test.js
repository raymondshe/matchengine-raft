import test from 'node:test'
import assert from 'node:assert/strict'
import { publicQuoteStatus, rankedMarkets, readPublicTape, readTickerBatch } from '../utils/marketTickers.js'
import { executionOrigin } from '../utils/orderTicket.js'

const time=1795700000220, symbol='ETHUSDT', source='venue-perp'
const blank={ symbol, openTime:time-86400000, closeTime:time, openPrice:null, highPrice:null, lowPrice:null,
  priceChangePercent:null, lastPrice:null, count:'0', volume:'0', quoteVolume:'0', spark:Array(43).fill(null) }
const last={seq:'9223372036854775807',atMs:time-1,precision:'ms'}
const traded={...blank, openPrice:'2020',highPrice:'2040',lowPrice:'2010',lastPrice:'2035.01',priceChangePercent:'0.743',
  count:'3',volume:'0.12345',quoteVolume:'250.00000001',lastTrade:last,spark:[...Array(42).fill(null),'2035.01']}
const batch=(row=blank, venue=source)=>({source:venue,serverTime:time+30,checkedAt:time,missing:[],rows:[row]})
const read=row=>readTickerBatch(batch(row),source,[symbol]).rows[symbol]

test('交易所 24h 成交留存原始价格与最新成交证明，取价可以跨周期回看',()=>{
  const row=read(traded)
  assert.equal(row.price,2035.01)
  assert.equal(row.priceText,'2035.01')
  assert.equal(row.volumeText,'250.00000001')
  assert.equal(row.windowEnd-row.windowStart,86400000)
  assert.deepEqual(row.spark.slice(40),[null,null,2035.01])
  const proof=executionOrigin({...row.lastTrade,price:row.priceText},symbol,source,'1m')
  assert.deepEqual(proof.execution,last)
  assert.equal(proof.price,row.priceText)
  assert.equal(proof.source,source)
})
test('空市场与过去有成交的市场均保留缺失区间，不生成价格或涨跌',()=>{
  const empty=read(blank)
  assert.deepEqual([empty.price,empty.change,empty.high,empty.count],[null,null,null,'0'])
  const old=read({...blank,lastPrice:'1500',lastTrade:{seq:'1',atMs:time-86400001,precision:'ms'}})
  assert.deepEqual([old.price,old.change,old.count],[1500,null,'0'])
  const active=read(traded)
  for (const sort of ['涨幅榜','跌幅榜','价格↑','价格↓']) {
    const [first]=rankedMarkets([empty,active],sort)
    assert.equal(first,active)
  }
})
test('拒绝错误来源、重复或漏报的交易对和不一致的统计及时间',()=>{
  const raw=batch(traded)
  for (const invalid of [{...raw,source:'spot'},{...raw,rows:[]},{...raw,rows:[traded,traded]},
    {...raw,missing:[symbol]},{...raw,checkedAt:raw.serverTime+1},{...raw,rows:[{...blank,volume:'2'}]}])
    assert.throws(()=>readTickerBatch(invalid,source,[symbol]))
  for (const changes of [{lastPrice:'3000'},{volume:'1e5'},{spark:[1]}, {lastTrade:{...last,seq:'9223372036854775808'}},
    {lastTrade:{...last,atMs:time+1}},{lastTrade:{...last,precision:'s'}}]) assert.throws(()=>read({...traded,...changes}))
})
test('公开行情逐交易对判断时效并允许部分交易对缺失',()=>{
  const raw={...batch(traded,'spot'), missing:['OLDUSDT']}
  const result=readTickerBatch(raw,'spot',[symbol,'OLDUSDT'])
  assert.equal(result.rows[symbol].priceText,'2035.01')
  assert.deepEqual(result.missing,['OLDUSDT'])
  assert.deepEqual([time-120000,time-120001,time+5001].map(n=>publicQuoteStatus(n,time)),['live','snapshot','snapshot'])
})
test('公开逐笔成交保留同毫秒的不同成交、大编号和原生精度',()=>{
  const rows=[[time,'1.01010','0.0034',true,'90071992547410000'],[time,'1.01','0.2',false,'9007199254740999']]
  const raw={source:'spot',symbol,checkedAt:time,rows}
  assert.deepEqual(readPublicTape(raw,symbol).rows,rows)
  for(const changes of [{rows:[rows[1],rows[0]]},{rows:[rows[0],rows[0]]},{source:'venue-spot'},
    {rows:[[time,'1.2','-1',false,'7']]}]) assert.throws(()=>readPublicTape({...raw,...changes},symbol))
})
