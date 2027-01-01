import Decimal from 'decimal.js'

const has = (map, key) => Object.prototype.hasOwnProperty.call(map, key)

export const feedbackTags = {
  positive: {
    fast_payment: '付款及时',
    fast_release: '放币及时',
    responsive: '沟通及时',
    smooth: '交易顺利'
  },
  negative: {
    slow_payment: '付款延迟',
    slow_release: '放币延迟',
    no_response: '回复不及时',
    terms: '约定有分歧'
  }
}
export const feedbackCases = {
  open: '待复核',
  kept: '保留评价',
  removed: '已移除',
  superseded: '原评价已变更'
}
const identifier = (v) => typeof v === 'string' && /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i.test(v)
const sequence = (v) =>
  typeof v === 'string' && /^[1-9]\d{0,18}$/.test(v) && (v.length < 19 || v <= '9223372036854775807')

export function scoreLabel(score) {
  if (!score || ![score.positive, score.negative].every((n) => Number.isSafeInteger(n) && n >= 0))
    return ''
  const total = new Decimal(score.positive).plus(score.negative)
  return total.isZero()
    ? '暂无评价'
    : new Decimal(score.positive).times(100).div(total).toDecimalPlaces(2).toFixed() + '% 好评'
}
export function feedbackDraft(row) {
  return {
    rating: row?.rating || 'positive',
    anonymous: row?.anonymous ?? true,
    text: row?.text || '',
    tags: [...(row?.tags || [])]
  }
}
export function ratingTerms(draft) {
  const { rating, tags, anonymous } = draft
  const text = String(draft.text ?? '').trim()
  if (!has(feedbackTags, rating) || typeof anonymous !== 'boolean') throw Error('请选择评价及署名方式')
  if (
    !Array.isArray(tags) ||
    tags.length > 3 ||
    new Set(tags).size !== tags.length ||
    tags.some((t) => !has(feedbackTags[rating], t))
  )
    throw Error('请选择最多三个与评价相符的标签')
  if ([...text].length > 500 || /[\x00-\x09\x0b-\x1f\x7f-\x9f]/u.test(text))
    throw Error('评价最多 500 字，请检查输入内容')
  if (rating === 'negative' && [...text.replace(/\s/gu, '')].length < 10)
    throw Error('差评请至少填写 10 个非空白字符，描述实际交易经过')
  return { rating, tags: [...tags], text, anonymous }
}
export function validFeedback(row, privateView = false) {
  if (
    !row ||
    !identifier(row.id) ||
    typeof row.text !== 'string' ||
    !/^\d{4}-\d{2}-\d{2}$/.test(row.day) ||
    (row.anonymous ? row.nickname !== null : typeof row.nickname !== 'string') ||
    (row.reply !== null && typeof row.reply !== 'string')
  )
    return false
  try {
    ratingTerms(row)
  } catch {
    return false
  }
  return privateView
    ? sequence(row.expected) && ['visible', 'deleted', 'removed'].includes(row.state)
    : !['expected', 'ticket', 'order', 'author', 'subject', 'appealState', 'decision'].some(
        (k) => k in row
      )
}
export function validFeedbackCase(row) {
  return (
    row &&
    sequence(row.appeal) &&
    identifier(row.feedback) &&
    identifier(row.ticket) &&
    has(feedbackCases, row.state) &&
    typeof row.text === 'string' &&
    typeof row.reason === 'string' &&
    Array.isArray(row.evidence) &&
    row.evidence.length <= 6 &&
    row.evidence.every(sequence) &&
    row.evidenceHead === (row.evidence[row.evidence.length - 1] || '0')
  )
}
export function feedbackAck(ack, action, user, feedback, expected) {
  return (
    ack?.type === 'c2cFeedback' &&
    ack.owner === user &&
    ack.action === action &&
    identifier(ack.feedback) &&
    (!feedback || ack.feedback === feedback) &&
    sequence(ack.revision) &&
    new Decimal(ack.revision).gt(expected) &&
    /^[a-f0-9]{64}$/.test(ack.commitment || '') &&
    (action === 'appeal' ? identifier(ack.ticket) : ack.ticket === null)
  )
}
