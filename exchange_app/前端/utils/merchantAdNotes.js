import sha256 from 'js-sha256'

export function merchantNote(value) {
  if (typeof value !== 'string') throw Error('商家条款与自动回复须为文字')
  const raw = value.replace(/\r\n/g, '\n')
  if (/\p{Cc}/u.test(raw.replace(/[\n\t]/g, '')) || /[\uD800-\uDFFF]/u.test(raw))
    throw Error('文字含有不支持的控制字符')
  const text = raw.trim()
  if (Array.from(text).length > 1200) throw Error('商家条款与自动回复各限 1200 字')
  return text
}

export function validMerchantNote(value) {
  if (value === undefined) return true
  try { return !!value && merchantNote(value) === value } catch { return false }
}

export function adNotesHash(remarks, autoReply) {
  return sha256(JSON.stringify([remarks, autoReply]))
}
