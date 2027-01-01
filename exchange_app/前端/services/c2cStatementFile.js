import { statementLimit } from '../utils/c2cIncoming.js'

let choosing = false
const requestCode = 0x4c37

// SAF grants access to the one document selected in the system picker.
function readDocument(android, activity, intent) {
  const call = (target, method, ...args) => android.invoke(target, method, ...args)
  const uri = call(intent, 'getData')
  if (!uri || call(uri, 'getScheme') !== 'content') throw Error('无法读取所选账单')
  const resolver = call(activity, 'getContentResolver')
  const stream = call(resolver, 'openInputStream', uri)
  if (!stream) throw Error('无法打开所选账单')
  let channel, buffer, chars
  try {
    channel = call('java.nio.channels.Channels', 'newChannel', stream)
    buffer = call('java.nio.ByteBuffer', 'allocate', statementLimit + 1)
    while (call(buffer, 'hasRemaining')) {
      const n = call(channel, 'read', buffer)
      if (n === -1) break
      if (!(n > 0)) throw Error('账单读取中断，请重新选择')
    }
    if (call(buffer, 'position') > statementLimit) throw Error('账单最多 256 KB')
    call(buffer, 'flip')
    const charset = call('java.nio.charset.Charset', 'forName', 'UTF-8')
    chars = call(call(charset, 'newDecoder'), 'decode', buffer)
    if (chars == null) throw Error('请选择 UTF-8 编码的 CSV 账单')
    const text = typeof chars === 'string' ? chars : call(chars, 'toString')
    if (typeof text !== 'string') throw Error('无法读取账单文本')
    return text
  } finally {
    try {
      call(channel || stream, 'close')
    } finally {
      for (const obj of [chars, buffer, channel, stream])
        if (obj && typeof obj === 'object') android.deleteObject(obj)
    }
  }
}

export function androidStatementFile() {
  const android = globalThis.plus?.android
  if (!android) return Promise.reject(Error('当前设备可粘贴 CSV 账单'))
  if (choosing) return Promise.reject(Error('已有账单选择窗口'))
  const activity = android.runtimeMainActivity()
  const previous = activity.onActivityResult
  choosing = true
  return new Promise((resolve, reject) => {
    function reset() {
      choosing = false
      activity.onActivityResult = previous
    }
    activity.onActivityResult = (code, result, intent) => {
      if (code !== requestCode) {
        if (typeof previous === 'function') previous.call(activity, code, result, intent)
        return
      }
      reset()
      if (result !== -1 || !intent) {
        resolve(null)
        return
      }
      try {
        resolve(readDocument(android, activity, intent))
      } catch (e) {
        reject(Error(e?.message || '读取失败，请选择 UTF-8 编码的 CSV 账单'))
      }
    }
    try {
      const intent = android.newObject('android.content.Intent', 'android.intent.action.OPEN_DOCUMENT')
      android.invoke(intent, 'addCategory', 'android.intent.category.OPENABLE')
      // Banks and file managers use different MIME types for the same CSV extension.
      android.invoke(intent, 'setType', '*/*')
      android.invoke(intent, 'putExtra', 'android.intent.extra.LOCAL_ONLY', true)
      android.invoke(activity, 'startActivityForResult', intent, requestCode)
    } catch {
      reset()
      reject(Error('无法打开系统文件选择器，可粘贴账单继续核对'))
    }
  })
}
