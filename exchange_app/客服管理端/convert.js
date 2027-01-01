import { smallExchange } from './small-exchange.js'
import { api, act, session } from './api.js'
import { el, table, button, dialog, note, beijingTime } from './ui.js'
const coins = ['USDT', 'BTC', 'ETH', 'BNB', 'SOL']
const modes = { instant: '即时', limit: '限价', recurring: '定期' }
const states = {
  active: '执行中',
  paused: '已暂停',
  filled: '已成交',
  cancelled: '已取消',
  expired: '已到期',
  restricted: '因账户保护结束'
}
const actions = {
  filled: '成交',
  created: '创建',
  resumed: '恢复',
  skipped: '跳过',
  paused: '暂停',
  cancelled: '取消',
  expired: '到期',
  restricted: '受限结束'
}
const names = { funding: '资金账户', spot: '现货账户', convert_inventory: '闪兑库存' }
function amountText(input) {
  if (typeof input !== 'string' || !/^(?:\d+(?:\.\d{0,8})?|\.\d{1,8})$/.test(input) || input.length > 22)
    throw Error('请输入最多八位小数的正数')
  const [whole, fraction = ''] = input.split('.')
  const base = whole.replace(/^0+(?=\d)/, '') || '0'
  const tail = fraction.replace(/0+$/, '')
  const result = base + (tail ? '.' + tail : '')
  if (result === '0') throw Error('数量必须大于零')
  return result
}
export function convertDesk(host, owner, sandbox = false) {
  let live = true,
    version = 0,
    tab = 'history',
    trail = [],
    next = null
  const recovery = el('div', { class: 'inventory-recovery' })
  const pendingKey = 'exchange.staff.convert.v1/' + owner
  const originalSession = session()
  let working = false
  function pending() {
    try {
      return JSON.parse(localStorage.getItem(pendingKey) || 'null')
    } catch {
      return { invalid: true }
    }
  }
  function validEntry(e) {
    return (
      /^[0-9a-f]{32}$/.test(e?.nonce || '') &&
      e.body?.kind === 'convert_inventory' &&
      ['add', 'remove'].includes(e.body.direction) &&
      coins.includes(e.body.asset) &&
      typeof e.body.quantity === 'string' &&
      e.body.quantity.length <= 22 &&
      /^(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(e.body.quantity)
    )
  }
  function current() {
    return live && session() === originalSession
  }
  function showPending() {
    recovery.replaceChildren()
    const e = pending()
    if (!e) return
    if (!validEntry(e)) {
      recovery.append(
        note('本机划转记录不完整，请先在「我的库存划转」核对实际入账。'),
        button('查看库存划转', () => setTab('inventory')),
        button('清除本机损坏的记录', () => {
          if (!current() || validEntry(pending())) return
          localStorage.removeItem(pendingKey)
          showPending()
        })
      )
      return
    }
    const title = e.body.direction === 'add' ? '划入库存' : '退回资金账户'
    recovery.append(
      el('strong', {}, '待核对的库存划转'),
      note(title + ' · ' + e.body.quantity + ' ' + e.body.asset + ' · 操作编号 ' + e.nonce),
      el(
        'div',
        { class: 'row' },
        ...[
          ['receipt', '查询原回报'],
          ['send', '按原请求重试'],
          ['abandon', '结束原请求']
        ].map(([action, label]) => {
          const b = button(label, () => recoverInventory(e, action))
          b.disabled = working
          return b
        })
      )
    )
  }
  async function recoverInventory(e, action) {
    if (!validEntry(e) || working || !current() || pending()?.nonce !== e.nonce) return
    working = true
    showPending()
    try {
      let r =
        action === 'send'
          ? await api('/command', 'POST', e.body, e.nonce)
          : await api('/convert/requests/' + action, 'POST', e.body, e.nonce)
      if (!current() || pending()?.nonce !== e.nonce) return
      if (action !== 'send') {
        if (
          r.owner !== owner ||
          r.operation !== e.nonce ||
          !['missing', 'abandoned', 'posted'].includes(r.status)
        )
          throw Error('库存回报与原操作不符')
        if (r.status === 'missing') {
          status.replaceChildren(note('尚未收到划转回报，可重试或结束原请求'))
          return
        }
        if (r.status === 'abandoned') {
          localStorage.removeItem(pendingKey)
          status.replaceChildren(note('原库存划转请求已结束'))
          return
        }
        r = r.item
      }
      if (
        !r?.id ||
        r.owner !== owner ||
        r.asset !== e.body.asset ||
        r.direction !== e.body.direction ||
        r.quantity !== e.body.quantity
      )
        throw Error('库存回报与原划转条款不符')
      localStorage.removeItem(pendingKey)
      status.replaceChildren(note('库存划转回执 ' + r.id))
      await load()
    } catch (error) {
      if (current()) status.replaceChildren(note(error.message || '请核对原库存划转'))
    } finally {
      working = false
      if (current()) showPending()
    }
  }
  const status = el('div', { role: 'status' }),
    content = el('div', {}),
    stock = el('div', {})
  const small=smallExchange({refresh:()=>setTab('small'),receipt,current})
  function setTab(t) {
    tab = t
    trail = []
    load()
  }
  function sandboxControls(profile) {
    if(!sandbox || profile?.user?.id!==owner || profile.user.role!=='admin' || !profile.sandbox) return []
    const funds=profile.sandbox
    function grant(trading){
      const assets=trading ? funds.trading.assets.map(t=>t.amount+' '+t.asset).join('、') :
        funds.grantUsdt+' USDT 和每种支付通道 '+funds.grantCnyPerChannel+' 元测试余额'
      dialog(trading?'领取隔离联调交易币':'领取隔离联调余额',[],'确认领取',async()=>{
        if(!current())throw Error('请在原管理员账户操作')
        const result=await act({kind:trading?'sandbox_trade_assets':'sandbox_admin_fund'})
        if(!current())return
        if(!result?.claimed)throw Error('请刷新核对本次领取结果')
        status.replaceChildren(note('已领取测试资产。请点「划入库存」核对币种和数量。'))
        await load()
      },note('本账户将领取 '+assets+'。同一隔离库的所有入口共用一次领取额度，仅供联调。领取后需单独划入闪兑库存。'))
    }
    const actions=[]
    if(funds.trading && !funds.trading.claimed)actions.push(button('领取四种测试币',()=>grant(true),'btn small stock-test-assets'))
    if(!funds.claimed)actions.push(button('领取测试 USDT',()=>grant(false),'btn small stock-test-funds'))
    if(!actions.length)actions.push(el('small',{class:'muted stock-claimed'},'测试资产已领取，划入库存后可用于兑换。'))
    return actions
  }
  function change(direction) {
    dialog(
      direction === 'add' ? '从我的资金账户划入闪兑库存' : '退回我的资金账户',
      [
        { key: 'asset', label: '币种', options: coins.map((c) => [c, c]) },
        { key: 'quantity', label: '数量', placeholder: '最多八位小数' }
      ],
      '确认划转',
      async (form) => {
        if (!current()) throw Error('请在原管理员账户确认')
        if (pending()) throw Error('请先核对上一笔库存划转')
        const body = {
          kind: 'convert_inventory',
          direction,
          asset: form.asset,
          quantity: amountText(form.quantity)
        }
        const nonce = Array.from(crypto.getRandomValues(new Uint8Array(16)), (n) =>
          n.toString(16).padStart(2, '0')
        ).join('')
        const entry = { nonce, body }
        localStorage.setItem(pendingKey, JSON.stringify(entry))
        await recoverInventory(entry, 'send')
      }
    )
  }
  function deposit() {
    dialog(
      '分配本账户入金地址',
      [
        {
          key: 'network',
          label: '网络',
          options: [
            ['ERC20', 'Ethereum'],
            ['TRC20', 'TRON'],
            ['BTC', 'Bitcoin'],
            ['BSC', 'BNB Smart Chain'],
            ['SOL', 'Solana']
          ]
        }
      ],
      '获取地址',
      async (f) => {
        const r = await act({ kind: 'address', network: f.network })
        if (live)
          status.replaceChildren(
            el('strong', {}, r.network + ' 本账户充值地址'),
            el('p', { class: 'mono' }, r.address)
          )
      }
    )
  }
  function verify() {
    dialog(
      '核对本账户入金',
      [
        {
          key: 'network',
          label: '网络',
          options: ['ERC20', 'TRC20', 'BTC', 'BSC', 'SOL'].map((c) => [c, c])
        },
        { key: 'txid', label: '链上交易哈希或签名' }
      ],
      '核验到账',
      async (form) => {
        const r = await api('/deposits/verify', 'POST', form)
        if (live) {
          status.replaceChildren(note(r.new ? '已核验入账，请查看资金账户余额' : '已核验该笔记录'))
          await load()
        }
      }
    )
  }
  async function audit() {
    const mark = version
    try {
      const r = await api('/staff/convert/audit')
      if (live && mark === version)
        status.replaceChildren(
          el('strong', {}, '闪兑账本差异 ' + r.mismatches + ' 项'),
          note(
            `成交 ${r.fills} 笔 · 计划 ${r.plans} 份 · 资金流水差异 ${r.postingDifferences} · 授权差异 ${r.authorizationDifferences} · 报价差异 ${r.priceDifferences} · 周期差异 ${r.scheduleDifferences} · 小额兑换 ${r.smallBatches} 批 · 批次差异 ${r.smallDifferences}`
          )
        )
    } catch (e) {
      if (live) status.replaceChildren(note(e.message))
    }
  }
  async function receipt(id) {
    const mark = version
    try {
      const r = await api('/convert/fills/' + encodeURIComponent(id))
      if (!live || mark !== version) return
      const f = r.fill,
        m = el('dialog', { class: 'convert-receipt', 'aria-label': '闪兑成交回执' })
      m.append(
        el(
          'div',
          { class: 'panel-head' },
          el('h2', {}, '闪兑成交回执'),
          button('关闭', () => m.close(), 'btn small')
        ),
        el('strong', {}, f.pay + ' ' + f.pair.from + ' → ' + f.receive + ' ' + f.pair.to),
        note('成交编号 ' + f.id),
        ...(f.smallBatch?[note('小额兑换批次 '+f.smallBatch)]:[]),
        note('支付账户 ' + names[f.pair.payWallet] + ' · 到账账户 ' + names[f.pair.receiveWallet]),
        note('参考价 ' + f.fromPrice + ' / ' + f.toPrice + ' USDT · ' + (f.smallBatch?'小额兑换服务费 ':'报价点差 ') + f.spreadBps / 100 + '%'),
        note('顾客 ' + f.owner + ' · 库存提供方 ' + f.dealer),
        note(beijingTime(f.atMs)),
        table(r.movements, [
          ['reason', '资金记录'],
          ['wallet', '钱包', (x) => names[x] || x],
          ['asset', '币种'],
          ['free', '可用变动'],
          ['held', '冻结变动'],
          ['freeAfter', '操作后可用'],
          ['heldAfter', '操作后冻结']
        ])
      )
      document.body.append(m)
      m.addEventListener('close', () => m.remove(), { once: true })
      m.showModal()
    } catch (e) {
      if (live) status.replaceChildren(note(e.message))
    }
  }
  async function load() {
    const mark = ++version,
      scope = tab,
      anchor = trail.at(-1)
    let endpoint =
      scope === 'small' ? small.path() : scope === 'inventory'
        ? '/staff/convert/inventory?'
        : scope === 'plans'
          ? '/convert/plans?scope=platform&'
          : '/convert/history?scope=platform&'
    try {
      const [inv, rows, profile] = await Promise.all([
        api('/staff/convert/inventory?limit=1'),
        api(endpoint + 'limit=20' + (anchor ? '&before=' + encodeURIComponent(anchor) : '')),
        sandbox ? api('/me?positions=paged&c2c=paged') : null
      ])
      if (!live || mark !== version) return
      const balance = (asset, wallet) =>
        inv.balances.find((b) => b.wallet === wallet && b.asset === asset)?.free || '0'
      stock.replaceChildren(
        el('h2', {}, '本账户兑换库存'),
        table(
          coins.map((asset) => ({
            asset,
            free: balance(asset, 'funding'),
            stock: balance(asset, 'convert_inventory')
          })),
          [
            ['asset', '币种'],
            ['free', '资金账户可用'],
            ['stock', '已划入库存']
          ]
        ),
        el(
          'div',
          { class: 'row' },
          button('划入库存', () => change('add'), 'btn primary'),
          button('退回资金账户', () => change('remove')),
          ...(sandbox ? sandboxControls(profile) :
            [button('获取入金地址', deposit),button('核对链上入金', verify)]),
          button('核对闪兑账本', audit)
        )
      )
      next = rows.next
      const grid =
        scope === 'small' ? small.results(rows,owner) : scope === 'inventory'
          ? table(rows.items, [
              ['id', '划转编号'],
              ['asset', '币种'],
              ['direction', '方向', (x) => (x === 'add' ? '划入' : '退回')],
              ['quantity', '数量'],
              ['atMs', '时间', beijingTime]
            ])
          : scope === 'plans'
            ? table(rows.items, [
                ['id', '计划编号'],
                ['owner', '账户'],
                ['mode', '方式', (x) => modes[x]],
                ['pair', '币种', (p) => p.from + ' → ' + p.to],
                ['quantity', '单期支付'],
                ['state', '状态', (x) => states[x]]
              ])
            : table(
                rows.items,
                [
                  ['owner', '账户'],
                  ['mode', '方式', (x,r) => r.smallBatch?'小额兑换':modes[x]],
                  ['action', '动态', (x) => actions[x]],
                  ['pay', '支付', (_, r) => r.pay + ' ' + r.from],
                  ['receive', '到账', (_, r) => (r.receive ? r.receive + ' ' + r.to : '—')],
                  ['atMs', '时间', beijingTime]
                ],
                (r) => (r.fill ? [button('成交回执', () => receipt(r.fill), 'btn small')] : [])
              )
      content.replaceChildren(
        el(
          'div',
          { class: 'row' },
          ...Object.entries({
            history: '平台兑换流水',
            small: '小额兑换',
            plans: '平台兑换计划',
            inventory: '我的库存划转'
          }).map(([k, v]) => button(v, () => setTab(k), 'btn' + (k === scope ? ' primary' : '')))
        ),
        grid,
        el(
          'div',
          { class: 'row' },
          ...(trail.length
            ? [
                button('上一页', () => {
                  trail.pop()
                  load()
                })
              ]
            : []),
          ...(next
            ? [
                button('下一页', () => {
                  trail.push(next)
                  load()
                })
              ]
            : [])
        )
      )
    } catch (e) {
      if (live && mark === version) status.replaceChildren(note(e.message))
    }
  }
  host.replaceChildren(recovery, stock, status, content)
  load()
  showPending()
  if (pending()) recoverInventory(pending(), 'receipt')
  return () => {
    live = false
    small.dispose()
    version++
  }
}
