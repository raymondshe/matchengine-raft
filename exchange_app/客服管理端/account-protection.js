import {api} from './api.js'
import {el,button,beijingTime,beijingDeadline,note} from './ui.js'

const stateNames={pending:'待付款',paid:'已标记付款',disputed:'托管复核',filled:'已放币',review:'待审核',sign:'签名指令已出具',
  broadcast:'链上核验中',done:'已到账',cancelled:'已撤销',declined:'已退回',refunded:'已退回'}

export function accountProtectionHistory(account) {
  const modal=el('dialog',{class:'insurance-dialog'})
  const content=el('div'), auditStatus=el('div',{role:'status'})
  const history=[]
  let version=0
  modal.append(el('div',{class:'panel-head'},el('h2',{},'账户紧急保护记录'),button('关闭',()=>modal.close(),'btn small')),
    note(account.login),button('核对账户保护账本',async()=>{
      try {const r=await api('/staff/account-protection/audit');if(modal.open)auditStatus.replaceChildren(note('对账差异 '+r.mismatches+' 项 · '+r.cases+' 次保护 · '+r.funds+' 条资金记录'),
        ...r.issues.map(x=>note(x.issue+' · '+x.id)))}catch(e){if(modal.open)auditStatus.replaceChildren(note(e.message))}
    },'btn small'),auditStatus,content)
  document.body.append(modal)
  modal.addEventListener('close',()=>{version++;modal.remove()},{once:true})
  modal.showModal()
  async function read(before) {
    const tag=++version
    try {
      const r=await api('/staff/account-protection?owner='+encodeURIComponent(account.id)+(before?'&before='+before:''))
      if(tag!==version || !modal.open || r.owner!==account.id)return
      const rows=r.items.map(x=>{
        const i=x.impact
        const fields=[['停用时间',beijingTime(x.disabledMs)],['最早恢复',beijingDeadline(x.restoreAfterMs)],
          ['撤回委托',i.orders],['现货条件 / 合约止盈止损',i.spotPlans+' / '+i.positionPlans],['停止的闪兑计划',i.convertPlans ?? 0],['停止的批量平仓',i.closeBatches],
          ['已有仓位',i.positions],['停止接单的广告',i.ads],['托管复核',i.escrows],['退回待审提币',i.withdrawalsReturned],['继续链上核验',i.withdrawalsInFlight]]
        for(const v of i.returned) fields.push(['退回资金账户',v.amount+' '+v.asset])
        if(x.action==='restore')fields.push(['恢复时间',beijingTime(x.restoredMs)],['提币与 C2C 保护截止',beijingDeadline(x.outboundAfterMs)])
        const ledger=el('div')
        let fundVersion=0
        async function funds(before=null) {
          const own=++fundVersion
          try{
            const receipt=await api('/auth/protection/funds?case='+x.id+(before?'&before='+before:''))
            if(own!==fundVersion || !modal.open || tag!==version || receipt.owner!==account.id || receipt.case!==x.id)return
            ledger.querySelector('.funds-more')?.remove()
            for(const row of receipt.items)ledger.append(note((row.kind==='escrow'?'C2C 托管':'链上提币')+' · '+row.amount+' '+row.asset+' · '+(stateNames[row.before]||row.before)+' → '+(stateNames[row.state]||row.state)+' · '+row.id))
            if(receipt.next)ledger.append(button('更多资金明细',()=>funds(receipt.next),'btn small funds-more'))
          }catch(e){if(own===fundVersion && modal.open&&tag===version)ledger.replaceChildren(note(e.message))}
        }
        return el('section',{class:'panel'},el('h3',{},'#'+x.id+' · '+(x.action==='restore'?'已恢复':'自主停用中')),
          el('dl',{class:'sol-custody-balances'},...fields.flatMap(([k,v])=>[el('dt',{},k),el('dd',{},String(v))])),
          i.escrows+i.withdrawalsReturned+i.withdrawalsInFlight>0 ? button('查看资金明细',()=>{ledger.replaceChildren();funds()},'btn small') : null,ledger)
      })
      content.replaceChildren(...(rows.length?rows:[note('本账户暂无紧急保护记录')]),el('div',{class:'toolbar'},
        history.length?button('上一页',()=>read(history.pop()),'btn small'):null,
        r.next?button('下一页',()=>{history.push(before);read(r.next)},'btn small'):null))
    } catch(e){if(tag===version&&modal.open)content.replaceChildren(note(e.message),button('重试',()=>read(before),'btn small'))}
  }
  read(null)
}
