import test from 'node:test'
import assert from 'node:assert/strict'
import {
  feedbackDraft,
  ratingTerms,
  scoreLabel,
  validFeedback,
  validFeedbackCase,
  feedbackAck
} from '../utils/c2cFeedback.js'
const id = 'a040b9cc-b694-46d5-b18c-f642ec7041af',
  ticket = '17c81852-1766-403d-b361-831535dd9fba'
const card = {
  id,
  anonymous: true,
  nickname: null,
  rating: 'positive',
  text: '',
  tags: [],
  reply: null,
  day: '2026-11-24'
}
test('a profile with no ratings has no percentage and mixed positive votes use both sides', () => {
  assert.equal(scoreLabel({ positive: 0, negative: 0 }), '暂无评价')
  assert.equal(scoreLabel({ positive: 2, negative: 1 }), '66.67% 好评')
  assert.equal(scoreLabel({ positive: 0, negative: 3 }), '0% 好评')
  for (const bad of [null, { positive: NaN, negative: 0 }, { positive: 0, negative: -1 }])
    assert.equal(scoreLabel(bad), '')
})
test('feedback submission validates optional tags, anonymity, unicode length and negative comment', () => {
  assert.equal(feedbackDraft().anonymous, true)
  assert.deepEqual(ratingTerms({ ...feedbackDraft(card), text: ' 很及时 ' }), {
    rating: 'positive',
    text: '很及时',
    anonymous: true,
    tags: []
  })
  const d = {
    rating: 'negative',
    text: '核对前后交易经过花了较长时间',
    tags: ['terms'],
    anonymous: false
  }
  assert.equal(ratingTerms(d).text, d.text)
  for (const x of [
    { text: '短 评' },
    { text: '\t   ' },
    { tags: ['terms', 'terms'] },
    { tags: ['smooth'] },
    { text: '字'.repeat(501) },
    { anonymous: 1 }
  ])
    assert.throws(() => ratingTerms({ ...d, ...x }))
})
test('anonymous public rows never carry private author, order or review fields', () => {
  assert.ok(validFeedback(card))
  assert.ok(validFeedback({ ...card, anonymous: false, nickname: '公开昵称' }))
  for (const v of [
    { nickname: '原作者' },
    { author: id },
    { order: id },
    { ticket },
    { tags: ['slow_release'] },
    { expected: '12' }
  ])
    assert.equal(validFeedback({ ...card, ...v }), false)
  assert.ok(validFeedback({ ...card, expected: '9223372036854775807', state: 'visible' }, true))
})
test('evidence and command receipts bind the current account, revision, and case', () => {
  const c = {
    appeal: '3',
    feedback: id,
    state: 'open',
    ticket,
    text: '交易体验',
    reason: '申请说明',
    evidence: ['2', '7'],
    evidenceHead: '7'
  }
  assert.ok(validFeedbackCase(c))
  assert.equal(validFeedbackCase({ ...c, evidenceHead: '2' }), false)
  const a = {
    type: 'c2cFeedback',
    owner: 'customer',
    feedback: id,
    revision: '9007199254740994',
    action: 'appeal',
    ticket,
    commitment: 'a'.repeat(64)
  }
  assert.ok(feedbackAck(a, 'appeal', 'customer', id, '9007199254740993'))
  for (const v of [
    { owner: 'someone' },
    { ticket: null },
    { feedback: ticket },
    { revision: '9007199254740993' },
    { commitment: 'x' }
  ])
    assert.equal(feedbackAck({ ...a, ...v }, 'appeal', 'customer', id, '9007199254740993'), false)
})

test('the Android service runtime can publish, list and review without ES2022 built-ins', () => {
  const own = Object.hasOwn,
    at = Array.prototype.at
  try {
    Object.hasOwn = undefined
    Array.prototype.at = undefined
    assert.equal(ratingTerms(feedbackDraft(card)).rating, 'positive')
    assert.ok(validFeedback(card))
    assert.ok(
      validFeedbackCase({
        appeal: '2',
        feedback: id,
        ticket,
        state: 'open',
        text: '评价',
        reason: '复核',
        evidence: ['1'],
        evidenceHead: '1'
      })
    )
  } finally {
    Object.hasOwn = own
    Array.prototype.at = at
  }
})
