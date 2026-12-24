import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import test from 'node:test'
import { deviceBody, deviceMessage } from '../services/deviceProof.js'

const digest = value => createHash('sha256').update(value).digest('hex')

test('the signature covers the exact UTF-8 JSON and binary bytes sent to Rust', () => {
  const data = { memo: '资金账户 → 现货', quantity: '0.025' }
  const json = deviceBody('POST', data)
  assert.equal(json.body, JSON.stringify(data))
  assert.equal(json.hash, digest(Buffer.from(json.body, 'utf8')))
  assert.equal(json.contentType, 'application/json')
  const bytes = new Uint8Array([0, 1, 127, 200, 255])
  const binary = deviceBody('POST', bytes.buffer)
  assert.strictEqual(binary.body, bytes.buffer)
  assert.equal(binary.hash, digest(bytes))
  assert.equal(binary.contentType, 'application/octet-stream')
})

test('reads sign an empty body and an empty JSON command signs its braces', () => {
  for (const method of ['GET', 'HEAD']) {
    const read = deviceBody(method, { unused: 'test' })
    assert.equal(read.body, undefined)
    assert.equal(read.hash, digest(''))
  }
  assert.equal(deviceBody('POST').hash, digest('{}'))
})

test('the binding matches the Rust transcript for authenticated and public requests', () => {
  const body = digest('{"quantity":"1.00"}')
  const path = '/command?ledger=funding'
  const nonce = '12'.repeat(24)
  for (const [token, request, access] of [['session', 'transfer-1', 'receipt'], ['', '', '']]) {
    const message = deviceMessage(nonce, 'POST', path, token, request, access, body)
    assert.deepEqual(message.split('\n'), [
      'exchange-device-proof-v1', nonce, 'POST', path, digest(token ? 'Bearer ' + token : ''),
      digest(request), digest(access), body
    ])
  }
})


test('旧式安装凭据仅对明确标识的调试账本开放', async () => {
  const { allowsLocalInstallation } = await import('../../shared/security/request-proof.js')
  const debug = { service: 'exchange', status: 'ok', mode: 'platform', testLoginScope: 'a'.repeat(64) }
  assert.equal(allowsLocalInstallation(debug), true)
  assert.equal(allowsLocalInstallation({...debug, service:'another-app'}), false)
  assert.equal(allowsLocalInstallation({...debug, status:'offline'}), false)
  assert.equal(allowsLocalInstallation({...debug, testLoginScope:'', deviceSignatureRequired:false}), false)
  for (const marker of [true, 'true', null]) {
    assert.equal(allowsLocalInstallation({...debug, deviceSignatureRequired:marker}), false)
  }
  assert.equal(allowsLocalInstallation({...debug, mode:'btc-regtest', testLoginScope:'', deviceSignatureRequired:false}), true)
  assert.equal(allowsLocalInstallation(undefined), false)
})
