import sha256 from 'js-sha256'

// Keychain owns the token. Ordinary app storage only selects the current
// session, so offline logout also takes effect while the Keychain is locked.
export function iosDevice(base, native, storage, resolveFile) {
  const scope = sha256(base)
  const slot = 'exchange.platform.session.keychain.v1.' + base
  const retired = 'logout:'
  const tokenPattern = /^[a-f0-9-]{72}$/
  function keychain(fn, ...args) {
    let value
    try { value = native[fn](...args) } catch { /* Report a user-readable native error. */ }
    if (value == null || value === false)
      throw Error('无法访问 iOS 系统钥匙串，请解锁设备并确认已安装含设备保护的 App')
    return value
  }
  return {
    publicKey() {
      const key = keychain('publicDeviceKey', scope)
      if (typeof key !== 'string' || key.length !== 124) throw Error('iOS 设备公钥无效')
      return key
    },
    sign(message) {
      const sig = keychain('signDeviceRequest', scope, message)
      if (typeof sig !== 'string' || !/^[A-Za-z0-9+/]{12,96}={0,2}$/.test(sig))
        throw Error('iOS 设备签名无效')
      return sig
    },
    imageHash(path) {
      const hash = native.selectedImageHash(resolveFile(path))
      if (typeof hash !== 'string' || !/^[a-f0-9]{64}$/.test(hash))
        throw Error('请重新选择本机上 4 MB 以内的非空图片')
      return hash
    },
    restore() {
      const selected = storage.getStorageSync(slot)
      if (!selected) return ''
      const value = keychain('readDeviceSession', scope)
      if (typeof selected === 'string' && selected.startsWith(retired)) {
        if (tokenPattern.test(value) && selected === retired + sha256(value))
          keychain('deleteDeviceSession', scope, value)
        if (storage.getStorageSync(slot) === selected) storage.removeStorageSync(slot)
        return ''
      }
      return tokenPattern.test(value) && sha256(value) === selected ? value : ''
    },
    save(value) {
      if (!tokenPattern.test(value)) throw Error('登录响应无效')
      keychain('writeDeviceSession', scope, value)
      const selected = sha256(value)
      try {
        storage.setStorageSync(slot, selected)
        if (storage.getStorageSync(slot) !== selected) throw Error()
      } catch {
        try { native.deleteDeviceSession(scope, value) } catch { /* The new session was not selected. */ }
        throw Error('本机会话保存失败，请检查 App 的存储权限')
      }
    },
    clear(expected) {
      const selected = storage.getStorageSync(slot)
      if (selected && (!expected || selected !== sha256(expected))) return false
      if (expected) {
        const marker = retired + sha256(expected)
        // Commit the logout before touching Keychain. A later unlock can finish
        // erasing this exact token if iOS temporarily refuses the deletion.
        storage.setStorageSync(slot, marker)
        try {
          if (native.deleteDeviceSession(scope, expected) === true && storage.getStorageSync(slot) === marker)
            storage.removeStorageSync(slot)
        } catch { /* restore retries using the saved digest. */ }
      }
      return true
    }
  }
}
