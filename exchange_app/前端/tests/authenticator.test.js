import test from 'node:test'
import assert from 'node:assert/strict'
import { validAuthenticatorCode, validAuthenticatorSetup, readableRecoveryKey, revokeAuthenticator } from '../../shared/security/authenticator.js'

test('six-digit codes preserve initial zeros on both clients', () => {
  assert.equal(validAuthenticatorCode('000019'), true)
  for (const value of [19, '19', '0000019', '１２３４５６', '123 45']) assert.equal(validAuthenticatorCode(value), false)
  assert.equal(readableRecoveryKey('ABCD'.repeat(8)), Array(8).fill('ABCD').join('-'))
})

test('a setup response belongs to the active account and has a live, complete enrollment', () => {
  const info = {
    owner: 'customer', enrollment: '83f44aff-4eac-4169-873c-5acd59720560', expires: 601,
    setupKey: 'A'.repeat(32), recoveryKey: 'B'.repeat(32), qr: 'iVBORw0KGgoAAAANSUhEUgAAAAE='
  }
  assert.equal(validAuthenticatorSetup(info, 'customer', 600), true)
  assert.equal(validAuthenticatorSetup(info, 'staff', 600), false)
  assert.equal(validAuthenticatorSetup(info, 'customer', 601), false)
  for (const change of [{ enrollment: '-'.repeat(36) }, { setupKey: info.recoveryKey }, { recoveryKey: '' }, { qr: 'B'.repeat(28) }]) {
    assert.equal(validAuthenticatorSetup({ ...info, ...change }, 'customer', 600), false)
  }
})

test('a lost removal or recovery response can be read without resending recovery secrets', async () => {
  for (const action of ['remove', 'reset']) {
    const data = { email: 'qa@example.test', challenge: 'mail', code: '11111111', password: 'temporary', recoveryKey: 'private', authenticatorCode: '000019' }
    const calls = []
    const receipt = { enabled: false }
    const response = await revokeAuthenticator(action, data, async (path, body) => {
      calls.push({ path, body })
      if (calls.length === 1) throw Object.assign(Error('response unavailable'), { status: 401 })
      return receipt
    })
    assert.deepEqual(response, receipt)
    assert.deepEqual(calls, [
      { path: '/auth/authenticator/' + action, body: data },
      { path: '/auth/authenticator/receipt', body: { email: data.email, challenge: data.challenge, code: data.code, purpose: 'authenticator_' + action } }
    ])
  }
})

test('failed authorization returns the action error without another request', async () => {
  let submissions = 0
  const rejected = Object.assign(Error('verification failed'), { status: 422 })
  await assert.rejects(revokeAuthenticator('reset', {}, async () => { submissions++; throw rejected }), error => error === rejected)
  assert.equal(submissions, 1)
})
