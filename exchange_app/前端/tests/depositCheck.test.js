import test from 'node:test'
import assert from 'node:assert/strict'
import {
  depositCheckKey,
  checkParts,
  validDepositCheck,
  validCheckRecord,
  checkSummary
} from '../../shared/security/deposit-check.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'

const hash = 'ab'.repeat(32)
const key = depositCheckKey('BTC', 'BTC', hash)
const empty = {
  asset: 'BTC',
  network: 'BTC',
  wallet: 'funding',
  txid: hash,
  state: 'unmatched',
  amount: '0',
  matched: 0,
  lines: [],
  remainderCount: 0,
  latest: null,
  chainReview: false
}
function line(i, amount) {
  return {
    index: i,
    seq: String(i + 1),
    txid: hash,
    asset: 'BTC',
    state: 'credited',
    amount,
    carried: '0',
    native: amount,
    remainder: null,
    created: 100 + i,
    height: 200
  }
}
const credit = {
  ...empty,
  state: 'credited',
  amount: '0.3',
  matched: 2,
  lines: [line(1, '0.1'), line(0, '0.2')],
  latest: 101
}

test('五种网络规范化哈希，保留 Solana 签名的大小写并检查字节数', () => {
  for (const [network, asset, evm] of [
    ['ERC20', 'USDT', true],
    ['ERC20', 'ETH', true],
    ['BSC', 'BNB', true],
    ['TRC20', 'USDT', false],
    ['BTC', 'BTC', false]
  ]) {
    const txid = (evm ? '0x' : '') + hash
    const k = depositCheckKey(network, asset, ' ' + txid.toUpperCase() + ' ')
    assert.deepEqual(checkParts(k), { network, asset, txid })
    assert.deepEqual(receiptFromRoute({ receiptType: k.type, reference: encodeURIComponent(k.id) }), k)
    for (const wrong of [hash + '1', hash.slice(1), hash.replace('a', 'g'), '12:34'])
      assert.equal(depositCheckKey(network, asset, wrong), null)
  }
  const signed = '1'.repeat(63) + 'G'
  assert.equal(checkParts(depositCheckKey('SOL', 'SOL', signed)).txid, signed)
  for (const raw of [signed + '2', signed.slice(1), '1'.repeat(64), '0'.repeat(87), 'z'.repeat(88)])
    assert.equal(depositCheckKey('SOL', 'SOL', raw), null)
  assert.equal(depositCheckKey('ERC20', 'BNB', hash), null)
  assert.equal(depositCheckKey('BTC', 'BTC', '0x' + hash), null)
  for (const id of [key.id + ':extra', key.id.replace('ab', 'AB'), key.id.replace(':', '%253A')])
    assert.equal(receiptFromRoute({ receiptType: key.type, reference: id }), null)
  assert.equal(receiptFromRoute({ receiptType: key.type, reference: key.id, entry: 0 }), null)
})
test('未到账不显示为零金额转账，记录必须与币种网络和完整哈希一致', () => {
  assert.ok(validDepositCheck(key, empty))
  assert.equal(checkSummary(empty), '暂未查到')
  assert.equal(receiptQuantity({ ...empty, key }), 'BTC 充值查询')
  for (const term of [hash, key.id, '']) assert.ok(validCheckRecord({ ...credit, key }, term))
  assert.equal(validCheckRecord({ ...credit, key }, hash.slice(0, -1)), false)
  for (const patch of [
    { state: 'credited' },
    { amount: '1' },
    { matched: 1 },
    { chainReview: 1 },
    { asset: 'ETH' },
    { wallet: 'spot' },
    { latest: 1 },
    { txid: 'a' + hash },
    { network: 'SOL' }
  ])
    assert.equal(validDepositCheck(key, { ...empty, ...patch }), false)
})
test('逐笔核对金额、顺序、索引和本人查询范围，保留第八位精度', () => {
  assert.ok(validDepositCheck(key, credit))
  for (const patch of [
    { amount: '0.30000001' },
    { amount: '0.30' },
    { amount: '0.29999999' },
    { lines: credit.lines.slice().reverse() },
    { matched: 7 },
    { remainderCount: 1 },
    { latest: 100 }
  ])
    assert.equal(validDepositCheck(key, { ...credit, ...patch }), false)
  for (const patch of [
    { asset: 'ETH' },
    { txid: '0'.repeat(64) },
    { state: 'remainder' },
    { index: 1 },
    { index: -1 },
    { seq: '3' },
    { amount: '0.200000001' }
  ])
    assert.equal(
      validDepositCheck(key, { ...credit, lines: [credit.lines[0], { ...credit.lines[1], ...patch }] }),
      false
    )
  const wide = {
    ...credit,
    amount: '100000000.00000001',
    lines: [line(1, '100000000'), line(0, '0.00000001')]
  }
  assert.ok(validDepositCheck(key, wide))
  assert.equal(validDepositCheck(key, { ...wide, amount: '100000000' }), false)
  const many = {
    ...credit,
    matched: 7,
    lines: Array.from({ length: 6 }, (_, idx) => line(6 - idx, '0.1')),
    amount: '0.7',
    latest: 106
  }
  assert.ok(validDepositCheck(key, many))
  assert.equal(validDepositCheck(key, { ...many, amount: '0.6' }), false)
})
test('原生代币尾数和复核状态独立显示', () => {
  const k = depositCheckKey('BSC', 'BNB', hash)
  const r = {
    ...line(0, '0'),
    ...checkParts(k),
    index: -1,
    state: 'remainder',
    native: '0.000000000000000001',
    remainder: '0.000000000000000001'
  }
  const f = {
    ...empty,
    ...checkParts(k),
    chainReview: true,
    state: 'remainder',
    matched: 1,
    latest: 100,
    remainderCount: 1,
    lines: [r]
  }
  assert.ok(validDepositCheck(k, f))
  assert.equal(checkSummary(f), '尾数已累计')
  assert.equal(validDepositCheck(k, { ...f, lines: [{ ...r, amount: '0.01' }] }), false)
})
