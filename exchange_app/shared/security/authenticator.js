export function validAuthenticatorCode(value) {
  return typeof value === 'string' && /^[0-9]{6}$/.test(value)
}

export function validAuthenticatorSetup(value, owner, now = Math.floor(Date.now() / 1000)) {
  return typeof owner === 'string' && owner.length > 0 && value?.owner === owner &&
    typeof value.enrollment === 'string' && /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(value.enrollment) &&
    [value.setupKey, value.recoveryKey].every(k => typeof k === 'string' && /^[A-Z2-7]{32}$/.test(k)) &&
    value.setupKey !== value.recoveryKey && Number.isSafeInteger(value.expires) && value.expires > now &&
    typeof value.qr === 'string' && value.qr.length > 20 && value.qr.length < 100000 &&
    value.qr.startsWith('iVBORw0KGgo') && /^[A-Za-z0-9+/]+={0,2}$/.test(value.qr)
}

export function readableRecoveryKey(key) {
  return key.match(/.{1,4}/g).join('-')
}

export async function revokeAuthenticator(action, data, post) {
  if (!['remove','reset'].includes(action)) throw Error('验证器操作无效')
  try {
    return await post('/auth/authenticator/'+action,data)
  } catch (error) {
    if (error.status && error.status<500 && error.status!==401) throw error
    const {email,challenge,code}=data
    try { return await post('/auth/authenticator/receipt',{email,challenge,code,purpose:'authenticator_'+action}) }
    catch { throw error }
  }
}
