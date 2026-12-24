// The API returns the file only to a signed-in owner. Keep credentials out of file URLs.
export async function fetchStatement(url, headers) {
  // #ifdef H5
  const response = await fetch(url, { headers, cache: 'no-store', credentials: 'omit', redirect: 'error' })
  if (!response.ok) return { statusCode: response.status, data: await response.json().catch(() => ({})) }
  if (!response.headers.get('content-type')?.startsWith('text/csv')) throw Error('账单文件格式无效')
  const blob = await response.blob()
  return { statusCode: response.status, data: { blob, size: blob.size } }
  // #endif
  // #ifdef APP-PLUS
  return new Promise((resolve, reject) => uni.downloadFile({
    url, header: headers, timeout: 180000,
    fail: () => reject(Error('账单下载中断，可从导出记录重新保存')),
    success: async r => {
      let entry
      try {
        entry = await new Promise((ok, fail) => plus.io.resolveLocalFileSystemURL(r.tempFilePath, ok, fail))
        const file = await new Promise((ok, fail) => entry.file(ok, fail))
        if (r.statusCode !== 200) {
          let data = {}
          if (file.size < 8192) {
            const raw = await new Promise((ok, fail) => {
              const reader = new plus.io.FileReader()
              reader.onloadend = e => ok(e.target.result)
              reader.onerror = fail
              reader.readAsText(file, 'utf-8')
            })
            try { data = JSON.parse(raw) } catch { /* The HTTP status still identifies the failure. */ }
          }
          entry.remove()
          resolve({ statusCode: r.statusCode, data })
          return
        }
        resolve({ statusCode: 200, data: { entry, path: r.tempFilePath, size: file.size } })
      } catch {
        entry?.remove()
        reject(Error('无法读取下载文件，请重新保存'))
      }
    }
  }))
  // #endif
}

// #ifdef APP-PLUS
function androidSave(source, name, size, current) {
  const activity = plus.android.runtimeMainActivity()
  plus.android.importClass(activity)
  const invoke = (object, method, ...args) => plus.android.invoke(object, method, ...args)
  const intent = plus.android.newObject('android.content.Intent', 'android.intent.action.CREATE_DOCUMENT')
  invoke(intent, 'addCategory', 'android.intent.category.OPENABLE')
  invoke(intent, 'setType', 'text/csv')
  invoke(intent, 'putExtra', 'android.intent.extra.TITLE', name)
  const downloads = invoke('android.net.Uri', 'parse', 'content://com.android.externalstorage.documents/document/primary%3ADownload')
  invoke(intent, 'putExtra', 'android.provider.extra.INITIAL_URI', downloads)
  return new Promise((resolve, reject) => {
    const previous = activity.onActivityResult
    const requestCode = 0x5354
    activity.onActivityResult = (code, result, data) => {
      if (Number(code) !== requestCode) {
        if (typeof previous === 'function') previous.call(activity, code, result, data)
        return
      }
      activity.onActivityResult = previous
      if (Number(result) !== -1 || !data) { resolve('cancelled'); return }
      let input, output
      try {
        if (!current()) throw Error('登录账户已变化，请在原账户保存账单')
        const uri = invoke(data, 'getData')
        const resolver = invoke(activity, 'getContentResolver')
        input = plus.android.newObject('java.io.FileInputStream', source)
        output = invoke(resolver, 'openOutputStream', uri, 'wt')
        if (!input || !output) throw Error('所选目录无法写入账单')
        const from = invoke(input, 'getChannel')
        const to = invoke('java.nio.channels.Channels', 'newChannel', output)
        let written = 0
        while (written < size) {
          const n = Number(invoke(from, 'transferTo', written, Math.min(8 * 1024 * 1024, size - written), to))
          if (!(n > 0)) throw Error('账单未完整写入，请重新选择位置')
          written += n
        }
        invoke(output, 'flush')
        invoke(output, 'close')
        output = null
        resolve('saved')
      } catch (e) { reject(e) }
      finally {
        if (input) try { invoke(input, 'close') } catch {}
        if (output) try { invoke(output, 'close') } catch {}
      }
    }
    try { invoke(activity, 'startActivityForResult', intent, requestCode) }
    catch { activity.onActivityResult = previous; reject(Error('无法打开系统文件选择器')) }
  })
}
// #endif

export async function storeStatement(local, name, current, iosExport) {
  if (!current()) throw Error('登录账户已变化，请在原账户保存账单')
  // #ifdef H5
  const url = URL.createObjectURL(local.blob)
  const link = document.createElement('a')
  link.href = url
  link.download = name
  document.body.appendChild(link)
  try { link.click() }
  finally { link.remove(); setTimeout(() => URL.revokeObjectURL(url), 30000) }
  return 'browser'
  // #endif
  // #ifdef APP-PLUS
  const path = plus.io.convertLocalFileSystemURL(local.path).replace(/^file:\/\//, '')
  if (uni.getSystemInfoSync().platform === 'android') return androidSave(path, name, local.size, current)
  if (typeof iosExport !== 'function') throw Error('当前安装无法打开系统文件选择器')
  return new Promise((resolve, reject) => iosExport(path, name, status => {
    if (status === 'saved' || status === 'cancelled') resolve(status)
    else reject(Error('账单未保存，请重新选择位置'))
  }))
  // #endif
}
