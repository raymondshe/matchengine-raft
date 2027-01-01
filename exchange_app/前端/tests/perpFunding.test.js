import { test } from 'node:test'
import assert from 'node:assert/strict'
import {
  validFundingPayment,
  validFundingQuote,
  fundingCountdown,
  signedFunding
} from '../utils/perpFunding.js'
const bill = {
  ref: 'PF-1-lot',
  contract: 'lot',
  symbol: 'BTC',
  side: 'short',
  direction: 'pay',
  endsMs: 28800000,
  quantity: '0.01',
  mark: '54000',
  ratePercent: '-0.75',
  expected: '4.05',
  paid: '3',
  shortfall: '1.05',
  income: '-3',
  fromFree: '0',
  fromMargin: '3'
}
test('funding statements preserve signed direction, collateral and uncollected atoms', () => {
  assert.ok(validFundingPayment(bill, 'BTC'))
  const recipient = { ...bill, side: 'long', direction: 'receive', income: '3' }
  delete recipient.fromFree
  delete recipient.fromMargin
  assert.ok(validFundingPayment(recipient, 'BTC'))
  for (const edit of [
    { side: 'long' },
    { direction: 'receive' },
    { fromFree: '0.00000001' },
    { shortfall: '1.04' },
    { income: '3' },
    { ratePercent: '0' },
    { symbol: 'ETH' }
  ])
    assert.equal(validFundingPayment({ ...bill, ...edit }, 'BTC'), false)
  assert.ok(
    validFundingPayment({
      ...bill,
      ratePercent: '0',
      direction: 'flat',
      expected: '0',
      paid: '0',
      shortfall: '0',
      income: '0',
      fromMargin: '0'
    })
  )
})
test('estimates cannot follow the previous symbol or masquerade as a current rate without depth', () => {
  const q = {
    symbol: 'BTC',
    endsMs: 28800000,
    serverMs: 1,
    quality: 'sampled',
    samples: 100,
    slots: 5760,
    required: 5184,
    impact: '2000',
    index: '60000',
    bid: '59990',
    ask: '60010',
    ratePercent: '0.01'
  }
  assert.ok(validFundingQuote(q, 'BTC'))
  assert.equal(validFundingQuote(q, 'ETH'), false)
  assert.equal(validFundingQuote({ ...q, quality: 'depth' }, 'BTC'), false)
  assert.ok(validFundingQuote({ ...q, quality: 'depth', ratePercent: null, ask: null }, 'BTC'))
  assert.equal(validFundingQuote({ ...q, samples: 5761 }, 'BTC'), false)
})
test('funding countdown and decimal signs stay clear at the settlement boundary', () => {
  assert.equal(fundingCountdown(28800001, 1), '08:00:00')
  assert.equal(fundingCountdown(28800000, 28799999), '00:00:01')
  assert.equal(fundingCountdown(28800000, 28800100), '00:00:00')
  assert.equal(fundingCountdown(null, 100), '—')
  assert.equal(signedFunding('0.00000001'), '+0.00000001')
  assert.equal(signedFunding('-0.05'), '-0.05')
  assert.equal(signedFunding('0'), '0')
})
