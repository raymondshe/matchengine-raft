import test from 'node:test'
import assert from 'node:assert/strict'
import { privatePending, pendingFingerprint } from '../utils/pending.js'
test('旧版待重试记录迁移时保留操作号，持久化内容不含收款信息和客服消息', () => {
  const raw = JSON.stringify(['testing', { kind: 'message', body: '隔离测试私密内容' }])
  const migrated = privatePending({ [raw]: 'replay-nonce' })
  assert.deepEqual(migrated, { [pendingFingerprint(raw)]: 'replay-nonce' })
  assert.deepEqual(privatePending(migrated), migrated)
  assert.equal(JSON.stringify(migrated).includes('私密'), false)
})
