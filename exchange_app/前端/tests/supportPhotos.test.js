import test from 'node:test'
import { maskBox, jpegPayload } from '../../shared/security/photo-mask.js'
import assert from 'node:assert/strict'
import {
  photoRequests,
  thumbnail,
  photoCaption,
  fitPhoto,
  fullPhoto,
  photoPath
} from '../../shared/security/support-photos.js'
const id = '9007199254740993',
  owner = 'owner',
  ticket = 'ticket',
  operation = '01234-ab765432',
  jpeg = '/9j/QUJD'
const image = { id, expires: 2592123, width: 640, height: 360, preview: jpeg, state: 'available' }
const m = { body: '[图片]', cursor: id, created: 123, image }
const file = { ...image, owner, ticket, mime: 'image/jpeg', base64: jpeg }
const at = 123000,
  ack = { id, owner, ticket, operation, status: 'posted' }
function storage() {
  let value
  return {
    get: () => value,
    set: (k) => {
      value = k
    },
    remove: () => {
      value = undefined
    }
  }
}
test('message preview is scoped to a string cursor and lifetime, with no arbitrary URLs', () => {
  assert.equal(thumbnail(m, at), 'data:image/jpeg;base64,' + jpeg)
  assert.equal(thumbnail({ ...m, cursor: Number(id) }, at), '')
  assert.equal(thumbnail({ ...m, body: '[图片] 更多' }, at), '')
  for (const update of [
    { id: '9007199254740992' },
    { width: 9999 },
    { expires: 1 },
    { height: 0 },
    { state: 'expired' },
    { preview: 'https://test.invalid/image.jpg' },
    { preview: 'data:image/svg+xml,test' },
    { preview: jpeg + 'AAAA'.repeat(8192) }
  ])
    assert.equal(thumbnail({ ...m, image: { ...image, ...update } }, at), '')
  assert.equal(thumbnail(m, image.expires * 1000), '')
  assert.equal(photoCaption(m, image.expires * 1000), '图片已过期')
  assert.equal(photoPath('x/y'), '/tickets/x%2Fy/images')
})
test('full images require the same reader, ticket, dimensions and receipt', () => {
  assert.equal(fullPhoto(file, owner, ticket, m, at), 'data:image/jpeg;base64,' + jpeg)
  for (const update of [
    { id: '8' },
    { owner: 'staff' },
    { ticket: 'unrelated' },
    { height: 110 },
    { expires: 3 },
    { mime: 'image/png' },
    { base64: 'file:///a' },
    { base64: '/9j/' + 'AAAA'.repeat(350000) }
  ])
    assert.throws(() => fullPhoto({ ...file, ...update }, owner, ticket, m, at))
  assert.throws(() => fullPhoto(file, owner, ticket, m, image.expires * 1000))
})
test('fit and zoom retain the original aspect ratio for receipts and wide charts', () => {
  assert.deepEqual(fitPhoto(720, 1440, 320, 480), { width: 240, height: 480 })
  assert.deepEqual(fitPhoto(1600, 400, 320, 480, 3), { width: 960, height: 240 })
  assert.deepEqual(fitPhoto(64, 16, 320, 480), { width: 64, height: 16 })
})
test('a dropped acknowledgement stores only its request number and never transmits a second image', async () => {
  const cache = storage(),
    client = photoRequests(owner, ticket, cache)
  let attempts = 0
  const send = async () => {
    attempts++
    throw Error('offline')
  }
  await assert.rejects(() => client.post(operation, send))
  await assert.rejects(() => client.post(operation + 'b', send))
  assert.equal(cache.get(), operation)
  const restored = photoRequests(owner, ticket, cache)
  for (const change of [
    { ticket: 'other' },
    { owner: 'other' },
    { operation: 'other' },
    { id: 123 },
    { status: 'rejected' }
  ]) {
    await assert.rejects(() => restored.resolve(async () => ({ ...ack, ...change })))
    assert.equal(restored.pending(), operation)
  }
  assert.equal(await restored.resolve(async () => ack), id)
  assert.equal(restored.pending(), '')
  assert.equal(attempts, 1)
})
test('uncertain responses need a fence, rejected files can be selected again', async () => {
  const client = photoRequests(owner, ticket, storage())
  for (const status of [401, 403, 413, 422, 429]) {
    await assert.rejects(() =>
      client.post(operation, async () => {
        throw Object.assign(Error('rejected'), { status })
      })
    )
    assert.equal(client.pending(), '')
  }
  for (const status of [408, 409, 500, 503]) {
    await assert.rejects(() =>
      client.post(operation, async () => {
        throw Object.assign(Error('uncertain'), { status })
      })
    )
    assert.equal(client.pending(), operation)
    assert.equal(await client.resolve(async () => ({ ...ack, id: null, status: 'abandoned' })), null)
    assert.equal(client.pending(), '')
  }
})
test('failure to persist stops upload, and an old response never clears a newer operation', async () => {
  const store = storage()
  const client = photoRequests(owner, ticket, { ...store, set: () => {} })
  let sent = false
  await assert.rejects(() =>
    client.post(operation, async () => {
      sent = true
      return ack
    })
  )
  assert.equal(sent, false)
  const other = photoRequests(owner, ticket, store)
  await other.post(operation, async () => {
    store.set(operation + '-b')
    return ack
  })
  assert.equal(other.pending(), operation + '-b')
})
test('mask geometry handles reverse drags, pixel rounding and clipping without gaps', () => {
  const screen = { left: 10, top: 25, width: 200, height: 300 }
  const a = { x: 30, y: 55 },
    b = { x: 80, y: 85 }
  assert.deepEqual(maskBox(a, b, screen, 400, 600), [37, 57, 106, 66])
  assert.deepEqual(maskBox(b, a, screen, 400, 600), [37, 57, 106, 66])
  assert.deepEqual(maskBox(a, { x: -10, y: -40 }, screen, 400, 600), [0, 0, 43, 63])
  assert.deepEqual(maskBox({ x: 50, y: 40 }, { x: 900, y: 1000 }, screen, 400, 600), [77, 27, 323, 573])
  assert.equal(maskBox(a, { x: NaN, y: 80 }, screen, 400, 600), null)
  assert.equal(maskBox(a, b, { ...screen, width: 0 }, 400, 600), null)
})
test('the mask export must be a newly rendered local JPEG payload', () => {
  const p = 'data:image/jpeg;base64,'
  assert.equal(jpegPayload(p + jpeg), jpeg)
  for (const s of [
    'blob:https://example.invalid/aaa',
    'data:image/svg+xml,x',
    p,
    p + 'xxxx',
    p + jpeg + '!',
    p + jpeg + 'AAAA'.repeat(1400000)
  ])
    assert.throws(() => jpegPayload(s))
})
