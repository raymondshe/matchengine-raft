export const qualityTags = Object.freeze({
  speed: '响应速度',
  answer: '解答质量',
  attitude: '服务态度',
  other: '其他'
})
export const qualityStatus = Object.freeze({
  eligible: '评价服务',
  rated: '已评价',
  waiting: '等待回访',
  contacted: '回访中',
  confirmed: '顾客确认已解决',
  withdrawn: '已撤回回访'
})
const cursor = (value) => typeof value === 'string' && /^[1-9]\d{0,18}$/.test(value)
export function ratingBody(q, draft) {
  if (!q?.ticket || q.status !== 'eligible' || !cursor(q.replySeq)) throw Error('请刷新后重新评价')
  const { stars, solved, requested, tag } = draft
  if (!Number.isInteger(stars) || stars < 1 || stars > 5) throw Error('请选择星级')
  if (typeof solved !== 'boolean') throw Error('请选择问题是否已解决')
  if (typeof requested !== 'boolean' || (requested && solved)) throw Error('请检查回访选项')
  if (tag !== '' && !Object.prototype.hasOwnProperty.call(qualityTags, tag)) throw Error('请检查评价标签')
  const note = draft.note.trim()
  if (Array.from(note).length > 300 || note.includes('\0')) throw Error('请检查留言，最多 300 字')
  return { kind: 'support_rate', ticket: q.ticket, replySeq: q.replySeq, stars, solved, requested, tag, note }
}
export function confirmationBody(q, ticket, last, action) {
  if (!q?.ticket || !['confirmed', 'withdrawn'].includes(action)) throw Error('请检查回访状态')
  const waiting = q.status === 'waiting' && q.ticket === ticket && q.room === null
  if (!waiting && !(q.status === 'contacted' && !!q.room && q.room === ticket && cursor(last)))
    throw Error('请先打开最新回访会话')
  return { kind: 'support_confirm', ticket: q.ticket, action, room: q.room, last: waiting ? null : last }
}
export function returnBody(q, reply) {
  const body = reply.trim()
  if (q?.status !== 'waiting' || !q.ticket || q.room !== null) throw Error('该请求已变更，请刷新')
  if (!body || body.includes('\0') || Array.from(body).length > 1000)
    throw Error('请填写 1 至 1000 字的回访答复')
  return { kind: 'support_return', ticket: q.ticket, body }
}
