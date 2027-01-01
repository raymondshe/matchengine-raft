export async function savePaymentCode(dataUrl, order, allowed = () => true) {
  if (!/^[\da-f-]{36}$/i.test(order)) throw Error('请重新读取本单收款码')
  return saveQrPng(dataUrl, 'C2C-' + order, allowed)
}
export async function saveQrPng(dataUrl, fileId, allowed) {
  if (!/^data:image\/png;base64,iVBORw0KGgo/.test(dataUrl) || !/^[A-Za-z0-9-]{1,130}$/.test(fileId))
    throw Error('请重新读取收款码')
  if (!allowed()) throw Error('收款资料已变化，请重新核对')
  const name = fileId + '.png'
  // #ifdef H5
  const link = document.createElement('a')
  link.href = dataUrl
  link.download = name
  document.body.appendChild(link)
  link.click()
  link.remove()
  return
  // #endif
  // #ifdef APP-PLUS
  const image = new plus.nativeObj.Bitmap('wallet-qr-' + fileId)
  const path = '_doc/' + name
  try {
    await new Promise((ok, fail) => image.loadBase64Data(dataUrl, ok, fail))
    await new Promise((ok, fail) => image.save(path, { overwrite: true, format: 'png' }, ok, fail))
    if (!allowed()) throw Error('收款资料已过期')
    await new Promise((ok, fail) => plus.gallery.save(path, ok, fail))
  } catch {
    throw Error('保存失败，请检查相册权限后重试')
  } finally {
    image.clear()
    plus.io.resolveLocalFileSystemURL(
      path,
      (e) =>
        e.remove(
          () => {},
          () => {}
        ),
      () => {}
    )
  }
  // #endif
}
