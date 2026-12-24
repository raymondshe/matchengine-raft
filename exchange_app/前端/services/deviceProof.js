import sha256 from 'js-sha256'
import { appSystem, publicDeviceKey, signDeviceRequest, selectedImageHash, loadSession, saveSession, removeSession, hardwareSignatures } from './androidKeyStore.js'
import { createRequestSigner, proofText } from '../../shared/security/request-proof.js'
// #ifdef H5
import { browserRequest } from '../../shared/security/browser-device.js'
// #endif

export function deviceMessage(...parts) { return proofText(sha256, ...parts) }

export function nativeDevice(base, apple) {
  const android = {
    publicKey: () => publicDeviceKey(base),
    sign: message => signDeviceRequest(base, message),
    hardwareSignatures: message => hardwareSignatures(base,message),
    imageHash: selectedImageHash,
    restore: () => loadSession(base),
    save: value => saveSession(base, value),
    clear(expected) {
      const current = loadSession(base)
      if (current && current !== expected) return false
      removeSession(base)
      return true
    }
  }
  // Resolve at call time. The native runtime may still be starting when the
  // JS modules load. Every App request uses a signer, including on that path.
  function current() {
    const os = appSystem()
    if (os === 'ios') return apple
    if (os === 'android') return android
    throw Error('设备安全组件尚未就绪，请重新打开 App')
  }
  return {
    publicKey: () => current().publicKey(),
    sign: message => current().sign(message),
    hardwareSignatures: message => current().hardwareSignatures?.(message) || [],
    imageHash: path => current().imageHash(path),
    restore: () => current().restore(),
    save: value => current().save(value),
    clear: expected => current().clear(expected)
  }
}

export function platformSigner(base, browser, native) {
  const device = browser || native
  function issue(publicKey) {
    // #ifdef H5
    if (browser) return browserRequest(base + '/auth/device-challenges', 'POST',
      { 'Content-Type': 'application/json' }, JSON.stringify({ publicKey }), 8000)
    // #endif
    return new Promise((resolve, reject) => uni.request({
      url: base + '/auth/device-challenges', method: 'POST', timeout: 8000, dataType: 'json',
      header: { 'Content-Type': 'application/json' }, data: { publicKey },
      success: resolve, fail: () => reject(Error('无法连接设备验证服务'))
    }))
  }
  return createRequestSigner(device, issue, sha256)
}

export function deviceBody(method, data, filePath, fileHash = selectedImageHash) {
  if (filePath) return { hash: fileHash(filePath) }
  const binary = data instanceof ArrayBuffer ? data : null
  if (binary) return { body: binary, hash: sha256(binary), contentType: 'application/octet-stream' }
  const body = ['GET', 'HEAD'].includes(method) ? undefined : JSON.stringify(data ?? {})
  return { body, hash: sha256(body ?? ''), contentType: 'application/json' }
}
