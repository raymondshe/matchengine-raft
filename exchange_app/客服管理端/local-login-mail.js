// Only accept the local Rust mailer's plain-text login envelope selected by
// the operator. The server still verifies the code, expiry and signed device.
const actions = { device: '授权更换登录设备', migrate: '绑定登录邮箱' }
const uuid = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/

export function canUseLocalLetter(host, purpose, reply) {
  return (
    ['127.0.0.1', 'localhost', '[::1]'].includes(host) &&
    Object.hasOwn(actions, purpose) &&
    reply?.delivery === 'local-mailbox' &&
    typeof reply.challenge === 'string' &&
    uuid.test(reply.challenge)
  )
}

export async function localLoginCode(file, { host, purpose, reply, email }) {
  if (
    !canUseLocalLetter(host, purpose, reply) ||
    file?.name !== reply.challenge + '.eml' ||
    !Number.isSafeInteger(file.size) ||
    file.size < 1 ||
    file.size > 8192
  )
    return ''
  const content = (await file.text()).replaceAll('\r\n', '\n')
  const [header, ...parts] = content.split('\n\n')
  const expected = [
    'From: no-reply@exchange.invalid',
    'To: ' + email.trim().toLowerCase(),
    'Subject: Device verification',
    'Message-ID: <' + reply.challenge + '@notify.exchange.invalid>',
    'MIME-Version: 1.0',
    'Content-Type: text/plain; charset=UTF-8',
    'Content-Transfer-Encoding: 8bit'
  ]
  if (header !== expected.join('\n')) return ''
  if (/^交易所 Pro · 邮件防钓鱼码 [a-zA-Z0-9_]{6,8}$/.test(parts[0])) parts.shift()
  if (
    parts.length !== 3 ||
    parts[0] !== '你正在' + actions[purpose] + '。' ||
    !parts[2].startsWith('验证码在 10 分钟内仅可使用一次') ||
    content.split('验证码 ').length !== 2
  )
    return ''
  return /^验证码 (\d{8})$/.exec(parts[1])?.[1] || ''
}
