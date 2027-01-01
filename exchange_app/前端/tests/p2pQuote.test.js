import test from 'node:test'
import assert from 'node:assert/strict'
import { p2pQuote } from '../utils/p2pQuote.js'
const ad = { price: '7.15', minimum: '1', maximum: '60', remaining: '30' }
test('按人民币下单保留六位 USDT，人民币与按数量下单的结算额一致', () => {
  const q = p2pQuote(ad, '100', true)
  assert.deepEqual(q, { quantity: '13.986013', fiat: '100.00', error: '' })
  assert.deepEqual(p2pQuote(ad, q.quantity), q)
  assert.equal(p2pQuote({ ...ad, price: '1.01' }, '1.5').fiat, '1.52')
})
test('广告剩余量、输入精度和限额在确认前校验', () => {
  assert.ok(p2pQuote(ad, '30.000001').error)
  assert.ok(p2pQuote(ad, '0.1', true).error)
  for (const invalid of ['1e2', '-4', '1.0000001', '1 0']) assert.ok(p2pQuote(ad, invalid).error)
  assert.ok(p2pQuote(ad, '100.001', true).error)
  assert.equal(p2pQuote(ad, ''), null)
})

test('人民币按分成交，数量跨越最小单位时保留准确金额', () => {
  const edge = {price:'7',minimum:'0.99',maximum:'0.999999',remaining:'0.999999'}
  assert.deepEqual(p2pQuote(edge,'7',true),{quantity:'0.999999',fiat:'7.00',error:''})
  const tiny = {price:'12000',minimum:'0.000001',maximum:'.0001',remaining:'.0001'}
  assert.ok(p2pQuote(tiny,'.03',true).error)
  assert.deepEqual(p2pQuote({...tiny,price:'15000'},'.03',true),{quantity:'0.000002',fiat:'0.03',error:''})
  assert.equal(p2pQuote({...tiny,price:'6000',minimum:'0.000002'},'.02',true).quantity,'0.000003')
  const largest={price:'999999999.99',minimum:'1',maximum:'1',remaining:'1'}
  assert.equal(p2pQuote(largest,'999999999.99',true).quantity,'1')
})
