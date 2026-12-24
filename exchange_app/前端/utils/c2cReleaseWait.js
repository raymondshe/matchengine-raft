const maxId = '9223372036854775807'
const id = value => typeof value === 'string' && /^[1-9]\d{0,18}$/.test(value) &&
  (value.length < maxId.length || value <= maxId)
const time = value => Number.isSafeInteger(value) && value >= 0
const version = value => value === '0' || id(value)
export const releaseEvents = { paid:'买方已报告付款', resumed:'本单恢复待核收', remind:'买方请求核实进度' }

function validDelivery(delivery) {
  if (!delivery || !Number.isSafeInteger(delivery.attempts) || delivery.attempts < 0) return false
  if (delivery.state === 'sent') {
    return delivery.attempts > 0 && time(delivery.atMs) && ['smtp','local-mailbox'].includes(delivery.transport)
  }
  return ['queued','sending','obsolete','unbound'].includes(delivery.state) &&
    delivery.atMs === null && delivery.transport === null
}

export function validReleaseWait(wait, role, state) {
  if (!wait || !['buyer','seller'].includes(role) || !id(wait.period) || !version(wait.previousReminder) ||
      !time(wait.serverTime) || !time(wait.nextAtMs) || typeof wait.resumed !== 'boolean' ||
      typeof wait.migrated !== 'boolean' || wait.active !== (state === 'paid') ||
      (wait.startedMs === null ? !wait.migrated : !time(wait.startedMs)) || !Array.isArray(wait.items)) return false
  if (wait.previousReminder === '0' && wait.nextAtMs !== (wait.startedMs === null ? 0 : wait.startedMs + 300000)) return false
  const last = wait.items[wait.items.length - 1]
  if (wait.next !== null && (!id(wait.next) || last?.seq !== wait.next)) return false
  return wait.items.every((notice, i) => {
    if (!notice || !id(notice.seq) || !id(notice.period) || !time(notice.atMs) ||
        !Object.prototype.hasOwnProperty.call(releaseEvents, notice.event)) return false
    const prev = i ? wait.items[i - 1].seq : null
    if (prev && (prev.length < notice.seq.length || (prev.length === notice.seq.length && prev <= notice.seq))) return false
    return role === 'buyer' ? notice.delivery === undefined : validDelivery(notice.delivery)
  })
}

export function releaseDuration(ms) {
  if (!time(ms)) return '时间待核对'
  if (ms < 1000) return '不足 1 秒'
  const seconds = Math.floor(ms/1000), minutes = Math.floor(seconds/60), hours = Math.floor(minutes/60)
  if (hours >= 24) return Math.floor(hours/24)+' 天 '+(hours%24)+' 小时'
  if (hours) return hours+' 小时 '+(minutes%60)+' 分'
  return minutes ? minutes+' 分 '+(seconds%60)+' 秒' : seconds+' 秒'
}

export function releaseRemindTerms(body) {
  if (!id(body.period) || !version(body.previousReminder)) throw Error('请刷新本单核收进度')
  return { period:body.period, previousReminder:body.previousReminder }
}

export function matchesReleaseReminder(ack, entry, owner) {
  return !!ack && ack.owner === owner && ack.id === entry.target && ack.period === entry.period &&
    ack.previousReminder === entry.previousReminder && id(ack.reminder) && time(ack.atMs) &&
    time(ack.nextAtMs) && ack.nextAtMs === ack.atMs + 300000
}
