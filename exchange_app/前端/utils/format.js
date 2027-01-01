import { ref } from 'vue'
import { decimalPlaces, num } from './pricePrecision.js'
export { num }
export function price(value, quote = 'USDT') {
  const n = Math.abs(Number(value))
  const minimum = quote === 'BTC' ? 8 : n >= 1 ? 2 : n >= 0.01 ? 4 : 7
  return num(value, Math.max(minimum, Math.min(8, decimalPlaces(n))), minimum)
}
export const qty = (value) => num(value, 8, 0)
export const pct = (value) => (value > 0 ? '+' : '') + num(value, 2) + '%'
export function chartPct(value) {
  const magnitude = Math.abs(value)
  if (magnitude === 0 || magnitude >= 0.01) return pct(value)
  if (magnitude < 0.00000001) return (value > 0 ? '+' : '') + value.toExponential(1) + '%'
  const digits = Math.min(8, 1 - Math.floor(Math.log10(magnitude)))
  return (value > 0 ? '+' : '') + num(value, digits, 2) + '%'
}
export const signed = (value) => (value > 0 ? '+' : '') + num(value, 2)
export const tone = (value) => (Number(value) >= 0 ? 'up' : 'down')
export function volume(value) {
  if (value >= 1e8) return num(value / 1e8, 2) + '亿'
  if (value >= 1e4) return num(value / 1e4, 2) + '万'
  return num(value)
}
const pad = (x) => String(x).padStart(2, '0')
export function stamp(value, dateOnly = false) {
  if (!value) return '—'
  const d = new Date(value)
  return (
    d.getFullYear() +
    '/' +
    pad(d.getMonth() + 1) +
    '/' +
    pad(d.getDate()) +
    (dateOnly ? '' : ' ' + pad(d.getHours()) + ':' + pad(d.getMinutes()))
  )
}
export function clock(value) {
  const d = new Date(value)
  return pad(d.getHours()) + ':' + pad(d.getMinutes()) + ':' + pad(d.getSeconds())
}
export const notice = ref('')
let noticeTimer
export function toast(title) {
  notice.value = String(title)
  clearTimeout(noticeTimer)
  noticeTimer = setTimeout(() => {
    notice.value = ''
  }, 2300)
}
export function svgUrl(content) {
  return 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(content)
}
