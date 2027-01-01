import assert from 'node:assert/strict'
import { generateKeyPairSync, sign, verify } from 'node:crypto'
import test from 'node:test'
import { derSignature, protectedSession } from '../../shared/security/browser-device.js'
import { createRequestSigner } from '../../shared/security/request-proof.js'

test('browser P-256 signatures convert to the DER format used by the platform', () => {
  const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' })
  const content = Buffer.from('到账回执')
  const signature = sign('sha256', content, { key: privateKey, dsaEncoding: 'ieee-p1363' })
  assert.ok(verify('sha256', content, publicKey, derSignature(signature)))
  const leading = new Uint8Array(64)
  leading[31] = 128
  leading[63] = 1
  assert.deepEqual([...derSignature(leading)], [48, 7, 2, 2, 0, 128, 2, 1, 1])
  assert.throws(() => derSignature(new Uint8Array(63)))
})

test('overlapping first requests share batches and each uses its own challenge', async () => {
  let batches = 0
  const device = { publicKey: async () => 'public', sign: async () => 'signed' }
  const issue = async () => {
    const first = ++batches * 8
    await Promise.resolve()
    return { statusCode: 200, data: {
      lifetimeSeconds: 60, nonces: Array.from({ length: 8 }, (_, i) => (first + i).toString(16).padStart(48, '0'))
    } }
  }
  const signer = createRequestSigner(device, issue, value => String(value))
  const read = () => signer.headers('GET', '/me', 'session', '', '', '')
  const headers = await Promise.all(Array.from({ length: 18 }, read))
  assert.equal(batches, 3)
  assert.equal(new Set(headers.map(row => row['X-Device-Challenge'])).size, 18)
  signer.reset()
  await read()
  assert.equal(batches, 4)
})

test('a late restore, save or logout cannot replace another tab’s newer encrypted session', async () => {
  const entries = new Map()
  const storage = () => ({
    getItem: key => entries.get(key),
    setItem: (key, value) => entries.set(key, value),
    removeItem: key => entries.delete(key)
  })
  const slow = Promise.withResolvers(), seal = Promise.withResolvers()
  const first = protectedSession({ open: () => slow.promise, seal: () => seal.promise }, storage, 's')
  const second = protectedSession({ open: async value => value, seal: async value => value }, storage, 's')
  await second.save('one')
  const restoring = first.restore()
  await second.save('two')
  slow.resolve('one')
  assert.equal(await restoring, null)
  const saving = first.save('stale')
  await second.save('three')
  seal.resolve('stale')
  await assert.rejects(saving, /登录状态已变化/)
  assert.equal(first.clear(), false)
  assert.equal(await second.restore(), 'three')
  assert.equal(second.clear(), true)
  assert.equal(entries.size, 0)
})
