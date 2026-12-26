import { test } from 'node:test'
import assert from 'node:assert/strict'
import { matchesTerms, validStatement } from '../utils/statements.js'

const id = '28b9cabb-734c-4c37-8815-40ec4176f165'
const terms = {
  kind: 'ledger',
  asset: 'USDT',
  account: 'futures',
  startDate: '2024-02-29',
  endDate: '2024-03-01',
  notifyEmail: false
}
const receipt = (patch = {}) => ({
  id,
  filename: 'exchange-ledger-2024-02-29-2024-03-01-' + id + '.csv',
  terms: { ...terms, ...patch },
  state: 'ready',
  rows: '3',
  bytes: '123',
  expiresMs: 1735731234000
})

test('旧版账单沿用北京时区，UTC 导出回执必须与所选时区一致', () => {
  assert.equal(validStatement(receipt()), true)
  assert.ok(matchesTerms(receipt().terms, { ...terms, zone: 'UTC+8' }))
  assert.ok(validStatement(receipt({ zone: 'UTC' })))
  assert.equal(matchesTerms(receipt().terms, { ...terms, zone: 'UTC' }), false)
  assert.equal(matchesTerms(receipt({ zone: 'UTC' }).terms, terms), false)
  for (const zone of ['GMT', 'UTC-8', 'UTC+0', null, '']) {
    assert.equal(validStatement(receipt({ zone })), false)
  }
})
test('账单种类、币种、钱包、日期与邮箱通知方式均需匹配', () => {
  const correct = { ...terms, zone: 'UTC' }
  assert.ok(matchesTerms(receipt({ zone: 'UTC' }).terms, correct))
  for (const diff of [
    { asset: 'BTC' },
    { account: null },
    { account: 'spot' },
    { startDate: '2024-03-01' },
    { endDate: '2024-03-02' },
    { notifyEmail: true },
    { kind: 'trades' }
  ]) {
    assert.equal(matchesTerms({ ...correct, ...diff }, correct), false)
  }
})
test('导出预览不会把其他日期的文件当成当前回执', () => {
  const file = receipt({ zone: 'UTC' })
  for (const diff of [
    { filename: 'other.csv' },
    { terms: { ...file.terms, startDate: '2024-02-28' } },
    { bytes: '0' },
    { state: 'incomplete' }
  ])
    assert.equal(validStatement({ ...file, ...diff }), false)
})
