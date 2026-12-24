// One installation credential per backend. The server stores only its digest and never
// derives identity from an IP address, phone number, IMEI or advertising identifier.
const pendingByBackend = new Map()
const validKey = value => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value)
function bytesToHex(bytes) {
  return Array.from(bytes, (n) => (n & 255).toString(16).padStart(2, '0')).join('')
}
function localRandom() {
  if (typeof crypto !== 'undefined' && typeof crypto.getRandomValues === 'function')
    return bytesToHex(crypto.getRandomValues(new Uint8Array(32)))
  return ''
}
export function deviceLabel() {
  try {
    const s = uni.getSystemInfoSync()
    return [s.deviceModel || s.model || s.browserName || '浏览器', s.osName || s.platform]
      .filter(Boolean)
      .join(' · ')
      .slice(0, 56)
  } catch {
    return '登录设备'
  }
}
async function createInstallationKey(base, slot) {
  const key = localRandom() || await new Promise((resolve, reject) => {
    uni.request({
      url: base + '/auth/device-key',
      method: 'POST',
      timeout: 8000,
      success: r => {
        if (r.statusCode === 200 && validKey(r.data?.key)) resolve(r.data.key)
        else reject(Error('无法建立设备凭据'))
      },
      fail: () => reject(Error('无法连接平台以建立设备凭据'))
    })
  })
  const winner = uni.getStorageSync(slot)
  if (validKey(winner)) return winner
  uni.setStorageSync(slot, key)
  if (uni.getStorageSync(slot) !== key) throw Error('请允许在当前安装中保存设备凭据')
  return key
}

export async function installationKey(base) {
  const slot = 'exchange.device.v1.' + base
  const saved = uni.getStorageSync(slot)
  if (validKey(saved)) return saved
  const pending = pendingByBackend.get(base)
  if (pending) return pending
  const creating = createInstallationKey(base, slot).finally(() => pendingByBackend.delete(base))
  pendingByBackend.set(base, creating)
  return creating
}
