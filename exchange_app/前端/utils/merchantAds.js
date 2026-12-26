import Decimal from 'decimal.js'
import { merchantNote } from './merchantAdNotes.js'
import {floatingDraft} from './floatingPrice.js'
import { channelNames } from './p2pQuote.js'
import { reference } from './payees.js'
import { experienceForm, formLimits, sameLimits } from './c2cExperience.js'

const Amount = Decimal.clone({precision:40})
export const adStates = {online:'在线',paused:'已暂停',closed:'已关闭'}
export const adActions = {publish:'发布',edit:'修改',pause:'暂停',resume:'上线',close:'关闭',legacy:'旧广告接续',restriction:'账户管控关闭',exit:'退保关闭'}
export const paymentWindows = [15,30,45,60]

export function adForm(current) {
  return {
    side:current?.side || 'sell', status:current?.status || 'online', price:current?.price || '',
    pricingMode:current?.floatingPrice ? 'floating' : 'fixed',
    margin:current?.floatingPrice ? new Amount(current.floatingPrice.basisPoints).div(100).toFixed(2) : '100.00',
    reference:null, remarks:current?.remarks || '', autoReply:current?.autoReply || '',
    quantity:current?.quantity || '', minimum:current?.minimum || '', maximum:current?.maximum || '',
    paymentMinutes:current?.paymentMinutes || 15, methods:current ? [...current.methods] : ['bank'],
    payAccounts:{...current?.payAccounts},payMethods:{...current?.payMethods},
    ...experienceForm(current?.orderLimits)
  }
}
function amount(raw, digits, name) {
  const text=String(raw).trim()
  if (!new RegExp('^(?:[0-9]{1,10}(?:[.][0-9]{1,'+digits+'})?|[.][0-9]{1,'+digits+'})$').test(text))
    throw Error(name + '最多 ' + digits + ' 位小数')
  const n=new Amount(text)
  if (n.lte(0) || n.gt('1000000000')) throw Error(name+'超出范围')
  return n
}
export function adCommand(action, current, form, sandbox) {
  const base=current ? {kind:'ad_manage',id:current.id,action,revision:current.revision,expectedQuantity:current.quantity} : {kind:'ad'}
  const floated=form.pricingMode==='floating' && (['publish','edit'].includes(action) || (action==='resume' && current?.floatingPrice))
    ? floatingDraft(form.margin,form.reference) : null
  if (!['publish','edit'].includes(action)) return floated ? {...base,pricing:floated.pricing} : base
  const price=amount(floated?.price || form.price,2,'单价'),qty=amount(form.quantity,6,'可用数量')
  const min=amount(form.minimum,6,'单笔下限'),max=amount(form.maximum,6,'单笔上限')
  if (min.gt(qty) || min.gt(max) || (!current && max.gt(qty)) || min.times(price).lt('.01'))
    throw Error('请核对库存和单笔限额，最低一单需达到 0.01 元')
  if (!paymentWindows.includes(form.paymentMinutes)) throw Error('请选择付款时限')
  const body={...base,side:form.side,price:price.toFixed(),quantity:qty.toFixed(),minimum:min.toFixed(),maximum:max.toFixed(),paymentMinutes:form.paymentMinutes}
  const remarks = merchantNote(form.remarks ?? '')
  const autoReply = merchantNote(form.autoReply ?? '')
  if (remarks !== (current?.remarks || '') || autoReply !== (current?.autoReply || '')) {
    body.kind = current ? 'c2c_edit_ad' : 'c2c_publish_ad'
    body.remarks = remarks
    body.autoReply = autoReply
  }
  if(floated){body.pricing=floated.pricing;delete body.price}
  else if(current?.floatingPrice)body.pricing={type:'fixed'}
  const limits=formLimits(form)
  if (!sameLimits(limits,current?.orderLimits)) body.orderLimits=limits
  if (!current) body.status=form.status
  const sameMethods=current && form.methods.length===current.methods.length && form.methods.every(k=>current.methods.includes(k))
  const receive=!sandbox && form.side==='sell'
  if (sameMethods && (!receive || form.methods.every(k=>{
    const old=current.payMethods?.[k], next=form.payMethods?.[k]
    if(old || next) return !!old && !!next && next.id===old.id && next.revision===old.revision
    return (form.payAccounts[k]||'').trim()===(current.payAccounts?.[k]||'')
  }))) return body
  if (!form.methods.length || form.methods.some(k=>!Object.prototype.hasOwnProperty.call(channelNames,k))) throw Error('请选择支付方式')
  body.methods=[...form.methods]
  if (receive) {
    body.payAccounts={}
    for (const k of body.methods) {
      if(form.payMethods?.[k]){
        body.payMethods ||= {}
        body.payMethods[k]=reference(form.payMethods[k])
        continue
      }
      const value=(form.payAccounts[k]||'').trim()
      if (!value) throw Error('请填写'+channelNames[k]+'收款说明')
      body.payAccounts[k]=value
    }
  }
  return body
}
export function adHoldChange(action, current, form) {
  if ((current?.side || form.side)!=='sell') return '0'
  const previous=current?.status==='online' ? current.quantity : '0'
  const active=action==='resume' || (action==='publish' && form.status==='online') || (action==='edit' && current?.status==='online')
  const next=active ? (action==='resume' ? current.quantity : form.quantity) : '0'
  try {
    const quantity=active ? amount(next,6,'可用数量') : new Amount(0)
    return quantity.minus(previous).toFixed()
  } catch { return '' }
}
