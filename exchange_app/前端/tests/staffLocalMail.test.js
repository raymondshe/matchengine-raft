import test from 'node:test'
import assert from 'node:assert/strict'
import { canUseLocalLetter, localLoginCode } from '../../客服管理端/local-login-mail.js'

const challenge = 'c542e24e-ccde-4556-8f03-88b4308ed23b'
const reply = { challenge, delivery: 'local-mailbox' }
const ctx = { reply, purpose: 'device', host: '127.0.0.1', email: 'Dev@staff.test' }
const file = (body) => new File([body], challenge + '.eml', { type: 'message/rfc822' })
const body = [
  'From: no-reply@exchange.invalid',
  'To: dev@staff.test',
  'Subject: Device verification',
  'Message-ID: <' + challenge + '@notify.exchange.invalid>',
  'MIME-Version: 1.0',
  'Content-Type: text/plain; charset=UTF-8',
  'Content-Transfer-Encoding: 8bit',
  '',
  '你正在授权更换登录设备。',
  '',
  '验证码 00012345',
  '',
  '验证码在 10 分钟内仅可使用一次，只适用于发起申请的设备。未发起此操作时请忽略此邮件。',
  ''
].join('\r\n')

test('本地邮件选择限于回环地址上的开发信箱登录和首次绑定', () => {
  for (const h of ['127.0.0.1', '[::1]', 'localhost'])
    for (const p of ['device', 'migrate']) assert.ok(canUseLocalLetter(h, p, reply))
  for (const h of ['192.168.1.3', 'localhost.example', '127.0.0.1.example', 'exchange.test'])
    assert.equal(canUseLocalLetter(h, 'device', reply), false)
  for (const op of ['password', 'recover', 'authenticator_reset', 'disable', 'register', 'toString'])
    assert.equal(canUseLocalLetter('localhost', op, reply), false)
  for (const bad of [{ delivery: 'smtp' }, { challenge: 'bad' }])
    assert.equal(canUseLocalLetter('localhost', 'device', { ...reply, ...bad }), false)
})
test('8 位验证码保留开头的 0，带防钓鱼码的邮件和首次绑定也能识别', async () => {
  assert.equal(await localLoginCode(file(body), ctx), '00012345')
  assert.equal(
    await localLoginCode(file(body.replace('你正在', '交易所 Pro · 邮件防钓鱼码 Aa1_29\r\n\r\n你正在')), ctx),
    '00012345'
  )
  assert.equal(
    await localLoginCode(file(body.replace('授权更换登录设备', '绑定登录邮箱')), {
      ...ctx,
      purpose: 'migrate'
    }),
    '00012345'
  )
})
test('重发后不接受旧邮件，大文件、不同文件名和其他用途在读取前被拒绝', async () => {
  const noRead = { name: challenge + '.eml', size: 4096, text: () => assert.fail('不应读取此文件') }
  for (const diff of [{ size: 9000 }, { name: 'other.eml' }, { size: 0 }])
    assert.equal(await localLoginCode({ ...noRead, ...diff }, ctx), '')
  assert.equal(
    await localLoginCode(noRead, { ...ctx, reply: { ...reply, challenge: challenge.replace('c54', 'a19') } }),
    ''
  )
  assert.equal(await localLoginCode(noRead, { ...ctx, purpose: 'recover' }), '')
})
test('仅用本次申请对应的原始邮件填入验证码，拒绝不符的地址、操作、编号、格式和多码', async () => {
  for (const [a, b] of [
    ['dev@', 'someone@'],
    ['From:', 'X:'],
    ['Device verification', 'Withdrawal verification'],
    [challenge, 'wrong'],
    ['text/plain', 'text/html'],
    ['授权更换登录设备', '重置密码并更换登录设备'],
    ['00012345', '0001234'],
    ['00012345', '000123456'],
    ['00012345', '00012345\n验证码 99999999'],
    ['仅可', '验证码 99999999 仅可']
  ]) {
    assert.equal(await localLoginCode(file(body.replace(a, b)), ctx), '')
  }
})
