import { api, session } from './api.js'
import { el, table, button, note, beijingTime, detailPanel } from './ui.js'
import { ledgerAudit, walletHistory, walletName } from './ledger.js'
import { transferChecker, transferCoins } from '../shared/security/transfer-batch.js'
const check = transferChecker()
const short = (id) => el('span', { title: id }, id.slice(0, 8) + '…' + id.slice(-6))
const coins = (_, r) => [...new Set(r.terms.items.map((s) => s.asset))].join(' / ')
export function transferDesk(host, owner) {
  const current = session()
  let active = true,
    version = 0,
    filters = {},
    modal
  const alive = () => active && session() === current
  const uid = el('input', { 'aria-label': '顾客 UID', placeholder: '顾客 UID', maxlength: 64 })
  const reference = el('input', {
    'aria-label': '批次或单笔编号',
    placeholder: '批次号或单笔划转编号',
    maxlength: 64
  })
  const asset = el(
    'select',
    { 'aria-label': '划转币种' },
    el('option', { value: '' }, '全部币种'),
    transferCoins.map((x) => el('option', { value: x }, x))
  )
  const form = el(
    'form',
    {
      class: 'toolbar transfer-query',
      onsubmit: (e) => {
        e.preventDefault()
        search()
      }
    },
    uid,
    reference,
    asset,
    el('button', { type: 'submit', class: 'btn primary small' }, '查询'),
    button(
      '重置',
      () => {
        form.reset()
        search()
      },
      'btn small'
    )
  )
  const area = el('section', { class: 'panel transfer-list', 'aria-live': 'polite' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '批量划转'),
        button('核对资金总账', ledgerAudit, 'btn small')
      ),
      note('按入账时间倒序。用任意单笔编号查询整批，或按币种筛选包含该资产的批次。'),
      form
    ),
    area
  )
  function search() {
    filters = {}
    if (uid.value.trim()) filters.uid = uid.value.trim()
    if (reference.value.trim()) filters.reference = reference.value.trim()
    if (asset.value) filters.asset = asset.value
    load([])
  }
  function inspect(r) {
    if (!alive()) return
    const panel = detailPanel('批量划转回执')
    modal = panel.modal
    modal.classList.add('transfer-review')
    const lines = r.terms.items.map((s, i) => ({ ...s, ...r.postings[i] }))
    panel.body.replaceChildren(
      el(
        'div',
        { class: 'stack' },
        el(
          'div',
          {},
          el('strong', {}, r.postings.length + ' 笔已入账 · ' + beijingTime(r.atMs)),
          note('批次号 ' + r.id),
          note('顾客 UID ' + r.owner)
        ),
        table(lines, [
          ['reference', '划转编号', short],
          ['from', '划出', walletName],
          ['to', '划入', walletName],
          ['amount', '数量', (n, l) => n + ' ' + l.asset],
          ['debit', '划出 / 划入流水', (v, l) => '#' + v + ' / #' + l.credit]
        ]),
        el('strong', {}, '批次入账时的账户变化'),
        table(
          r.terms.balances,
          [
            ['wallet', '账户', walletName],
            ['asset', '币种'],
            ['free', '原可用'],
            ['after', '入账后可用'],
            ['held', '冻结不变']
          ],
          (line) => button('账户流水', () => walletHistory(r.owner, line.wallet, line.asset), 'btn small')
        ),
        note('账户流水显示该币种的完整历史。顾客咨询单笔划转时，客服仅可查看所选凭证。')
      )
    )
  }
  async function load(trail) {
    const v = ++version
    const f = { ...filters }
    if (trail.length) f.before = trail.at(-1)
    area.replaceChildren(note('正在读取划转记录…'))
    try {
      const page = await api(
        '/wallets/transfers?' + new URLSearchParams({ scope: 'platform', limit: 20, ...f })
      )
      if (!alive() || v !== version) return
      if (!check.page(page, owner, 'platform', f)) throw Error('批次或账户变动核对失败')
      area.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          el('h2', {}, '入账记录'),
          el(
            'div',
            { class: 'row' },
            trail.length ? button('上一页', () => load(trail.slice(0, -1)), 'btn small') : null,
            note('第 ' + (trail.length + 1) + ' 页'),
            page.next ? button('下一页', () => load([...trail, page.next]), 'btn small') : null
          )
        ),
        page.items.length
          ? table(
              page.items,
              [
                ['atMs', '入账时间', beijingTime],
                ['owner', '顾客 UID', short],
                ['id', '批次编号', short],
                ['terms', '币种', coins],
                ['postings', '笔数', (v) => v.length]
              ],
              (r) => button('核对明细', () => inspect(r), 'btn small transfer-detail')
            )
          : note('当前查询没有已入账的批次')
      )
    } catch (e) {
      if (alive() && v === version)
        area.replaceChildren(
          note(e.message),
          button('重试', () => load(trail))
        )
    }
  }
  load([])
  return () => {
    active = false
    modal?.close()
  }
}
