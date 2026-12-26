import { dailyInterest } from './interest-days.js'
import { api, session } from './api.js'
import { button, date, detailPanel, el, note, table, beijingTime } from './ui.js'

export const creditLabels = { MARGIN_BUY: '自动借款', AUTO_REPAY: '自动还款', AUTO_BORROW_REPAY: '自动借还' }
export const loanSources = {
  manual: '手动',
  wallet_repay:'多账户还款',
  exit:'逐仓结算',
  order: '委托借款',
  condition: '条件组借款',
  condition_surplus: '退还 OCO 备用借款',
  fill: '成交还款',
  expiry: '到期退还',
  gtd: '定时到期还款',
  cancel: '撤单退还',
  amend: '减量或改单退还',
  price_improvement: '成交价差退还',
  liquidation: '逐仓清算',
  migration: '期初结转'
}
export function showMarginCredit(plan) {
  const { modal, body } = detailPanel('逐仓条件借还流水')
  const account = session(),
    pages = []
  let version = 0
  async function read() {
    const v = ++version,
      before = pages.at(-1)
    const current = () => modal.open && account === session() && v === version
    try {
      const q = await api(
        '/margin/history?scope=platform&limit=20&plan=' +
          encodeURIComponent(plan.id) +
          (before ? '&before=' + encodeURIComponent(before) : '')
      )
      if (!current()) return
      if (
        q.owner !== plan.owner ||
        q.plan !== plan.id ||
        !q.items.every((e) => e.plan === plan.id || e.allocatedPrincipal != null)
      )
        throw Error('借还流水与所选账户、条件组不符')
      body.replaceChildren(
        note(plan.symbol + '/USDT · 账户 ' + plan.owner + ' · 条件组 ' + plan.id),
        table(q.items, [
          ['created', '时间', date],
          ['source', '来源', (v) => loanSources[v] || v],
          ['amount', '实际借还', (v, e) => v + ' ' + e.asset],
          ['principal', '本金'],
          ['interest', '利息'],
          ['allocatedPrincipal', '归还本组本金'],
          ['principalAfter', '操作后同币总本金'],
          ['id', '借还凭证'],
          ['order', '关联委托'],
          [
            'fill',
            '对应成交',
            (f) =>
              f
                ? '#' +
                  f.seq +
                  ' · ' +
                  date(f.atMs / 1000) +
                  ' · ' +
                  f.quantity +
                  ' '+plan.symbol+' × ' +
                  f.price +
                  ' USDT'
                : '—'
          ]
        ]),
        el(
          'div',
          { class: 'toolbar' },
          pages.length
            ? button(
                '上一页',
                () => {
                  pages.pop()
                  read()
                },
                'btn small'
              )
            : null,
          q.next
            ? button(
                '下一页',
                () => {
                  pages.push(q.next)
                  read()
                },
                'btn small'
              )
            : null,
          button('刷新流水', read, 'btn small')
        )
      )
    } catch (e) {
      if (current())
        body.replaceChildren(
          el('div', { role: 'alert', class: 'bad' }, e.message),
          button('重读流水', read, 'btn small')
        )
    }
  }
  body.append(note('正在读取借还流水…'))
  read()
}
export async function auditMarginCredit() {
  const { modal, body } = detailPanel('逐仓条件借还对账')
  const account = session(),
    current = () => modal.open && account === session()
  body.append(note('正在核对借款授权、资金池、成交和还款分配…'))
  try {
    const r = await api('/margin/conditions/audit')
    if (!current()) return
    body.replaceChildren(
      el('strong', { role: 'status', class: r.mismatches ? 'bad' : '' }, '对账差异 ' + r.mismatches + ' 项'),
      note(
        '条件组 ' +
          r.plans +
          ' · 关联委托 ' +
          r.legs +
          ' · 借还流水 ' +
          r.events +
          ' · 本金分配 ' +
          r.allocations +
          ' · 后续授权 ' +
          r.followUps
      )
    )
    if (r.issues.length)
      body.append(
        table(r.issues, [
          ['id', '记录编号'],
          ['check', '差异类型']
        ])
      )
  } catch (e) {
    if (current()) body.replaceChildren(el('div', { role: 'alert', class: 'bad' }, e.message))
  }
}

export async function auditMarginLoans() {
  const { modal, body } = detailPanel('逐仓借贷对账')
  const account = session()
  body.append(note('正在核对各逐仓账户、本金批次和借贷池的双边流水…'))
  try {
    const report = await api('/margin/reconciliation')
    if (!modal.open || session() !== account) return
    body.replaceChildren(
      el('strong', {role: 'status', class: report.mismatches ? 'bad' : ''}, '对账差异 ' + report.mismatches + ' 项'),
      note('借还流水 ' + report.events + ' 笔'),
      note('逐仓杠杆调整 '+(report.leverageLimits??0)+' 次 · 已核对受限借款和划出 '+(report.limitChecks??0)+' 笔'),
      table(report.markets, [
        ['symbol', '交易对', v => v + '/USDT'], ['asset', '借贷币种'],
        ['accounts', '有负债账户'], ['principal', '未还本金']
      ])
    )
    if (report.issues.length) body.append(table(report.issues, [['id','记录编号'], ['check','差异类型']]))
  } catch (e) {
    if (modal.open && session() === account) body.replaceChildren(el('div', {role:'alert', class:'bad'}, e.message))
  }
}

export async function showTopUps() {
  const {modal,body}=detailPanel('逐仓自动补仓记录')
  const who=session(),pages=[]
  let version=0
  async function read(){
    const v=++version, before=pages.at(-1)
    const current=()=>modal.open && who===session() && v===version
    try {
      const r=await api('/margin/topups?scope=platform&limit=20'+(before?'&before='+encodeURIComponent(before):''))
      if(!current())return
      if(r.scope!=='platform' || r.owner!==null)throw Error('补仓记录范围不符')
      body.replaceChildren(table(r.items,[
        ['createdMs','时间',ms=>date(ms/1000)],['owner','账户'],['symbol','逐仓',s=>s+'/USDT'],
        ['status','结果',v=>v==='applied'?'已补仓':'现货可用不足'],['markPrice','标记价 (USDT)'],
        ['quotePaid','划入 USDT'],['basePaid','划入基础币'],['beforeRatio','补前资产负债比'],['afterRatio','补后资产负债比'],
        ['policyRevision','授权版本'],['id','流水编号']
      ]))
      if(pages.length)body.append(button('上一页',()=>{pages.pop();read()},'btn small'))
      if(r.next)body.append(button('下一页',()=>{pages.push(r.next);read()},'btn small'))
      body.append(button('刷新',read,'btn small'))
    }catch(e){if(current())body.replaceChildren(note(e.message))}
  }
  await read()
}
export async function auditTopUps(){
  const {modal,body}=detailPanel('逐仓自动补仓对账'),who=session()
  try{
    const r=await api('/margin/topups/audit')
    if(!modal.open || who!==session())return
    body.replaceChildren(el('strong',{role:'status',class:r.mismatches?'bad':''},'对账差异 '+r.mismatches+' 项'),
      note('授权变更 '+r.policies+' 次 · 已补仓 '+r.applied+' 笔 · 现货可用不足 '+r.insufficient+' 次'))
    if(r.issues.length)body.append(table(r.issues,[['id','记录编号'],['check','差异类型']]))
  }catch(e){if(modal.open && who===session())body.replaceChildren(note(e.message))}
}

export async function showMarginCalls() {
  const {modal,body}=detailPanel('逐仓风险通知'),who=session(),pages=[]
  let generation=0
  async function read(){
    const v=++generation,before=pages.at(-1),current=()=>modal.open && who===session() && generation===v
    try{
      const r=await api('/margin/calls?scope=platform&limit=20'+(before?'&before='+encodeURIComponent(before):''))
      if(!current())return
      if(r.scope!=='platform' || r.owner!==null)throw Error('风险通知范围不符')
      body.replaceChildren(table(r.items,[
        ['markTime','采样时间',ms=>date(ms/1000)],['owner','账户'],['symbol','逐仓',s=>s+'/USDT'],
        ['severity','触发条件',v=>v==='liquidation'?'触及强平线':'资产负债比预警'],['ratio','触线时资产负债比'],['thresholdPercent','提醒线',v=>(v/100).toFixed(2)+'×'],
        ['markPrice','标记价 (USDT)'],['outcome','本轮状态',v=>({repaid:'本轮已还清',recovered:'风险已解除'}[v]||'监测中')],
        ['mail','投递状态',m=>m.state==='sent'?(m.transport==='smtp'?'邮件中继已接收':'本地测试信箱'):({queued:'待投递',sending:'投递中',obsolete:'已被更新通知替代',unbound:'未绑定邮箱'}[m.state]||m.state)],
        ['mail','投递次数',m=>String(m.attempts)],['mail','投递时间',m=>m.deliveredMs?date(m.deliveredMs/1000):'—'],
        ['id','通知编号']
      ]))
      if(pages.length)body.append(button('上一页',()=>{pages.pop();read()},'btn small'))
      if(r.next)body.append(button('下一页',()=>{pages.push(r.next);read()},'btn small'))
      body.append(button('刷新',read,'btn small'))
    }catch(e){if(current())body.replaceChildren(note(e.message))}
  }
  await read()
}
export async function auditMarginCalls(){
  const {modal,body}=detailPanel('逐仓风险通知核对'),who=session()
  try{
    const r=await api('/margin/calls/audit')
    if(!modal.open || who!==session())return
    body.replaceChildren(el('strong',{role:'status',class:r.mismatches?'bad':''},'核对差异 '+r.mismatches+' 项'),
      note('预警设置 '+r.rules+' 次 · 风险周期 '+r.cycles+' 轮 · 已生成通知 '+r.events+' 条'))
    if(r.issues.length)body.append(table(r.issues,[['id','编号'],['check','差异类型']]))
  }catch(e){if(modal.open && who===session())body.replaceChildren(note(e.message))}
}
export function showInterest({uid, symbol, asset, reference}) {
  const {modal,body} = detailPanel('逐仓利息账单')
  modal.classList.add('interest-sheet')
  const login=session(), pages=[]
  let version=0, ref=reference
  const action={borrow:'借入',repay:'偿还',opening:'期初'}
  async function read(){
    const v=++version
    const current=()=>modal.open && login===session() && v===version
    const args=new URLSearchParams({scope:'platform', uid, symbol, asset, limit:20})
    if(ref)args.set('reference',ref)
    if(pages.length)args.set('before',pages.at(-1))
    body.replaceChildren(note('正在核对利息…'))
    try{
      const data=await api('/margin/interest?'+args)
      if(!current())return
      if(data.owner!==uid||data.symbol!==symbol||data.asset!==asset||
        !data.items.every(r=>r.asset===asset&&r.symbol===symbol&&(!ref||r.id===ref)))
        throw Error('利息记录与当前账户、币种不一致')
      const s=data.summary
      const refs=el('div',{class:'interest-links'})
      function focus(row) {
        refs.replaceChildren(
          el('strong',{},action[row.state]+' · '+beijingTime(row.created*1000)),
          ...[['借还号',row.id],['钱包流水',row.movement?'#'+row.movement:''],['还款批次',row.batch],['委托号',row.order]]
           .filter(([,value])=>value).map(([title,value])=>el('div',{},el('span',{class:'muted'},title),el('span',{},value)))
        )
      }
      if(data.items.length)focus(data.items[0])
      body.replaceChildren(
        el('strong',{},symbol+'/USDT 逐仓 · '+asset+' · 账户 '+uid),
        note(beijingTime(s.asOf*1000)+' · 年化 '+s.annualPercent+'% · 按秒计息，借还时入账'),
        table([s],[
         ['principal','未还本金'],['opening','期初欠息'],['booked','已入账计息'],['pending','未入账计息'],
         ['accrued','累计计息'],['paid','累计付息'],['due','应付利息'],['next24h','预计未来 24 小时']
        ]),
        el('div',{class:'toolbar'},
          el('strong',{},ref?'指定借还凭证':'计息明细 · 共 '+s.count+' 笔'),
          ref?button('查看全部',()=>{ref='';read()},'btn small'):null,
          pages.length?button('上一页',()=>{pages.pop();read()},'btn small'):null,
          data.next?button('下一页',()=>{pages.push(data.next);read()},'btn small'):null,
          button('按日查看',()=>dailyInterest({uid,symbol,asset},showInterest,loanSources),'btn small inspect-days'),
          button('刷新账单',read,'btn small')
        ),
        table(data.items,[
          ['created','入账时间',t=>beijingTime(t*1000)],
          ['state','操作',x=>action[x]],['source','来源',x=>loanSources[x]||x],['amount','借还数量'],
          ['before','期初或上笔欠息',(amount,row)=>row.state==='opening'?row.opening:amount],
          ['accrued','本次新增'],['paid','本次付息'],['after','剩余欠息'],['principalAfter','剩余本金']
        ],row=>[button('凭证',()=>{focus(row);refs.scrollIntoView({block:'nearest'})},'btn small')]),
        data.items.length ? refs : null
      )
    }catch(e){
      if(current())body.replaceChildren(note(e.message),button('重试',read,'btn small'))
    }
  }
  read()
}
