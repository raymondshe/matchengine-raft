import assert from 'node:assert/strict'
import test from 'node:test'

function storage() {
  const values = new Map()
  return {
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, String(value)),
    removeItem: key => values.delete(key)
  }
}

Object.defineProperty(globalThis, 'sessionStorage', {value: storage(), configurable: true})
Object.defineProperty(globalThis, 'localStorage', {value: storage(), configurable: true})
Object.defineProperty(globalThis, 'location', {value: new URL('http://192.168.1.8:9386/staff/'), configurable: true})
const {api, session, setToken} = await import('../../客服管理端/api.js')
function localHealth() {
  return Response.json({ service: 'exchange', status: 'ok', mode: 'platform',
    testLoginScope: 'a'.repeat(64), deviceSignatureRequired: false })
}

test('正式账本通过内网地址打开时，工作台仅查询公开状态', async t => {
  const requests = []
  const events = []
  const previousDispatch = globalThis.dispatchEvent
  globalThis.dispatchEvent = event => events.push(event.type)
  t.after(() => { globalThis.dispatchEvent = previousDispatch })
  setToken('old-lan-session')
  localStorage.setItem('exchange.staff.device.v1', 'a'.repeat(64))
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    requests.push([url, options.headers])
    return Response.json({mode: 'platform', deviceSignatureRequired: true})
  })
  await assert.rejects(api('/login', 'POST', {email: 'a@example.test', password: 'unused'}), /HTTPS/)
  assert.equal(requests.length, 1)
  assert.ok(requests[0][0].endsWith('/health'))
  assert.deepEqual(requests[0][1], {})
  assert.equal(session(), '')
  assert.equal(localStorage.getItem('exchange.staff.device.v1'), null)
  assert.deepEqual(events, ['staff-logout'])
})

test('换机后迟到的旧会话成功回包与认证失败都不能影响新工作台', async t => {
  const events = []
  const previousDispatch = globalThis.dispatchEvent
  globalThis.dispatchEvent = event => events.push(event.type)
  t.after(() => { globalThis.dispatchEvent = previousDispatch })
  for (const status of [200, 401]) {
    setToken('desk-old')
    const response = Promise.withResolvers()
    const sent = Promise.withResolvers()
    t.mock.method(globalThis, 'fetch', async url => {
      if (url.endsWith('/health')) return localHealth()
      sent.resolve()
      return response.promise
    })
    const pending = api('/staff/ledger/audit')
    await sent.promise
    setToken('desk-new')
    response.resolve(Response.json({private: '旧账本资料'}, {status}))
    await assert.rejects(pending, /工作台会话已切换/)
    assert.equal(session(), 'desk-new')
    assert.deepEqual(events, [])
    t.mock.restoreAll()
  }
})

test('原会话失效时通知所有工作台窗口并移除未完成操作', async t => {
  const events = []
  const previousDispatch = globalThis.dispatchEvent
  globalThis.dispatchEvent = event => events.push(event.type)
  t.after(() => { globalThis.dispatchEvent = previousDispatch })
  setToken('desk-check')
  sessionStorage.setItem('exchange.staff.pending', '{"sha256:sample":"original-nonce"}')
  t.mock.method(globalThis, 'fetch', async url => url.endsWith('/health') ? localHealth() : Response.json({error: '设备已更换'}, {status: 401}))
  await assert.rejects(api('/auth/session'), e => e.status === 401)
  assert.equal(session(), '')
  assert.equal(sessionStorage.getItem('exchange.staff.pending'), null)
  assert.deepEqual(events, ['staff-logout'])
})

test('同一工作台保留待确认操作，切换账号时清除旧操作', () => {
  const key = 'exchange.staff.pending'
  const pending = '{"sha256:sample":"original-nonce"}'
  setToken('desk-first')
  sessionStorage.setItem(key, pending)
  setToken('desk-first')
  assert.equal(sessionStorage.getItem(key), pending)
  setToken('desk-second')
  assert.equal(sessionStorage.getItem(key), null)
})
