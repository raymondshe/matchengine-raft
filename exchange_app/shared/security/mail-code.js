export const mailCodeRules = '6 至 8 位，使用大写字母、小写字母、数字、下划线中的至少三类。'

export function validMailCode(value) {
  return typeof value === 'string' && /^[A-Za-z0-9_]{6,8}$/.test(value) &&
    [/[A-Z]/, /[a-z]/, /[0-9]/, /_/].filter(group => group.test(value)).length >= 3
}

export function validMailCodeStatus(status) {
  return Number.isSafeInteger(status?.revision) && status.revision >= 0 &&
    (status.revision === 0
      ? status.enabled === false && status.changedMs === null
      : status.enabled === true && Number.isSafeInteger(status.changedMs) && status.changedMs > 0)
}

function checkedReceipt(item, owner, operation, revision) {
  if (!item || item.owner !== owner || item.operation !== operation || !validMailCodeStatus(item.mailCode) ||
      !item.mailCode.enabled || (revision !== undefined && item.mailCode.revision !== revision + 1))
    throw Error('回执与本次防钓鱼码设置不符，请刷新账户安全页')
  return item
}

export async function mailCodeReceipt(request, owner, operation, revision) {
  const r = await request('/auth/mail-code/receipt', 'POST', {}, operation)
  if (r?.owner !== owner || r.operation !== operation) throw Error('防钓鱼码回执与当前账户不符')
  return r.item === null ? null : checkedReceipt(r.item, owner, operation, revision)
}

export async function beginMailCode(request, owner, terms, operation) {
  if (!validMailCode(terms.newCode)) throw Error(mailCodeRules)
  const r = await request('/auth/mail-code/challenge', 'POST', terms, operation)
  if (r?.item) return { item: checkedReceipt(r.item, owner, operation, terms.revision) }
  if (r?.owner !== owner || r.operation !== operation || r.revision !== terms.revision ||
      !/^[a-f0-9-]{36}$/.test(r.challenge) || typeof r.authenticatorRequired !== 'boolean' ||
      ![r.serverNow, r.resendAt, r.expires].every(Number.isSafeInteger) || r.expires <= r.serverNow)
    throw Error('验证邮件回执与本次设置不符')
  return r
}

export async function finishMailCode(request, owner, terms, operation, proof, emailCode, otp) {
  if (!/^[0-9]{8}$/.test(emailCode)) throw Error('请输入本次邮件中的 8 位验证码')
  if (proof.authenticatorRequired && !/^[0-9]{6}$/.test(otp)) throw Error('请输入验证器当前的 6 位动态码')
  const data = { terms, challenge: proof.challenge, code: emailCode }
  if (otp) data.authenticatorCode = otp
  try {
    const r = await request('/auth/mail-code/confirm', 'POST', data, operation)
    return checkedReceipt(r, owner, operation, terms.revision)
  } catch (e) {
    if (e.status && e.status < 500) throw e
    // Recover an accepted change after a lost response using only its opaque operation ID.
    const saved = await mailCodeReceipt(request, owner, operation, terms.revision).catch(() => null)
    if (saved) return saved
    throw e
  }
}
