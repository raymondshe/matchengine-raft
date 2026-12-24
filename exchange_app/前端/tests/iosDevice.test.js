import assert from 'node:assert/strict'
import { createHash, randomUUID } from 'node:crypto'
import test from 'node:test'
import { iosDevice } from '../services/iosDevice.js'
import { nativeDevice } from '../services/deviceProof.js'

const digest = value => createHash('sha256').update(value).digest('hex')
const session = () => randomUUID() + randomUUID()
function fixture() {
  const items = new Map(), keychain = new Map()
  const storage = {
    getStorageSync: key => items.get(key),
    setStorageSync: (key, value) => items.set(key, value),
    removeStorageSync: key => items.delete(key)
  }
  const native = {
    readDeviceSession: scope => keychain.get(scope) || '',
    writeDeviceSession(scope, value) { keychain.set(scope, value); return true },
    deleteDeviceSession(scope, expected) {
      return keychain.get(scope) === expected && keychain.delete(scope)
    }
  }
  const client = base => iosDevice(base, native, storage, path => '/selected/' + path)
  return { items, keychain, native, storage, client }
}

test('iOS restart selects only the matching Keychain token for this backend', () => {
  const { items, keychain, client } = fixture()
  const a = client('a'), b = client('b'), token = session(), other = session()
  a.save(token)
  b.save(other)
  assert.deepEqual([...items.values()], [digest(token), digest(other)])
  assert.equal(client('a').restore(), token)
  assert.equal(client('b').restore(), other)
  keychain.set(digest('a'), other)
  assert.equal(a.restore(), '')
})

test('iOS locked storage, failed writes and delayed logout never select another session', () => {
  const { items, keychain, native, storage, client } = fixture()
  const a = client('a'), old = session(), current = session()
  a.save(old)
  a.save(current)
  assert.equal(a.clear(old), false)
  assert.equal(a.restore(), current)
  const read = native.readDeviceSession, remove = native.deleteDeviceSession
  native.readDeviceSession = () => null
  assert.throws(() => a.restore(), /解锁/)
  native.deleteDeviceSession = () => { throw Error('locked') }
  assert.equal(a.clear(current), true)
  assert.deepEqual([...items.values()], ['logout:' + digest(current)])
  assert.throws(() => a.restore(), /解锁/)
  native.readDeviceSession = read
  native.deleteDeviceSession = remove
  assert.equal(a.restore(), '')
  assert.equal(keychain.size, 0)
  native.deleteDeviceSession = () => true
  storage.setStorageSync = () => { throw Error('storage') }
  assert.throws(() => a.save(old), /存储/)
  assert.equal(items.size, 0)
})

test('finishing an interrupted iOS logout only erases the retired token', () => {
  const { client, native, keychain, items } = fixture()
  const device = client('a'), previous = session(), next = session()
  device.save(previous)
  native.deleteDeviceSession = () => false
  device.clear(previous)
  keychain.set(digest('a'), next)
  assert.equal(client('a').restore(), '')
  assert.equal(keychain.get(digest('a')), next)
  assert.equal(items.size, 0)
})

test('App requests need a recognized system signer and hash the selected original', () => {
  const { native, client } = fixture()
  const apple = client('a'), device = nativeDevice('a', apple)
  const photo = digest('image bytes')
  native.selectedImageHash = path => path === '/selected/picture' ? photo : null
  native.publicDeviceKey = () => null
  try {
    globalThis.plus = { os: { name: 'iOS' } }
    assert.throws(() => device.publicKey(), /钥匙串/)
    assert.equal(device.imageHash('picture'), photo)
    assert.throws(() => device.imageHash('missing'), /重新选择/)
    globalThis.plus.os.name = 'unknown'
    assert.throws(() => device.publicKey(), /安全组件/)
  } finally { delete globalThis.plus }
})
