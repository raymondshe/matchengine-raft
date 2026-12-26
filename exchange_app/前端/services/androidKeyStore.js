import sha256 from 'js-sha256'

export function appSystem() {
  // #ifdef APP-PLUS
  const platform =
    (typeof plus !== 'undefined' && plus.os?.name) ||
    (typeof uni !== 'undefined' && uni.getSystemInfoSync?.()?.platform)
  return String(platform || '').toLowerCase()
  // #endif
  return ''
}

const publicKeys = new Map()
const call = (object, method, ...args) => plus.android.invoke(object, method, ...args)
const make = (name, ...args) => plus.android.newObject(name, ...args)
const unbase64 = (s) => call('android.util.Base64', 'decode', s, 2)
const base64 = (bytes) => call('android.util.Base64', 'encodeToString', bytes, 2)
const canSignAndVerify = 4 | 8 // Android KeyProperties purposes
const canEncryptAndDecrypt = 1 | 2
const alias = (base, use) => 'exchange.pro.' + use + '.v1.' + sha256(base)
let store
function keyStore() {
  if (!store) {
    const opened = call('java.security.KeyStore', 'getInstance', 'AndroidKeyStore')
    call(opened, 'load', null)
    store = opened
  }
  return store
}
function ascii(text) {
  const bytes = new Uint8Array(text.length)
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i)
    if (code > 127) throw Error('设备签名资料编码无效')
    bytes[i] = code
  }
  return unbase64(uni.arrayBufferToBase64(bytes.buffer))
}
function ensureKey(name, signing, challenge) {
  const ks = keyStore()
  if (call(ks, 'containsAlias', name)) return ks
  const spec = make(
    'android.security.keystore.KeyGenParameterSpec$Builder',
    name,
    signing ? canSignAndVerify : canEncryptAndDecrypt
  )
  if (signing) {
    if (challenge) call(spec, 'setAttestationChallenge', challenge)
    call(
      spec,
      'setAlgorithmParameterSpec',
      make('java.security.spec.ECGenParameterSpec', 'secp256r1')
    )
    call(spec, 'setDigests', ['SHA-256'])
    const generator = call('java.security.KeyPairGenerator', 'getInstance', 'EC', 'AndroidKeyStore')
    call(generator, 'initialize', call(spec, 'build'))
    call(generator, 'generateKeyPair')
  } else {
    call(spec, 'setBlockModes', ['GCM'])
    call(spec, 'setEncryptionPaddings', ['NoPadding'])
    call(spec, 'setKeySize', 256)
    const generator = call('javax.crypto.KeyGenerator', 'getInstance', 'AES', 'AndroidKeyStore')
    call(generator, 'init', call(spec, 'build'))
    call(generator, 'generateKey')
  }
  return ks
}
export function publicDeviceKey(base) {
  if (publicKeys.has(base)) return publicKeys.get(base)
  const name = alias(base, 'sign'),
    ks = ensureKey(name, true)
  const cert = call(ks, 'getCertificate', name)
  const key = base64(call(call(cert, 'getPublicKey'), 'getEncoded'))
  if (typeof key !== 'string' || key.length !== 124) throw Error('无法读取本机设备公钥')
  publicKeys.set(base, key)
  return key
}
export function signDeviceRequest(base, message) {
  return signWith(alias(base, 'sign'), message)
}
function signWith(name, message) {
  const signer = call('java.security.Signature', 'getInstance', 'SHA256withECDSA')
  call(signer, 'initSign', call(keyStore(), 'getKey', name, null))
  call(signer, 'update', ascii(message))
  const result = base64(call(signer, 'sign'))
  if (typeof result !== 'string' || result.length < 12 || result.length > 96)
    throw Error('本机设备签名失败')
  return result
}

const hardwareSlot = base => 'exchange.android.hardware.v1.' + base
const nonceValid = value => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value)
function hardwareName(base, nonce) {
  if (!nonceValid(nonce)) throw Error('硬件密钥编号无效')
  return alias(base, 'hardware') + '.' + nonce
}
function hardwareState(base) {
  const saved = uni.getStorageSync(hardwareSlot(base))
  return saved && typeof saved === 'object' ? saved : {}
}
function writeHardware(base, value) {
  uni.setStorageSync(hardwareSlot(base), value)
  const saved = hardwareState(base)
  for (const slot of ['active', 'pending']) {
    for (const field of ['nonce', 'keyHash', 'owner', 'expires', 'challenge']) {
      if (saved[slot]?.[field] !== value[slot]?.[field]) throw Error('请允许保存本机硬件验证进度')
    }
  }
}
function discardKey(base, key) {
  if (nonceValid(key?.nonce)) call(keyStore(), 'deleteEntry', hardwareName(base, key.nonce))
}
export function hardwareSignatures(base, text) {
  const state = hardwareState(base)
  const signatures = []
  // A confirmation response can be lost after rotation commits. The server selects the active key.
  const candidate = state.pending?.challenge ? state.pending : null
  for (const key of [state.active, candidate]) {
    if (!nonceValid(key?.nonce)) continue
    const name = hardwareName(base, key.nonce)
    try {
      if (call(keyStore(), 'containsAlias', name)) signatures.push(signWith(name, 'exchange-android-hardware-proof-v1\n' + text))
    } catch { /* The other retained key may still be usable. */ }
  }
  return signatures
}
export function pendingHardware(base, owner) {
  const pending = hardwareState(base).pending
  return owner && pending?.owner === owner && nonceValid(pending.nonce) ? pending : null
}
export function acceptHardware(base, fingerprint) {
  const { active, pending } = hardwareState(base)
  if (!fingerprint || pending?.keyHash !== fingerprint) return
  writeHardware(base, { active: { nonce: pending.nonce, keyHash: fingerprint } })
  if (active?.nonce !== pending.nonce) discardKey(base, active)
}
export function beginHardware(base, owner, offer) {
  if (offer.owner !== owner || !nonceValid(offer.nonce) || !Number.isSafeInteger(offer.expires))
    throw Error('平台返回的硬件挑战无效')
  acceptHardware(base, offer.activeKeyHash)
  const state = hardwareState(base)
  if (offer.activeKeyHash && state.active?.keyHash !== offer.activeKeyHash) throw Error('未找到平台绑定的本机硬件密钥')
  const pending = { owner, nonce: offer.nonce, expires: offer.expires }
  writeHardware(base, { active: state.active || null, pending })
  if (state.pending?.nonce !== offer.nonce && state.active?.nonce !== state.pending?.nonce) discardKey(base, state.pending)
}
export function hardwareOffer(base, owner) {
  const state = hardwareState(base)
  const pending = pendingHardware(base, owner)
  if (!pending) throw Error('请重新开始硬件验证')
  const bytes = Uint8Array.from(pending.nonce.match(/../g), pair => Number.parseInt(pair, 16))
  const name = hardwareName(base, pending.nonce)
  const store = ensureKey(name, true, unbase64(uni.arrayBufferToBase64(bytes.buffer)))
  const chain = call(store, 'getCertificateChain', name)
  const nativeArray = Array.isArray(chain)
  const count = nativeArray ? chain.length : call('java.lang.reflect.Array', 'getLength', chain)
  if (!Number.isInteger(count) || count < 2 || count > 8) throw Error('本机未提供 Android 硬件证明证书链')
  const certificates = []
  for (let i = 0; i < count; i++) {
    const cert = nativeArray ? chain[i] : call('java.lang.reflect.Array', 'get', chain, i)
    certificates.push(base64(call(cert, 'getEncoded')))
  }
  const leaf = call(store, 'getCertificate', name)
  const publicKey = base64(call(call(leaf, 'getPublicKey'), 'getEncoded'))
  const keyHash = sha256(uni.base64ToArrayBuffer(publicKey))
  writeHardware(base, { ...state, pending: { ...pending, keyHash } })
  const text = ['exchange-android-enroll-v1', pending.nonce, publicDeviceKey(base), owner].join('\n')
  return { nonce: pending.nonce, publicKey, certificates, proof: signWith(name, text) }
}
export function hardwareMail(base, owner, nonce, mail) {
  const state = hardwareState(base)
  const pending = pendingHardware(base, owner)
  if (!pending || pending.nonce !== nonce || typeof mail.challenge !== 'string' || !mail.challenge)
    throw Error('硬件验证进度已变化，请刷新')
  writeHardware(base, { ...state, pending: { ...pending, challenge: mail.challenge } })
}
export function hardwareConfirmation(base, owner, code) {
  const pending = pendingHardware(base, owner)
  if (!pending?.challenge || !/^\d{8}$/.test(code)) throw Error('请输入本次绑定的 8 位邮箱验证码')
  const { nonce, challenge } = pending
  const text = ['exchange-android-confirm-v1', nonce, challenge, owner].join('\n')
  return { nonce, challenge, code, proof: signWith(hardwareName(base, nonce), text) }
}
export function resetAndroidKeys(base) {
  const { active, pending } = hardwareState(base)
  removeSession(base)
  call(keyStore(), 'deleteEntry', alias(base, 'sign'))
  publicKeys.delete(base)
  discardKey(base, active)
  discardKey(base, pending)
  uni.removeStorageSync(hardwareSlot(base))
}
// Hash the selected original stream without moving the picture into JavaScript or
// keeping another local copy. Android's system picker can return a content URI.
export function selectedImageHash(path) {
  let input
  try {
    if (path.startsWith('content://')) {
      const resolver = call(plus.android.runtimeMainActivity(), 'getContentResolver')
      input = call(resolver, 'openInputStream', call('android.net.Uri', 'parse', path))
    } else {
      const resolved = plus.io.convertLocalFileSystemURL(path)
      const absolute = resolved.startsWith('file:')
        ? call(call('android.net.Uri', 'parse', resolved), 'getPath')
        : resolved
      if (!absolute?.startsWith('/')) throw Error('无法打开所选图片')
      input = make('java.io.FileInputStream', absolute)
    }
    if (!input) throw Error('系统未允许读取所选图片')
    const hash = call('java.security.MessageDigest', 'getInstance', 'SHA-256')
    const reader = call('java.nio.channels.Channels', 'newChannel', input)
    const buffer = call('java.nio.ByteBuffer', 'allocateDirect', 256 * 1024)
    let size = 0
    for (;;) {
      const bytes = call(reader, 'read', buffer)
      if (bytes === -1) break
      if (!Number.isInteger(bytes) || bytes <= 0) throw Error('无法读取所选图片')
      size += bytes
      if (size > 4 * 1024 * 1024) throw Error('请选择 4 MB 以内的图片')
      call(buffer, 'flip')
      call(hash, 'update', buffer)
      call(buffer, 'clear')
    }
    if (!size) throw Error('所选图片为空')
    const bytes = new Uint8Array(uni.base64ToArrayBuffer(base64(call(hash, 'digest'))))
    if (bytes.length !== 32) throw Error('图片摘要读取失败')
    return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
  } finally {
    if (input) call(input, 'close')
  }
}
function sessionKey(base) {
  return 'exchange.platform.session.v2.' + base
}
const ciphertextSlot = (base) => 'exchange.platform.session.keystore.v1.' + base
function cipher() {
  return call('javax.crypto.Cipher', 'getInstance', 'AES/GCM/NoPadding')
}
export function loadSession(base) {
  // A session issued to the old installation secret needs email approval for the new signing key.
  if (uni.getStorageSync(sessionKey(base))) uni.removeStorageSync(sessionKey(base))
  if (uni.getStorageSync('exchange.device.v1.' + base))
    uni.removeStorageSync('exchange.device.v1.' + base)
  const box = uni.getStorageSync(ciphertextSlot(base))
  if (
    !box ||
    typeof box.iv !== 'string' ||
    box.iv.length !== 16 ||
    typeof box.data !== 'string' ||
    box.data.length !== 120
  )
    return ''
  try {
    const name = alias(base, 'session'),
      ks = keyStore(),
      aes = cipher()
    if (!call(ks, 'containsAlias', name)) return ''
    call(
      aes,
      'init',
      2,
      call(ks, 'getKey', name, null),
      make('javax.crypto.spec.GCMParameterSpec', 128, unbase64(box.iv))
    )
    call(aes, 'updateAAD', ascii(name))
    const decoded = uni.base64ToArrayBuffer(base64(call(aes, 'doFinal', unbase64(box.data))))
    const value = String.fromCharCode(...new Uint8Array(decoded))
    return /^[a-f0-9-]{72}$/.test(value) ? value : ''
  } catch {
    return ''
  }
}
export function saveSession(base, value) {
  const name = alias(base, 'session'),
    ks = ensureKey(name, false),
    aes = cipher()
  call(aes, 'init', 1, call(ks, 'getKey', name, null))
  call(aes, 'updateAAD', ascii(name))
  const box = { iv: base64(call(aes, 'getIV')), data: base64(call(aes, 'doFinal', ascii(value))) }
  if (box.iv?.length !== 16 || box.data?.length !== 120) throw Error('无法用系统密钥保护本机会话')
  uni.setStorageSync(ciphertextSlot(base), box)
  if (loadSession(base) !== value) throw Error('本机会话保存失败，请检查系统存储')
}
export function removeSession(base) {
  uni.removeStorageSync(sessionKey(base))
  uni.removeStorageSync(ciphertextSlot(base))
}
