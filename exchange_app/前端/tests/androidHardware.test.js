import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import test from 'node:test'
import { createRequestSigner, proofText } from '../../shared/security/request-proof.js'
import { acceptHardware, beginHardware, hardwareMail, hardwareSignatures, pendingHardware } from '../services/androidKeyStore.js'

const digest = text => createHash('sha256').update(text).digest('hex')

test('the hardware and installation signers receive the exact same request transcript', async () => {
  const nonces = Array.from({ length: 8 }, (_, i) => i.toString(16).padStart(48, '0'))
  const issue = async () => ({ statusCode: 200, data: { lifetimeSeconds: 60, nonces } })
  const messages = []
  const device = { publicKey: () => 'current', sign: msg => { messages.push(msg); return 'primary' } }
  const body = digest('{"kind":"transfer"}')
  const args = ['POST', '/command', 'session', 'business-id', '', body]
  let headers = await createRequestSigner(device, issue, digest).headers(...args)
  assert.equal(headers['X-Device-Hardware-Signature'], undefined)
  device.hardwareSignatures = msg => { messages.push(msg); return ['active', 'pending'] }
  headers = await createRequestSigner(device, issue, digest).headers(...args)
  assert.equal(headers['X-Device-Hardware-Signature'], 'active,pending')
  const message = proofText(digest, nonces.at(-1), ...args)
  assert.deepEqual(messages, [message, message, message])
  device.hardwareSignatures = () => []
  assert.equal((await createRequestSigner(device, issue, digest).headers(...args))['X-Device-Hardware-Signature'], undefined)
})

test('a restarted Android app reconciles a committed rotation before creating another key', t => {
  const base = 'https://exchange.test/api', owner = 'customer', slot = 'exchange.android.hardware.v1.' + base
  const records = new Map(), deleted = []
  const previousUni = globalThis.uni, previousPlus = globalThis.plus
  globalThis.uni = { getStorageSync: k => structuredClone(records.get(k)), setStorageSync: (k, v) => records.set(k, structuredClone(v)) }
  globalThis.plus = { android: { invoke: (_obj, method, key) => {
    if (method === 'getInstance') return {}
    if (method === 'deleteEntry') deleted.push(key)
  } } }
  t.after(() => { globalThis.uni = previousUni; globalThis.plus = previousPlus })
  const old = { nonce: '01'.repeat(32), keyHash: '11'.repeat(32) }
  const candidate = { owner, nonce: '02'.repeat(32), keyHash: '22'.repeat(32), expires: 2000000000 }
  records.set(slot, { pending: candidate })
  const bridge = t.mock.method(globalThis.plus.android, 'invoke')
  assert.deepEqual(hardwareSignatures(base, 'request'), [])
  assert.equal(bridge.mock.callCount(), 0)
  records.set(slot, { active: old, pending: candidate })
  assert.equal(pendingHardware(base, 'other-user'), null)
  assert.equal(pendingHardware('https://another.test/api', owner), null)
  assert.throws(() => hardwareMail(base, owner, old.nonce, { challenge: 'mail' }), /进度/)
  hardwareMail(base, owner, candidate.nonce, { challenge: 'mail' })
  assert.equal(pendingHardware(base, owner).challenge, 'mail')
  acceptHardware(base, old.keyHash)
  assert.equal(records.get(slot).pending.nonce, candidate.nonce)
  const next = { owner, nonce: '03'.repeat(32), expires: candidate.expires, activeKeyHash: candidate.keyHash }
  beginHardware(base, owner, next)
  assert.equal(records.get(slot).active.keyHash, candidate.keyHash)
  assert.equal(records.get(slot).pending.nonce, next.nonce)
  assert.deepEqual(deleted, ['exchange.pro.hardware.v1.' + digest(base) + '.' + old.nonce])
  assert.throws(() => beginHardware(base, owner, { ...next, activeKeyHash: old.keyHash }), /未找到/)
  assert.throws(() => beginHardware(base, 'other-user', next), /挑战无效/)
  assert.equal(pendingHardware(base, owner).nonce, next.nonce)
})
