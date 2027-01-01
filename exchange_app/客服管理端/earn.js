import { earnRules } from './earn-reinvest.js'
import { earnRollModel,rollReasons } from '../shared/security/earn-reinvest.js'
import { api, act } from './api.js'
import { el, button, note, table, beijingTime } from './ui.js'
import { walletHistory, ledgerAudit } from './ledger.js'
import { earnAssets, earnRate, earnStates, units, publication } from './earn-rules.js'

const rolls=earnRollModel()
const states = { open: '申购中', paused: '暂停申购', full: '额度已满', settling: '到期结算中' }
const times = [
  [1, '1 分钟'],
  [60, '1 小时'],
  [1440, '1 天'],
  [10080, '7 天'],
  [43200, '30 天'],
  [129600, '90 天'],
  [525600, '365 天']
]
const short = (s) => s.slice(0, 8) + '…' + s.slice(-5)
const moment = (t) => beijingTime(t * 1000)
const facts = (pairs) =>
  el(
    'dl',
    { class: 'tron-receipt-facts' },
    pairs.map(([k, v]) => [el('dt', {}, k), el('dd', {}, String(v))])
  )
const option = (value, label) => el('option', { value }, label)
const newNonce = () =>
  Array.from(crypto.getRandomValues(new Uint8Array(18)), (v) => v.toString(16).padStart(2, '0')).join('')
export function earnDesk(host, owner) {
  let active = true,
    version = 0,
    cursors = [],
    modal = null,
    busy = false,
    info = null,
    product = ''
  const slot = 'staff.earn.pending.' + owner
  const listing = el('section', { class: 'panel earn-list' })
  const feedback = el('div', { 'aria-live': 'polite', class: 'earn-message' })
  const records = el('section', { class: 'panel earn-records' })
  const uid = el('input', { placeholder: '完整账户 UID', 'aria-label': '活期账户 UID', maxlength: 64 })
  const id = el('input', { placeholder: '完整凭证编号', 'aria-label': '活期凭证编号', maxlength: 36 })
  const op = el(
    'select',
    { 'aria-label': '活期业务类型' },
    option('', '全部类型'),
    Object.entries(earnStates).map(([k, s]) => option(k, s))
  )
  const coin = el(
    'select',
    { 'aria-label': '活期记录币种' },
    option('', '全部币种'),
    earnAssets.map((k) => option(k, k))
  )
  const form = el(
    'form',
    {
      class: 'toolbar earn-filter',
      onsubmit: (e) => {
        e.preventDefault()
        search()
      }
    },
    uid,
    id,
    op,
    coin,
    el('button', { type: 'submit', class: 'btn small primary' }, '查询'),
    button(
      '重置',
      () => {
        uid.value = id.value = op.value = coin.value = product = ''
        search()
      },
      'btn small'
    )
  )
  host.append(
    feedback,
    listing,
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '活期业务凭证'),
        el('div',{class:'toolbar'},button('复投授权记录',()=>earnRules(owner,uid.value.trim(),product),'btn small earn-auto-history'),button('核对资金总账', ledgerAudit, 'btn small'))
      ),
      form,
      records
    )
  )
  const stored = () => {
    const raw = sessionStorage.getItem(slot)
    if (!raw) return null
    const p = JSON.parse(raw)
    if (
      p.owner !== owner ||
      !/^earn_(publish|pause|resume)$/.test(p.body?.kind) ||
      !/^[0-9a-f]{36}$/.test(p.nonce)
    )
      throw Error('请重新核对工作台请求记录')
    return p
  }
  function forget(nonce) {
    if (stored()?.nonce === nonce) sessionStorage.removeItem(slot)
  }
  function search() {
    cursors = []
    read()
  }
  function open(title, content) {
    if (modal?.open) modal.close()
    const d = el('dialog', { class: 'insurance-dialog earn-dialog', 'aria-label': title })
    modal = d
    d.addEventListener(
      'close',
      () => {
        if (modal === d) modal = null
        d.remove()
      },
      { once: true }
    )
    d.append(
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, title),
        button('关闭', () => d.close(), 'btn small')
      ),
      content
    )
    document.body.append(d)
    d.showModal()
    return d
  }
  function pending() {
    feedback.replaceChildren()
    const q = stored()
    if (q)
      feedback.append(
        el(
          'div',
          { class: 'panel' },
          note('上次操作结果待确认。已入账的将返回原凭证，未入账的将终止原请求。'),
          button(
            '核对上次操作',
            async () => {
              if (busy) return
              busy = true
              try {
                const result = await api('/earn/requests/resolve', 'POST', q.body, q.nonce)
                if (!active) return
                if (
                  result.owner !== owner ||
                  result.operation !== q.nonce ||
                  !['posted', 'abandoned'].includes(result.status)
                )
                  throw Error('结果与原请求不匹配')
                forget(q.nonce)
                feedback.replaceChildren(
                  note(result.item ? '已核对原凭证 ' + result.item.id : '未入账，原请求已终止。')
                )
                search()
              } catch (e) {
                if (active) feedback.append(note(e.message))
              } finally {
                busy = false
              }
            },
            'btn small primary'
          )
        )
      )
  }
  async function commit(body, error, d) {
    if (busy || !active) return
    if (stored()) {
      d.close()
      pending()
      return
    }
    const grant = body.kind === 'sandbox_admin_fund',
      nonce = newNonce()
    busy = true
    error.textContent = '提交中…'
    try {
      if (!grant) sessionStorage.setItem(slot, JSON.stringify({ owner, nonce, body }))
      const r = grant ? await act(body) : await api('/command', 'POST', body, nonce)
      if (!active) return
      if (
        !grant &&
        (r.owner !== owner || 'earn_' + r.state !== body.kind || (body.product && r.product !== body.product))
      )
        throw Error('凭证不匹配')
      if (!grant) forget(nonce)
      feedback.replaceChildren(
        note(grant ? '管理员联调余额已领取。' : earnStates[r.state] + '已完成 · 凭证 ' + r.id)
      )
      d.close()
      product = ''
      search()
    } catch (e) {
      if (!active) return
      if (!grant && (!e.status || e.status >= 500 || e.status === 401)) {
        d.close()
        pending()
        return
      }
      if (!grant) forget(nonce)
      error.textContent = e.message
    } finally {
      busy = false
    }
  }
  function confirm(title, body, pairs, message, submit) {
    const err = el('div', { class: 'bad', role: 'status' })
    const d = open(
      title,
      el(
        'div',
        { class: 'stack' },
        facts(pairs),
        note(message),
        err,
        button(submit, () => commit(body, err, d), 'btn primary earn-submit')
      )
    )
  }
  function grant() {
    const q = info.sandboxGrant
    confirm(
      '领取隔离联调余额',
      { kind: 'sandbox_admin_fund' },
      [
        ['测试 USDT', q.grantUsdt],
        ['每种支付通道的测试人民币', q.grantCnyPerChannel + ' 元']
      ],
      '每个管理员在本隔离账本中限领一次。仅用于联调，无法提现或跨库使用。',
      '确认领取测试余额'
    )
  }
  function gate(p) {
    const enabled = p.state === 'paused'
    confirm(
      enabled ? '恢复申购' : '暂停申购',
      { kind: enabled ? 'earn_resume' : 'earn_pause', product: p.product, revision: p.revision },
      [
        ['产品', p.asset + ' · ' + earnRate(p.bps)],
        ['已申购', p.principal + ' ' + p.asset],
        ['截止', moment(p.ends)]
      ],
      '只改变新申购的开放状态。已持有的本金仍按原利率计奖，顾客可以赎回。',
      '确认变更'
    )
  }
  function publish() {
    const choices = earnAssets.filter((s) => !info.products.some((p) => p.asset === s))
    if (!choices.length) return
    const asset = el(
      'select',
      { name: 'asset' },
      choices.map((s) => option(s, s))
    )
    const cap = el('input', {
      name: 'cap',
      placeholder: '本期申购总上限',
      inputmode: 'decimal',
      maxlength: 19,
      required: true
    })
    const personal = el('input', {
      name: 'personal',
      placeholder: '每人持仓上限',
      inputmode: 'decimal',
      maxlength: 19,
      required: true
    })
    const percent = el('input', {
      name: 'percent',
      inputmode: 'decimal',
      maxlength: 5,
      placeholder: '0.01 至 20',
      required: true
    })
    const term = el(
      'select',
      { name: 'minutes' },
      times.map(([m, label]) => option(m, label))
    )
    term.value = '43200'
    const label = (name, input) => el('label', { class: 'field' }, name, input)
    const free = el('div', { class: 'muted' }),
      reserved = el('strong', { class: 'earn-reserve' }),
      err = el('div', { class: 'bad', role: 'alert' })
    const form = el(
      'form',
      { class: 'stack' },
      label('奖励及本金币种', asset),
      free,
      el(
        'div',
        { class: 'earn-fields' },
        label('总额度', cap),
        label('个人上限', personal),
        label('年化奖励率（%）', percent),
        label('期限', term)
      ),
      reserved,
      note('用当前管理员的资金余额备足满额奖励，结束后退回未用预算。计息与奖励发放不动用顾客本金。'),
      err,
      el('button', { type: 'submit', class: 'btn primary earn-preview' }, '核对发布信息')
    )
    const preview = () => {
      const s = asset.value,
        available = info.funds[s].funding
      free.textContent = '资金账户可用 ' + available + ' ' + s
      reserved.textContent = '所需奖励预算 —'
      err.textContent = ''
      try {
        const body = publication({
          asset: s,
          cap: cap.value.trim(),
          personal: personal.value.trim(),
          percent: percent.value.trim(),
          minutes: Number(term.value)
        })
        reserved.textContent = '所需奖励预算 ' + body.budget + ' ' + s
        if (units(body.budget) > units(available)) throw Error('资金账户余额不足，请先入资')
        return body
      } catch (e) {
        if (cap.value && personal.value && percent.value) err.textContent = e.message
      }
    }
    form.oninput = preview
    form.onsubmit = (e) => {
      e.preventDefault()
      const body = preview()
      if (!body) return
      const s = ' ' + body.asset
      confirm(
        '确认发布活期产品',
        body,
        [
          ['币种', body.asset],
          ['总额度', body.cap + s],
          ['个人上限', body.personal + s],
          ['年化奖励率', earnRate(body.bps)],
          ['发布后生效', term.selectedOptions[0].textContent],
          ['资金账户扣除', body.budget + s]
        ],
        '发布后不能变更利率和期限。可暂停新申购，不能提前拿走已备付的奖励。',
        '确认扣款并发布'
      )
    }
    preview()
    open('发布活期产品', form)
  }
  function detail(r) {
    const customer = ['subscribe', 'redeem', 'collect', 'reward', 'mature'].includes(r.state)
    const s = ' ' + r.asset
    const lines = [
      ['业务类型', earnStates[r.state]],
      ['凭证编号', r.id],
      ['账户 UID', r.owner],
      ['产品编号', r.product],
      ['记录时间', moment(r.created)],
      ['年化奖励率', earnRate(r.bps)],
      ['总额度 / 个人上限', r.cap + ' / ' + r.personal + s],
      ['奖励预算', r.budget + s],
      ['产品截止', moment(r.ends)],
      ['结算至', moment(r.through)]
    ]
    if (r.debit)
      lines.push(
        [customer ? '本金变动' : '奖励专户变动', (r.roll?.amount||r.amount) + s],
        ['扣款 / 入账流水', '#' + r.debit + ' / #' + r.credit]
      )
    if (customer)
      lines.push(
        [r.state === 'subscribe' ? '扣款账户' : '到账账户', r.account === 'spot' ? '现货' : '资金'],
        ['结算后本金', r.principalAfter + s],
        [r.roll?'本次奖励合计':'本次现货奖励', r.reward + s],
        ['本期累计奖励', r.paidAfter + s]
      )
    if(r.roll)lines.push(['复投结果',rollReasons[r.roll.reason]],['复投至活期',r.roll.amount+s],['留在现货',r.roll.spot+s])
    if (r.rewardCredit) lines.push(['拨付 / 奖励到账流水', '#' + r.rewardDebit + ' / #' + r.rewardCredit])
    open(
      '活期业务凭证',
      el(
        'div',
        { class: 'stack' },
        facts(lines),
        el(
          'div',
          { class: 'toolbar' },
          button(
            '账户流水',
            () => walletHistory(r.owner, customer ? 'earn' : 'earn_budget', r.asset),
            'btn small'
          ),
          button(
            '同产品记录',
            () => {
              modal.close()
              uid.value = id.value = op.value = coin.value = ''
              product = r.product
              search()
            },
            'btn small'
          )
        )
      )
    )
  }
  async function read() {
    const turn = ++version,
      q = new URLSearchParams({ scope: 'platform' })
    for (const [k, v] of Object.entries({
      product,
      uid: uid.value.trim(),
      id: id.value.trim(),
      op: op.value,
      asset: coin.value,
      before: cursors.at(-1)
    }))
      if (v) q.set(k, v)
    try {
      const [current, page] = await Promise.all([api('/earn'), api('/earn/history?' + q)])
      if (!active || version !== turn) return
      if (
        current.scope !== 'platform' ||
        page.scope !== 'platform' ||
        page.owner !== owner || !Array.isArray(page.items) || !page.items.every(rolls.entry) ||
        current.owner !== owner
      )
        throw Error('当前登录账户已变更')
      info = current
      const grantReady = info.sandboxGrant && !info.sandboxGrant.claimed
      const tools = el(
        'div',
        { class: 'toolbar' },
        grantReady ? button('领取管理员联调余额', grant, 'btn small earn-grant') : null,
        current.products.length < 5 ? button('发布产品', publish, 'btn small primary earn-publish') : null
      )
      listing.replaceChildren(
        el('div', { class: 'panel-head' }, el('h2', {}, '活期产品'), tools),
        note('按实际持有时间发放同币种奖励，到期本金自动转回现货账户。'),
        current.products.length
          ? table(
              current.products,
              [
                ['asset', '币种'],
                ['state', '申购状态', (v) => states[v]],
                ['bps', '年化奖励率', earnRate],
                ['holders', '持有人'],
                ['principal', '本金 / 额度', (v, r) => v + ' / ' + r.cap],
                ['paid', '已发奖励'],
                ['reserve', '剩余预算'],
                ['ends', '截止时间', moment]
              ],
              (p) => [
                button(
                  '记录',
                  () => {
                    uid.value = id.value = op.value = coin.value = ''
                    product = p.product
                    search()
                  },
                  'btn small'
                ),
                p.state === 'settling'
                  ? null
                  : button(p.state === 'paused' ? '恢复' : '暂停', () => gate(p), 'btn small earn-gate')
              ]
            )
          : note('暂无产品。先核对管理员资金账户余额，再发布本期产品。')
      )
      const pager = el(
        'div',
        { class: 'toolbar' },
        product
          ? button(
              '全部产品',
              () => {
                product = ''
                search()
              },
              'btn small'
            )
          : null,
        cursors.length
          ? button(
              '上一页',
              () => {
                cursors.pop()
                read()
              },
              'btn small'
            )
          : null,
        '第 ' + (cursors.length + 1) + ' 页',
        page.next
          ? button(
              '下一页',
              () => {
                cursors.push(page.next)
                read()
              },
              'btn small'
            )
          : null
      )
      records.replaceChildren(
        el('div', { class: 'panel-head' }, note(product ? '产品 ' + product : '按入账时间倒序'), pager),
        table(
          page.items,
          [
            ['created', '时间', moment],
            ['id', '凭证', short],
            ['owner', '账户 UID', short],
            ['state', '业务类型', (v,r) => r.roll?(v==='collect'?'本次复投':'自动复投结算'):earnStates[v]],
            ['asset', '币种'],
            ['amount', '本金或预算变动', (v, r) => (r.debit ? r.roll?.amount||v : '—')],
            ['reward', '发放奖励', (v) => (v === '0' ? '—' : v)],
            ['roll','留在现货',v=>v?v.spot:'—']
          ],
          (r) => button('查看凭证', () => detail(r), 'btn small earn-detail')
        )
      )
    } catch (e) {
      if (active && version === turn)
        records.replaceChildren(note(e.message), button('重试', read, 'btn small'))
    }
  }
  pending()
  read()
  return () => {
    active = false
    version++
    modal?.close()
  }
}
