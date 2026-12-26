const publicId=v=>typeof v==='string' && /^[0-9a-f]{32}$/.test(v)
const eventId=v=>typeof v==='string' && /^[1-9]\d{0,18}$/.test(v)
const time=v=>Number.isSafeInteger(v) && v>0
function optionalIp(v){
  if(v===null)return true
  if(typeof v!=='string' || v.length>45)return false
  if(v.includes('.')){
    const parts=v.split('.')
    return parts.length===4 && parts.every(n=>/^(0|[1-9]\d{0,2})$/.test(n) && Number(n)<=255)
  }
  const halves=v.split('::')
  if(halves.length>2)return false
  const groups=[]
  for(const part of halves)if(part)groups.push(...part.split(':'))
  return (halves.length===2?groups.length<8:groups.length===8) && groups.every(n=>/^[a-f\d]{1,4}$/i.test(n))
}
export function deviceRequestPage(page,owner){
  if(!owner || page?.owner!==owner || !time(page.checkedAtMs) || !Array.isArray(page.items))throw Error('换机申请与当前账户不符，请刷新')
  const seen=new Set()
  for(const item of page.items){
    if(!item || !publicId(item.id) || seen.has(item.id) || !optionalIp(item.peerIp) ||
      !(item.label===null || (typeof item.label==='string' && item.label.length>0 && item.label.length<=128)) ||
      !time(item.requestedAtMs) || !time(item.expiresAtMs) || item.expiresAtMs<=item.requestedAtMs || item.expiresAtMs<=page.checkedAtMs ||
      !['sending','ready'].includes(item.status))throw Error('换机申请数据已变化，请刷新')
    seen.add(item.id)
  }
  return page.items
}
export function validDeviceDecline(receipt,owner,item){
  return !!owner && !!item && publicId(item.id) && receipt?.owner===owner && receipt.request===item.id && receipt.state==='declined' &&
    eventId(receipt.event) && time(receipt.declinedAtMs) && receipt.declinedAtMs>=item.requestedAtMs
}
export function noticeText(notice){
  if(!notice)return ''
  if(notice.state==='sent')return notice.transport==='local-mailbox'?'已投递本地调试信箱':notice.transport==='smtp'?'邮件服务已接收':'安全通知状态待核对'
  if(notice.state==='sending')return '安全通知正在投递'
  if(notice.state==='queued')return notice.attempts>0?'安全通知等待重试':'安全通知待投递'
  return '安全通知状态待核对'
}
