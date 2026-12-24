import assert from 'node:assert/strict'
import test from 'node:test'
import { authenticationRetry, secondsRemaining } from '../utils/authRetry.js'

test('登录等待仅使用服务端的认证限额响应', () => {
  const body = { code:'AUTH_RETRY_LATER', retryAfterMs:42850, retryAtMs:1732118400000 }
  assert.deepEqual(authenticationRetry(429,body), {wait:42850, at:1732118400000})
  assert.equal(authenticationRetry(503,body), null)
  assert.equal(authenticationRetry(429,{...body,code:'TRADE_QUEUE_BUSY'}), null)
  assert.equal(authenticationRetry(429,{...body,retryAfterMs:-5}), null)
  assert.equal(authenticationRetry(429,{...body,retryAtMs:'tomorrow'}), null)
})

test('倒计时按相对时长运行，挂起后按真实经过时间恢复', () => {
  const wait=authenticationRetry(429,{code:'AUTH_RETRY_LATER',retryAfterMs:45000,retryAtMs:3650000})
  const deviceNow=7000000
  const deadline=deviceNow+wait.wait
  assert.equal(secondsRemaining(deadline, deviceNow),45)
  assert.equal(secondsRemaining(deadline, deadline-1),1)
  assert.equal(secondsRemaining(deadline, deadline),0)
  assert.equal(secondsRemaining(deadline, deadline+30000),0)
})
