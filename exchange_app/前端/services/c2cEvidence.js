const maximum = 4 * 1024 * 1024
export async function chooseEvidence() {
  const choice = await new Promise((resolve, reject) =>
    uni.chooseImage({
      count: 1,
      sourceType: ['album'],
      sizeType: ['original'],
      success: resolve,
      fail: (e) => (/cancel/i.test(e.errMsg || '') ? resolve(null) : reject(Error('无法打开系统相册')))
    })
  )
  if (!choice) return null
  const file = choice.tempFiles?.[0]
  if (file?.size > maximum) throw Error('请选择 4 MB 以内的凭证图片')
  // #ifdef H5
  if (typeof Blob !== 'undefined' && file instanceof Blob && globalThis.isSecureContext) return file
  // #endif
  const path = choice.tempFilePaths?.[0]
  if (!path) throw Error('无法读取所选凭证图片')
  return path
}

// #ifdef H5
export async function browserImageBytes(selection) {
  let file = selection
  if (!(file instanceof Blob)) {
    const url = new URL(selection, location.href)
    if (url.protocol !== 'blob:' || url.origin !== location.origin) throw Error('请重新从本机选择图片')
    const response = await fetch(url, { credentials: 'omit' })
    if (!response.ok) throw Error('无法读取所选图片')
    file = await response.blob()
  }
  if (!file.size || file.size > maximum) throw Error('请选择 4 MB 以内的非空图片')
  return file.arrayBuffer ? file.arrayBuffer() : new Response(file).arrayBuffer()
}
// #endif
