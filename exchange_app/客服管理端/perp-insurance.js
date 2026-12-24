import {api,act} from './api.js'
import {el,table,button,dialog,note,beijingTime} from './ui.js'

const routes={adl:'自动减仓',book:'盘口成交',paired:'剩余仓位配对结算',legacy:'历史配对结算'}
export function insuranceDesk(host) {
  let symbol='BTC',past=[],fundPast=[],next=null,active=true,version=0,refreshTimer
  const selector=el('select',{'aria-label':'合约保险基金'},
    ...['BTC','ETH','BNB','SOL'].map(s=>el('option',{value:s},s+' / USDT')))
  const capital=el('div',{class:'panel'}),ledger=el('div',{class:'panel'}),cases=el('div',{class:'panel'}),audit=el('div',{role:'status'})
  selector.onchange=()=>{symbol=selector.value;past=[];fundPast=[];read()}
  host.append(el('div',{class:'toolbar'},selector,button('刷新余额与记录',read,'btn small'),button('核对保险基金',reconcile,'btn small')),audit,capital,ledger,cases)
  function details(row){
    const modal=el('dialog',{class:'insurance-dialog'})
    const entries=[['强平原因',row.affectedSide==='long'?'多仓触及维持保证金线':'空仓触及维持保证金线'],
      ['结算方式',routes[row.route]],['原仓位',row.origin],['结算仓位',row.id],['标记价',row.mark],['结算价',row.exit],
      ['成交数量',row.quantity+' '+row.symbol],['穿仓差额',row.gap+' USDT'],['基金赔付',row.covered+' USDT'],
      ['未覆盖差额',row.uncovered+' USDT'],['多仓账户',row.buyer],['空仓账户',row.seller],['账本流水',row.journal]]
    if(row.route==='adl')entries.push(['被减仓账户',row.reducedAccount],['减仓原仓位',row.peerOrigin],['自动减仓抵减',row.adlAbsorbed+' USDT'],['减仓前基金余额',row.availableFund+' USDT'])
    if(row.adlCancelledOrders)entries.push(['被减仓方撤单',row.adlCancelledOrders+' 笔'],['撤单返还',row.adlReleased+' USDT'])
    if(row.adlCancelledPlans)entries.push(['被减仓方撤回条件单',row.adlCancelledPlans+' 笔'])
    if(row.carriedContract)entries.push(['接续仓位',row.carriedContract])
    if(row.clearingId)entries.push(['结算批次','#'+row.clearingId])
    if(row.cancelledOpenOrders)entries.push(['本轮撤回开仓单',row.cancelledOpenOrders+' 笔'],['解冻挂单保证金',row.releasedOrderMargin+' USDT'])
    if(row.markMs)entries.push(['标记采样',beijingTime(row.markMs)])
    if(row.fillSeq)entries.push(['盘口成交序号','#'+row.fillSeq],['成交时间',beijingTime(row.fillMs)],['强平委托',row.order])
    modal.append(el('div',{class:'dialog-head'},el('h2',{},'强平结算凭证'),button('关闭',()=>modal.close(),'btn small')),
      el('dl',{class:'sol-custody-balances'},...entries.flatMap(([label,value])=>[el('dt',{},label),el('dd',{},value)])))
    host.append(modal);modal.addEventListener('close',()=>modal.remove(),{once:true});modal.showModal()
  }
  function sponsor(pool){
    const selected=symbol
    dialog('注入合约保险基金',[{key:'quantity',label:'从本管理员资金账户转入 '+pool.symbols.join('、')+' 基金的 USDT 数量'}],
      '确认扣款并注资',async fields=>{
        if(!active||selected!==symbol)throw Error('基金已切换，请重新核对')
        await act({kind:'fund_insurance',symbol:selected,quantity:fields.quantity})
        fundPast=[];await read()
      })
  }
  async function fundingWallet(){
    const modal=el('dialog',{class:'insurance-dialog'}),body=el('div',{}),status=el('p',{role:'status'})
    const network=el('select',{'aria-label':'USDT 充值网络'},el('option',{value:'ERC20'},'Ethereum · ERC20'),el('option',{value:'TRC20'},'TRON · TRC20'))
    const tx=el('input',{'aria-label':'USDT 交易哈希',placeholder:'粘贴链上交易哈希'}),close=button('关闭',()=>modal.close(),'btn small')
    modal.append(el('div',{class:'dialog-head'},el('h2',{},'管理员入资钱包'),close),network,body,status)
    host.append(modal);modal.addEventListener('close',()=>modal.remove(),{once:true});modal.showModal()
    let viewer=0
    async function refresh(){
      const version=++viewer,n=network.value
      body.replaceChildren(note('正在读取本管理员资金账户…'))
      try{
        const me=await api('/me')
        if(!active||!modal.open||version!==viewer)return
        const wallet=me.wallets.find(w=>w.wallet==='funding'&&w.asset==='USDT')
        const address=me.addresses.find(a=>a.network===n)
        body.replaceChildren(el('strong',{},'可用 '+(wallet?.free || '0')+' USDT'))
        if(!address){body.append(button('领取本管理员充值地址',async()=>{
          try{await act({kind:'address',network:n});if(active&&modal.open&&n===network.value)await refresh()}catch(e){status.textContent=e.message}
        },'btn small'));return}
        body.append(note(n+' · 仅向本地址发送该网络的 USDT'),el('code',{class:'payout-address'},address.address),tx,
          button('核验链上充值',async()=>{
            const hash=tx.value.trim()
            try{
              const r=await api('/deposits/verify','POST',{network:n,txid:hash})
              if(active&&modal.open&&n===network.value){await refresh();status.textContent=r.new?'充值已入账':'充值已核对'}
            }catch(e){if(active&&modal.open&&n===network.value)status.textContent=e.message}
          },'btn small'))
      }catch(e){if(active&&modal.open&&version===viewer)status.textContent=e.message}
    }
    network.onchange=()=>{status.textContent='';tx.value='';refresh()}
    await refresh()
  }
  async function reconcile(){
    audit.replaceChildren(note('正在核对基金双边流水、强平凭证和盘口成交…'))
    try{const result=await api('/insurance/audit')
      if(active)audit.replaceChildren(el('strong',{},'对账差异 '+result.mismatches+' 项'),
        note('强平凭证 '+result.receipts+' 笔 · 盘口成交 '+result.bookExecutions+' 笔 · 自动减仓 '+result.adlExecutions+' 笔 · 抵减 '+result.adlAbsorbed+' USDT · 基金赔付 '+result.covered+' USDT'),
        ...result.issues.map(e=>note(e.issue+' · '+e.id)))
    }catch(e){if(active)audit.replaceChildren(note(e.message))}
  }
  async function read(){
    clearTimeout(refreshTimer)
    const v=++version,selected=symbol
    const before=past.at(-1)
    try{
      const [fund,events]=await Promise.all([api('/insurance/fund?limit=20&symbol='+selected+(fundPast.length?'&before='+encodeURIComponent(fundPast.at(-1)):'')),
        api('/positions/liquidations?scope=platform&limit=30'+(before?'&before='+encodeURIComponent(before):''))])
      if(!active||v!==version)return
      next=events.next
      capital.replaceChildren(el('h2',{},fund.symbols.join('、')+' 合约保险基金'),
        el('strong',{class:'insurance-total'},fund.balance+' USDT'),el('div',{class:'toolbar'},button('管理员入资钱包',fundingWallet,'btn small'),button('从管理员资金账户注资',()=>sponsor(fund),'btn small')))
      if(fund.riskSettlement) {
        const r=fund.riskSettlement
        if(r.stage!=='done' || r.waitingSamples)refreshTimer=setTimeout(read,1000)
        const phase={positions:'正在复核仓位',conditions:'正在处理条件单',done:'已完成结算'}[r.stage]
        capital.append(el('div',{class:'insurance-clearing'},el('strong',{},selected+' / USDT · 最近结算 #'+r.id+' · '+phase),
          note('标记采样 '+beijingTime(r.sampleMs)+' · '+r.mark+' USDT'),
          note('已提交 '+r.slices+' 批 · 已复核 '+r.checkedLots+' 仓次 · 盘口强平成交 '+r.bookFills+' 笔'),
          r.finishedMs!==null?note('完成 '+beijingTime(r.finishedMs)+' · 用时 '+(r.finishedMs-r.startedMs)+' 毫秒'):null,
          r.waitingSamples?note('后续待处理采样 '+r.waitingSamples+' 笔'):null))
      }
      ledger.replaceChildren(el('h2',{},'最近基金流水'),table(fund.items,[['atMs','记账时间',beijingTime],['kind','用途',k=>k==='capital'?'平台注资':'强平赔付'],['amount','变动 USDT'],['balance','变动后余额 USDT']]),el('div',{class:'toolbar'},fundPast.length?button('更新的流水',()=>{fundPast.pop();read()},'btn small'):null, fund.next?button('更早的流水',()=>{fundPast.push(fund.next);read()},'btn small'):null))
      cases.replaceChildren(el('h2',{},'全平台强平结算'),table(events.items,[['atMs','结算时间',beijingTime],['symbol','合约'],['route','结算方式',r=>routes[r]],
        ['quantity','数量'],['exit','结算价'],['covered','基金赔付 USDT'],['uncovered','未覆盖 USDT']],r=>button('查看强平凭证',()=>details(r),'btn small')),
        el('div',{class:'toolbar'},past.length?button('上一页',()=>{past.pop();read()},'btn small'):null,
          el('span',{},'第 '+(past.length+1)+' 页'),next?button('下一页',()=>{past.push(next);read()},'btn small'):null))
    }catch(e){if(active&&version===v){capital.replaceChildren(note(e.message),button('重新读取',read,'btn small'));ledger.replaceChildren();cases.replaceChildren()}}
  }
  read()
  return ()=>{active=false;version++;clearTimeout(refreshTimer)}
}
