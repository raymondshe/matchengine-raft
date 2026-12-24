// Shared by the mobile client and operator console. Receipt identifiers stay
// decimal strings even when a message sequence exceeds Number.MAX_SAFE_INTEGER.
const seq = (n) => typeof n === 'string' && /^[1-9]\d{0,18}$/.test(n)
const side = (n) => Number.isInteger(n) && n >= 1 && n <= 2400
const data = (s, max) =>
  typeof s === 'string' &&
  s.length <= max &&
  s.length % 4 === 0 &&
  s.startsWith('/9j/') &&
  /^[A-Za-z0-9+/]*={0,2}$/.test(s)
const jpeg = (s) => 'data:image/jpeg;base64,' + s
export const photoRule =
  '仅发送已遮挡隐私的截图。请勿发送密码、验证码、私钥或助记词。聊天图片可查看 30 天，申诉凭证请在相应订单提交。'
export const photoLimit = 'JPEG 或 PNG，单张最多 4 MB，每方每个会话最多 12 张。'
export const photoPath = (t) => '/tickets/' + encodeURIComponent(t) + '/images'
export function thumbnail(m, at = Date.now()) {
  const p = m?.image
  if (
    !seq(m?.cursor) ||
    m.body !== '[图片]' ||
    m.cursor !== p?.id ||
    !side(p.width) ||
    !side(p.height) ||
    !Number.isSafeInteger(p.expires) ||
    p.expires !== m.created + 2592000
  )
    return ''
  if (p.state !== 'available' || p.expires * 1000 <= at || !data(p.preview, 32768)) return ''
  return jpeg(p.preview)
}
export function photoCaption(m, at = Date.now()) {
  return m.image?.state === 'expired' || m.image?.expires * 1000 <= at ? '图片已过期' : '图片不可用'
}
export function fullPhoto(v, owner, ticket, m, at = Date.now()) {
  if (
    !thumbnail(m, at) ||
    !v ||
    v.owner !== owner ||
    v.ticket !== ticket ||
    v.id !== m.cursor ||
    v.expires !== m.image.expires ||
    v.width !== m.image.width ||
    v.height !== m.image.height ||
    v.mime !== 'image/jpeg' ||
    !data(v.base64, 1398104)
  )
    throw Error('图片已过期或与本次会话不符')
  return jpeg(v.base64)
}
export function fitPhoto(width, height, w, h, zoom = 1) {
  const scale = Math.min(w / width, h / height, 1) * zoom
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)) }
}
// The storage adapter is already scoped to the backend, actor and ticket.
// Never persist bytes, the local file name or an object URL.
export function photoRequests(owner, ticket, store) {
  const pending = () => {
    const k = store.get()
    if (!k) return ''
    if (typeof k !== 'string' || !/^[-A-Za-z0-9_:.]{12,96}$/.test(k))
      throw Error('本机图片发送记录异常，请先核对会话')
    return k
  }
  function clear(k) {
    if (pending() === k) store.remove()
  }
  function receive(r, k, resolve) {
    if (
      r?.owner !== owner ||
      r?.ticket !== ticket ||
      r?.operation !== k ||
      !((r.status === 'posted' && seq(r.id)) || (resolve && r.status === 'abandoned' && r.id === null))
    )
      throw Error('未收到与当前会话匹配的图片回执，请核对原请求')
    clear(k)
    return r.id
  }
  return {
    pending,
    async post(k, send) {
      if (pending()) throw Error('有一张图片待核对')
      store.set(k)
      if (pending() !== k) throw Error('未能保存发送编号，已停止上传')
      let result
      try {
        result = await send(k)
      } catch (e) {
        if ([400, 401, 403, 404, 413, 415, 422, 429].includes(e.status)) clear(k)
        throw e
      }
      return receive(result, k, false)
    },
    async resolve(fetch) {
      const k = pending()
      if (!k) throw Error('没有待核对的图片')
      return receive(await fetch(k), k, true)
    }
  }
}
