import test from 'node:test'
import assert from 'node:assert/strict'
import { ratingBody, returnBody, confirmationBody } from '../../shared/security/support-quality.js'

const q = { status: 'eligible', ticket: 'original', replySeq: '9007199254740994', agentName: '客服' }
const draft = { stars: 2, solved: false, requested: true, tag: 'answer', note: '  需要协助  ' }
const waiting = { ...q, status: 'waiting', room: null, note: '仅限本人和管理员' }
const callback = { ...waiting, status: 'contacted', room: 'return-chat' }

test('ratings use an exact reply cursor, a single optional tag and no identity supplied by the caller', () => {
  assert.deepEqual(ratingBody(q, { ...draft, owner: 'x', responder: 'x' }), {
    kind: 'support_rate',
    ticket: q.ticket,
    replySeq: q.replySeq,
    ...draft,
    note: '需要协助'
  })
  for (const change of [
    { stars: 0 },
    { stars: 1.5 },
    { stars: 6 },
    { stars: '2' },
    { tag: 'toString' },
    { solved: true },
    { requested: 1 },
    { solved: null },
    { note: '\0' },
    { note: '字'.repeat(301) }
  ]) {
    assert.throws(() => ratingBody(q, { ...draft, ...change }))
  }
  assert.equal(ratingBody(q, { ...draft, note: '🙂'.repeat(300) }).note.length, 600)
  assert.throws(() => ratingBody({ ...q, replySeq: 12 }, draft))
  assert.throws(() => ratingBody(waiting, draft))
})
test('admin callback sends only the explicit message to the requested room owner', () => {
  assert.deepEqual(returnBody(waiting, '  已核实 '), {
    kind: 'support_return',
    ticket: q.ticket,
    body: '已核实'
  })
  for (const msg of ['', '  ', 'a\0', '好'.repeat(1001)]) assert.throws(() => returnBody(waiting, msg))
  assert.throws(() => returnBody(callback, '消息'))
})
test('customer confirmation binds active callback and latest displayed cursor or a pending request', () => {
  assert.deepEqual(confirmationBody(waiting, q.ticket, '23', 'withdrawn'), {
    kind: 'support_confirm',
    ticket: q.ticket,
    action: 'withdrawn',
    room: null,
    last: null
  })
  const expected = {
    kind: 'support_confirm',
    ticket: q.ticket,
    room: callback.room,
    last: q.replySeq,
    action: 'confirmed'
  }
  assert.deepEqual(confirmationBody(callback, callback.room, q.replySeq, 'confirmed'), expected)
  for (const args of [
    [q, q.ticket, '1'],
    [waiting, 'unknown', '1'],
    [callback, q.ticket, '1'],
    [callback, callback.room, 11],
    [callback, callback.room, '02'],
    [{ ...callback, status: 'confirmed' }, callback.room, '2']
  ]) {
    assert.throws(() => confirmationBody(...args, 'confirmed'))
  }
  assert.throws(() => confirmationBody(callback, callback.room, '2', 'force'))
})
