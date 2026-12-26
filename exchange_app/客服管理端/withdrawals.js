import { api, session } from './api.js'
import { el, button, date, table, note, empty } from './ui.js'

const states = {
  review: '待审核',
  sign: '待托管签名',
  broadcast: '等待链上确认',
  done: '已到账',
  refunded: '已退回',
  declined: '审核退回',
  cancelled: '用户撤销'
}
const network = { ERC20: 'Ethereum (ERC20)', TRC20: 'TRON (TRC20)', BTC: 'Bitcoin', SOL:'Solana', BSC: 'BNB Smart Chain' }
export function withdrawalQueue(host) {
  const token = session(),
    list = el('div'),
    active = new Set()
  let alive = true,
    revision = 0,
    before = null,
    entries = [],
    filter = 'review',
    reference = ''
  const valid = () => alive && session() === token
  function modal(title) {
    const dialog = el('dialog', { class: 'payout-dialog', 'aria-label': title }),
      body = el('div', { class: 'stack' }),
      err = el('div', { class: 'bad', role: 'alert' })
    dialog.append(
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, title),
        button('关闭', () => dialog.close(), 'btn small')
      ),
      body,
      err
    )
    document.body.append(dialog)
    active.add(dialog)
    dialog.addEventListener(
      'close',
      () => {
        active.delete(dialog)
        dialog.remove()
      },
      { once: true }
    )
    dialog.showModal()
    return { dialog, body, err }
  }
  function solBalance() {
    const m = modal('SOL 出款钱包余额')
    const amount = value => {
      const n = BigInt(value), whole = n / 1000000000n
      const decimals = (n % 1000000000n).toString().padStart(9, '0').replace(/0+$/, '')
      return whole.toString() + (decimals ? '.' + decimals : '') + ' SOL'
    }
    async function read() {
      m.body.replaceChildren(note('正在读取最终确认余额…'))
      m.err.textContent = ''
      try {
        const s = await api('/withdrawals/sol-custody')
        if (!valid() || !m.dialog.open) return
        if (!s.configured) {
          m.body.replaceChildren(note('当前服务尚未配置 Solana 出款钱包或核验节点。'))
          return
        }
        const fields = [
          ['最终链上余额', amount(s.balanceLamports)], ['在途出款预留（含网络费）', amount(s.reservedLamports)],
          ['扣除在途预留后', amount(s.remainingLamports)], ['在途申请', String(s.pending)+' 笔'],
          ['未占用 nonce 账户', s.unreservedNonces+' / '+s.configuredNonces]
        ]
        if (s.shortfallLamports !== '0') fields.push(['预留资金缺口',amount(s.shortfallLamports)])
        if (s.chainHold) fields.push(['链上资金状态','最终槽位复核中'])
        m.body.replaceChildren(note('Solana · 最终确认槽位 '+s.finalizedSlot),
          el('code',{class:'payout-address'},s.source),
          el('dl',{class:'sol-custody-balances'},...fields.flatMap(([label,value])=>[el('dt',{},label),el('dd',{},value)])),
          button('刷新余额',read,'btn small'))
      } catch (e) {
        if (valid() && m.dialog.open) {m.err.textContent=e.message;m.body.replaceChildren(button('重新读取',read,'btn small'))}
      }
    }
    read()
  }
  function facts(r) {
    return el(
      'div',
      { class: 'stack' },
      el('strong', {}, r.amount + ' ' + r.asset + ' 到账'),
      note(
        network[r.network] + ' · 手续费 ' + r.fee + ' ' + r.asset + ' · 扣款 ' + r.total + ' ' + r.asset
      ),
      el('code', { class: 'payout-address' }, r.address),
      r.addressAuthorization && note('申请时地址校验 · '+(r.addressAuthorization.enabled
        ? '白名单 '+r.addressAuthorization.label+' · '+(r.addressAuthorization.lockHours ? '新地址锁定 '+r.addressAuthorization.lockHours+' 小时' : '新地址不锁定')
        : '白名单未开启')+' · 第 '+r.addressAuthorization.revision+' 版'),
      note('客户 ' + r.owner + ' · 编号 ' + r.id)
    )
  }
  function exportIntent(pkg) {
    const m = modal(pkg.intent.action === 'void' ? '撤销交易签名指令' : '出款签名指令'),
      i = pkg.intent
    const value = JSON.stringify(pkg, null, 2)
    m.body.append(
      el(
        'strong',
        {},
        i.action === 'void' ? (i.network === 'SOL' ? '推进 nonce 以撤销原付款' : '转回原托管地址') : '到账 ' + i.amount + ' ' + i.asset
      ),
      note(network[i.network] + (i.network === 'SOL' ? ' · 核对槽位 '+i.anchorSlot : i.network === 'BTC' ? ' · 输入 ' + i.inputs.length + ' 笔' : i.network === 'TRC20' ? ' · 引用区块 ' + i.refHeight : ' · 交易序号 ' + i.nonce) + ' · 版本 ' + i.revision),
      el('code', { class: 'payout-address' }, '出款 ' + i.source),
      ...(i.action==='void' && i.network==='SOL' ? [] : [el('code', { class: 'payout-address' }, '收款 ' + (i.action === 'void' ? i.source : i.address))]),
      ...(i.network==='SOL' ? [el('code',{class:'payout-address'},'Nonce 账户 '+i.nonceAccount),el('code',{class:'payout-address'},'持久 nonce '+i.durableNonce)] : []),
      note(i.network === 'SOL' ? '网络费 '+i.feeLamports+' lamports · 上限 '+i.maxFeeLamports+' lamports' : i.network === 'BTC' ? '矿工费 ' + i.minerFeeSat + ' sat · 目标费率 ' + i.feeRateSatVb + ' sat/vB' : i.network === 'TRC20' ? '能量费上限 ' + i.feeLimitSun + ' SUN · 到期 ' + date(i.expiresMs / 1000) :
        'Gas 上限 ' + i.gasLimit + ' · 单价 ' + i.gasPriceWei + ' wei'),
      el('code', { class: 'payout-address' }, '签名摘要 ' + pkg.signingHash),
      button(
        '下载离线签名指令',
        () => {
          const url = URL.createObjectURL(new Blob([value], { type: 'application/json' })),
            a = el('a', { href: url, download: i.withdrawal + '-v' + i.revision + '.json' })
          a.click()
          setTimeout(() => URL.revokeObjectURL(url), 1000)
        },
        'btn primary'
      )
    )
  }
  async function detail(row) {
    const m = modal('提币审核与回执'),
      base = '/withdrawals/' + row.id
    const submit = (name, fn) =>
      button(
        name,
        async (e) => {
          const buttons = m.dialog.querySelectorAll('button')
          buttons.forEach((b) => {
            b.disabled = true
          })
          m.err.textContent = ''
          try {
            await fn()
            if (valid() && m.dialog.open) {
              m.dialog.close()
              await load(true)
            }
          } catch (ex) {
            if (valid() && m.dialog.open) m.err.textContent = ex.message
          } finally {
            buttons.forEach((b) => {
              b.disabled = false
            })
          }
        },
        'btn'
      )
    try {
      const { item: r, attempts, rechecks } = await api(base)
      if (!valid() || !m.dialog.open) return
      m.body.append(facts(r), note(states[r.state] + ' · ' + date(r.updated)))
      if (r.reason) m.body.append(note(r.reason))
      const tron = r.network === 'TRC20', bitcoin = r.network === 'BTC', solana = r.network==='SOL'
      if(solana && r.chainHold) m.body.append(note('最终确认槽位正在复核'))
      if (bitcoin && r.revision) m.body.append(note((r.chainHold ? '已结区块正在复核 · ' : '') + '链上确认 ' + r.confirmations + ' / ' + r.requiredConfirmations))
      if (r.expiresMs) m.body.append(note('签名到期 ' + date(r.expiresMs / 1000)))
      if (r.verifiedThrough != null && r.block == null)
        m.body.append(note('已核验至固化区块 ' + r.verifiedThrough))
      if (r.broadcastStopped) m.body.append(note('平台已停止广播，按固化链上的实际结果结算。'))
      if (r.block != null)
        m.body.append(
          note((solana ? '最终确认槽位 ' : r.tronStage === 'expired' ? '到期核验区块 ' : '最终确认区块 ') + r.block + ' · 实付网络费 ' + r.networkFee + ' ' + r.networkFeeUnit),
          el('code', { class: 'payout-address' }, r.blockHash)
        )
      if (attempts.length)
        m.body.append(
          table(attempts, [
            ['revision', '版本'],
            ['action', '用途', (a) => (a === 'pay' ? '出款' : bitcoin ? '转回托管' : '同序号撤销')],
            ['txHash', '交易哈希'],
            ['nodeNote', '节点反馈']
          ])
        )
      if (solana && rechecks?.length)
        m.body.append(el('h3',{},'最终槽位复核'),table(rechecks,[['at','核对时间',date],['fromSlot','原槽位'],['slot','核实槽位'],['revision','版本'],
          ['sameOutcome','资金结果',same=>same?'与原结算相符':'资金已保护，待人工复核'],['txHash','实际签名']]))
      const reason = el('input', { placeholder: '退回或链上撤销原因', maxlength: 240 })
      const feeRate = el('input', { placeholder: '矿工费率 sat/vB（留空采用平台设置）', type: 'number', min: 1, step: 1 })
      async function prepare(action) {
        let custom = {}
        if (bitcoin && feeRate.value.trim()) {
          const rate = Number(feeRate.value)
          if (!Number.isSafeInteger(rate) || rate <= 0) throw Error('请输入正整数费率')
          custom = { feeRateSatVb: rate }
        }
        const p = await api(base + '/prepare', 'POST', {
          action,
          revision: r.revision,
          reason: reason.value.trim(), ...custom
        })
        if (valid() && m.dialog.open && p.intent) exportIntent(p)
      }
      if (bitcoin && ['review','sign','broadcast'].includes(r.state)) m.body.append(feeRate)
      if (r.state === 'review') {
        m.body.append(
          reason,
          el(
            'div',
            { class: 'row' },
            submit('批准并生成签名指令', () => prepare('approve')),
            submit('退回申请并解冻', () =>
              api(base + '/decision', 'POST', { action: 'decline', reason: reason.value.trim() })
            )
          )
        )
      } else if (['sign', 'broadcast'].includes(r.state)) {
        if (tron && (r.broadcastStopped || r.expiresMs <= Date.now() || r.tronStage === 'found')) return
        const raw = el('textarea', {
          rows: 3,
          placeholder: '粘贴离线签名回执 JSON 或完整的已签名交易',
          maxlength: bitcoin ? 32768 : 4096
        })
        m.body.append(
          button('查看当前签名指令', async () => {
            try {
              const p = await api(base + '/intent')
              if (valid() && m.dialog.open) exportIntent(p)
            } catch (e) {
              m.err.textContent = e.message
            }
          }),
          raw,
          submit('核验签名并提交', async () => {
            let input = { raw: raw.value.trim(), revision: r.revision }
            if (input.raw.startsWith('{')) {
              input = JSON.parse(input.raw)
              if (input.withdrawal !== r.id) throw Error('签名回执属于其他提币申请')
            }
            await api(base + '/signed', 'POST', { raw: input.raw, revision: input.revision })
          }),
          reason,
          el(
            'div',
            { class: 'row' },
            ...(!tron && !solana ? [submit(bitcoin ? '提高矿工费' : '提高 Gas 单价', () => prepare('bump'))] : []),
            ...(solana && r.revision===2 ? [] : [submit(solana ? '生成 nonce 撤销指令' : tron ? '停止平台广播并等待核验' : bitcoin ? '生成退回托管签名指令' : '生成同序号撤销指令', () => prepare('void'))])
          )
        )
      }
    } catch (e) {
      if (valid() && m.dialog.open) m.err.textContent = e.message
    }
  }
  function draw() {
    list.replaceChildren(
      entries.length
        ? table(
            entries,
            [
              ['created', '申请时间', date],
              ['asset', '币种'],
              ['network', '网络', (v) => network[v]],
              ['amount', '到账数量'],
              ['fee', '手续费'],
              ['state', '进度', (v) => states[v]]
            ],
            (r) => button('查看提币', () => detail(r), 'btn small')
          )
        : empty('当前筛选下没有提币申请')
    )
    if (before) list.append(button('更早的申请', () => load(false), 'btn small'))
  }
  async function load(reset) {
    const version = ++revision
    try {
      const q = new URLSearchParams()
      if (reference) q.set('reference', reference)
      if (filter) q.set('state', filter)
      if (!reset && before) q.set('before', before)
      const r = await api('/withdrawals/staff?' + q)
      if (!valid() || version !== revision) return
      entries = reset ? r.items : entries.concat(r.items)
      before = r.next
      draw()
    } catch (e) {
      if (valid() && version === revision)
        list.replaceChildren(el('p', { class: 'bad', role: 'alert' }, e.message))
    }
  }
  const select = el(
    'select',
    { 'aria-label': '提币状态' },
    ...Object.entries({ '': '全部状态', ...states }).map(([value, label]) =>
      el('option', { value }, label)
    )
  )
  select.value = filter
  select.onchange = () => {
    filter = select.value
    load(true)
  }
  const lookup = el('input', { placeholder: '提币编号或链上交易哈希', 'aria-label': '查询提币' })
  const search = el(
    'form',
    { class: 'row' },
    lookup,
    el('button', { type: 'submit', class: 'btn small' }, '查询')
  )
  search.onsubmit = (e) => {
    e.preventDefault()
    reference = lookup.value.trim()
    if (reference) {
      select.value = ''
      filter = ''
    }
    load(true)
  }
  host.replaceChildren(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '链上提币'),
        button('SOL 出款余额',solBalance,'btn small'),
        button(
          '提币对账',
          async () => {
            const m = modal('提币账本对账')
            try {
              const r = await api('/withdrawals/reconciliation')
              if (valid() && m.dialog.open) {
                m.body.append(
                  el('strong', {}, '差异 ' + r.summary.mismatches + ' 项'),
                  note('已核对 ' + r.summary.requests + ' 笔申请'),
                  note('地址授权回执 '+(r.summary.addressReceipts || 0)+' 笔 · 地址校验差异 '+(r.summary.addressDifferences || 0)+' 项')
                )
                if (r.issues.length)
                  m.body.append(
                    table(r.issues, [
                      ['check', '差异'],
                      ['id', '申请编号'],
                      ['owner', '账户']
                    ])
                  )
              }
            } catch (e) {
              m.err.textContent = e.message
            }
          },
          'btn small'
        ),
        select
      ),
      search,
      list
    )
  )
  load(true)
  return () => {
    alive = false
    for (const d of active) d.close()
  }
}
