import {canUseLocalLetter,localLoginCode} from './local-login-mail.js'
import {portfolioDesk} from './portfolio.js'
import {targetDesk} from './pnl-targets.js'
import {icebergDesk} from './iceberg.js'
import {scaledDesk} from './scaled.js'
import {gridDesk} from './grid.js'
import {disconnectDesk} from './disconnect.js'
import {twapDesk} from './twap.js'
import {coolingDesk} from './trade-cooling.js'
import {pnlDesk} from './futures-pnl.js'
import {inviteDesk} from './invites.js'
import {vipDesk} from './vip.js'
import {reversalDesk} from './reversals.js'
import {reductionDesk} from './reductions.js'
import {dualSource} from '../shared/security/dual-reference.js'
import {qualityDesk} from './quality.js'
import {referenceDesk} from './references.js'
import {coverDesk} from './funding-cover.js'
import {repayDesk} from './wallet-repay.js'
import {marginExitDesk} from './margin-exits.js'
import {leverageBatchDesk} from './leverage-batches.js'
import {leverageColumns,showLeverage} from './position-leverage.js'
import {revokeAuthenticator} from '/shared/security/authenticator.js'
import { authenticatorDialog } from './authenticator.js'
import { mailCodeDialog } from './mail-code.js'
import {drawingTitle} from './support-receipt.js'
import {spotDelivery,auditDeliveries,quoteOrderDetails} from './spot-deliveries.js'
import {listColumns,showList} from './spot-order-lists.js'
import {conditionalColumns,conditionalRules,auditConditions} from './perp-conditions.js'
import {convertDesk} from './convert.js'
import {showMarginLimit} from './margin-limit.js'
import {creditLabels, loanSources, showInterest, showMarginCredit, auditMarginCredit, auditMarginLoans, showTopUps, auditTopUps, showMarginCalls, auditMarginCalls} from './margin-conditions.js'
import {closeColumns,closeDetail,auditCloses} from './perp-closes.js'
import { refundDialog } from './c2c-refunds.js'
import {ledgerAudit,walletHistory,customerStatements} from './ledger.js'
import {accountProtectionHistory} from './account-protection.js'
import {earnDesk} from './earn.js'
import {outboundDesk} from './outbound.js'
import {transferDesk} from './transfers.js'
import {walletPayDesk} from './wallet-pay.js'
import {dropDesk} from './xlan-drops.js'
import {launchDesk} from './launchpool.js'
import {xlanDesk} from './xlan.js'
import {tradeFeesDesk} from './trade-fees.js'
import {orderLimitsDesk} from './order-limits.js'
import {positionGuardDesk} from './position-guard.js'
import {insuranceDesk} from './perp-insurance.js'
import {preventionColumns,showPrevention} from './self-trades.js'
import { bookPricing } from './ui.js'
import { el, button, table, empty, note, date, beijingTime, id, dialog, feedback, status } from './ui.js'
import { api, act, session, setToken, staffSessionReady, requireStaffTransport } from './api.js'
import { orderReceipt } from './c2c-order.js'
import { releaseQueue } from './c2c-release-queue.js'
import { merchantExitStates, merchantListings } from './merchant-ads.js'
import { passwordDialog } from './password.js'
import {deviceActivityDialog} from './device-activity.js'
import { exitColumns, showExit, showEntryLeg, auditExitCoverage } from './position-exits.js'
import {cancelColumns,showCancelBatch} from './order-cancellations.js'
import {showReductions} from './spot-reductions.js'
import {batchColumns,showCloseBatch} from './close-all.js'
import { inbox } from './chat.js'
import {withdrawalQueue} from './withdrawals.js'
import {tronDepositReviews} from './tron-deposits.js'
import {feedbackDesk} from './c2c-feedback.js'
import {reviewQueue,dispositions} from './reviews.js'
const root = document.getElementById('app')
let sandbox = false, labMode = '', bitgetReference = false, dualReference = false, localLogin = false
let user = null,
  content,
  current = 'overview',
  dispose = () => {},
  version = 0,
  offset = 0,
  query = '',
  outboundOwner = '',
  portfolioOwner = '',
  targetOwner = '',
  icebergOwner = '',
  scaledOwner = '',
  gridOwner = '',
  disconnectOwner = '',
  twapOwner = '',
  coolingOwner = '',
  pnlOwner = '',
  tableName = 'orders',
  tradingPages = [],
  selectedTicket = '',
  selectedReview = ''
let checkingSession = ''
async function verifyStaffSession() {
  const token = session()
  const staff = user
  if (!token || !staff || document.hidden || checkingSession === token) return
  checkingSession = token
  try {
    const status = await api('/auth/session')
    if (session() === token && user === staff &&
        (status.owner !== staff.id || status.role !== staff.role || status.frozen !== false)) {
      setToken('')
      dispatchEvent(new CustomEvent('staff-logout', {detail: '工作人员权限已变更，请重新登录'}))
    }
  } catch {
    // The API clears a revoked session on 401. A temporary connection failure is retried.
  } finally {
    if (checkingSession === token) checkingSession = ''
  }
}
const sections = {
  overview: '运营总览',
  users: '账户与 U 商',
  p2p: 'C2C 订单',
  reviews:'订单复核',
  feedback:'评价复核',
  claims: '保证金赔付',
  trading: '交易与资金',
  fees:'成交手续费',
  xlan:'平台币权益',
  vip:'VIP 返费',
  invites:'邀请返佣',
  launchpool:'XLAN 奖励池',
  xlanDrop:'持币空投',
  walletPay:'站内收付',
  outbound:'转出保护',
  earn:'活期赚币',
  orderLimits:'委托名额',
  convert:'闪兑与库存',
  positionGuard:'合约保护',
  insurance:'合约保险基金',
  withdrawals: '提币审核',
  chat: '客服会话',
  quality: '服务回访',
  audit: '操作审计'
}
const dataTabs = {
  orders: '委托',
  fills: '成交',
  contracts: '合约',
  positionMargin: '逐仓保证金',
  positionLeverage:'持仓杠杆',
  leverageBatch:'批量调杠杆',
  marketReferences: '合约参考行情',
  fundingFees: '永续资金费',
  fundingCover: '资金费补足',
  spotConditions: '现货条件单',
  spotLists:'成交后止盈止损',
  positionExits: '合约条件单',
  perpConditions:'条件开仓',
  entryExits:'开仓止盈止损',
  closeSettlements: '逐笔平仓结算',
  portfolio:'资产分析',
  iceberg:'冰山委托',
  scaled:'分批委托',
  grid:'现货网格',
  disconnect:'断线撤单保护',
  twap:'TWAP 分时委托',
  cooling:'交易冷静期',
  futuresPnl: '合约盈亏',
  reversals: '合约反手',
  reductions: '同向减仓',
  pnlTarget:'盈亏全平',
  closeBatches: '全部平仓', orderCancellations:'批量撤单', selfTrades:'自成交保护',
  loans: '逐仓负债',
  marginExits: '逐仓结算',
  transferBatch:'批量划转',
  walletRepay:'多账户还款',
  loan_events: '借还流水',
  movements: '账本流水',
  deposits: '链上充值'
}
function auditFunding(row) {
  const modal = el('dialog', {class:'funding-audit', 'aria-label':'永续资金费对账'})
  const body = el('div', {class:'stack'}, note('正在核对盘口采样、收付账单与双方资金流水…'))
  const owner = session()
  modal.append(el('div', {class:'panel-head'}, el('h2', {}, '永续资金费对账'), button('关闭', () => modal.close(), 'btn small')), body)
  document.body.append(modal)
  modal.addEventListener('close', () => modal.remove(), {once:true})
  modal.showModal()
  api('/funding/reconciliation?period=' + encodeURIComponent(row.period)).then(r => {
    if (!modal.open || session() !== owner) return
    body.replaceChildren(
      el('strong', {}, r.symbol+' / USDT · '+date(r.endsMs/1000)),
      el('p', {role:'status',class:r.mismatches?'bad':''}, '对账差异 '+r.mismatches+' 项'),
      note('有效采样 '+r.samples+' 次 · 持仓账单 '+r.receipts+' 笔 · 收支流水 '+r.movements+' 条'),
      note('实际划付 '+r.paid+' USDT · 未收付 '+r.shortfall+' USDT')
    )
    if (r.issues.length) body.append(table(r.issues, [['issue','差异'],['ref','周期或流水号']]))
  }).catch(e => { if (modal.open && session()===owner) body.replaceChildren(el('div',{class:'bad',role:'alert'},e.message)) })
}
function showSpotListVersions(row) {
  const modal=el('dialog',{class:'c2c-receipt-dialog','aria-label':'后续条件版本'}),body=el('div',{class:'stack'}),at=session(),trail=[]
  let generation=0
  const close=()=>modal.close()
  modal.append(el('div',{class:'panel-head'},el('h2',{},'后续条件版本'),button('关闭',close,'btn small')),body)
  document.body.append(modal);modal.addEventListener('close',()=>{removeEventListener('staff-logout',close);modal.remove()},{once:true})
  addEventListener('staff-logout',close);modal.showModal()
  async function read(){
    const v=++generation
    try{
      const q=await api('/spot/conditions?scope=platform&limit=20&list='+encodeURIComponent(row.id)+(trail.length?'&before='+encodeURIComponent(trail.at(-1)):''))
      if(!modal.open || session()!==at || v!==generation)return
      body.replaceChildren(note('主单 '+row.id),table(q.items,[['id','条件单号',id],['createdAt','设定时间',t=>date(t/1000)],
        ['quantity','数量'],['takeProfit','止盈',legTerms],['stopLoss','止损',legTerms],['winner','触发侧',v=>({takeProfit:'止盈',stopLoss:'止损'})[v]||'—'],
        ['state','进度',v=>({armed:'等待触发',working:'挂单中',filled:'已成交',expired:'已到期',cancelled:'已撤销'})[v]||v],['reason','原因']]),
        el('div',{class:'toolbar'},trail.length?button('上一页',()=>{trail.pop();read()},'btn small'):null,q.next?button('下一页',()=>{trail.push(q.next);read()},'btn small'):null))
    }catch(e){if(modal.open && session()===at && v===generation)body.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  read()
}
async function auditEntryExits(){
  const at=session()
  try {const r=await api('/positions/entry-exits/audit');if(session()===at)alert('开仓保护 '+r.plans+' 组，触发 '+r.attempts+' 次，平仓子单 '+r.children+' 笔，差异 '+r.mismatches+' 项。')}
  catch(e){if(session()===at)alert(e.message)}
}
function legTerms(leg) {
  if (!leg) return '—'
  const type = { maker:'只挂单', market:'保护市价', limit:'限价' }[leg.execution]
  const price=leg.pegPriceType?(leg.pegPriceType==='PRIMARY_PEG'?'排队价':'对手价')+'第 '+(leg.pegOffsetValue+1)+' 档':leg.price
  const trail=leg.trailingDelta?'跟踪 '+(leg.trailingDelta/100)+'% · '+(leg.trigger?leg.trigger+' 激活':'从下一笔成交开始')+' → ':''
  return (trail || (leg.trigger ? leg.trigger+' 触发 → ' : '')) + type+' '+price+(leg.timeInForce?' '+leg.timeInForce:'')
}
const icons = { quality:'★', invites:'∞',outbound:'◇',vip:'V', launchpool:'◇',xlanDrop:'◫',positionGuard:'◉',earn:'◷',walletPay:'⇆', xlan:'✦', convert:'⇄', fees:'％', orderLimits:'≡', insurance:'◈', withdrawals:'⇧', overview: '▦', users: '◎', p2p: '⇄', reviews:'◎', feedback:'☆', claims: '◇', trading: '≋', chat: '☏', audit: '☰' }
const panel = (title, ...body) =>
  el('section', { class: 'panel' }, el('div', { class: 'panel-head' }, el('h2', {}, title)), ...body)
function loginView(error = '') {
  dispose()
  version++
  user=null
  for (const modal of [...document.querySelectorAll('dialog')].reverse()) {
    if (modal.open) modal.close()
    modal.remove()
  }
  selectedTicket = ''
  selectedReview = ''
  query = ''
  offset = 0
  tradingPages = []
  let mode='login',challenge='',formVersion=0, factorNeeded=false
  const email=el('input',{type:'email',name:'email',autocomplete:'username',required:true,placeholder:'工作人员登录邮箱'})
  const old=el('input',{name:'login',autocomplete:'off',placeholder:'本机生成的初始账号或原账号'})
  const pw=el('input',{type:'password',name:'password',autocomplete:'current-password',required:true,placeholder:'输入账户密码'})
  const nextPassword=el('input',{type:'password',autocomplete:'new-password',minlength:15,maxlength:128,required:true,placeholder:'15 至 128 个字符'})
  const code=el('input',{name:'code',inputmode:'numeric',maxlength:8,autocomplete:'one-time-code',placeholder:'8 位邮箱验证码'})
  const otp=el('input',{name:'authenticatorCode',inputmode:'numeric',maxlength:6,autocomplete:'one-time-code',placeholder:'6 位动态码'})
  const recovery=el('input',{name:'recoveryKey',type:'password',maxlength:64,autocomplete:'off',placeholder:'绑定时保存的离线恢复凭据'})
  const err=el('div',{class:'bad',role:'status'},error)
  const field=(label,input)=>el('label',{class:'field'},label,input)
  const submitNames = {authenticator_reset:'解除验证器并撤销登录会话',login:'进入工作台',device:'验证并切换设备',migrate:'绑定邮箱并登录',recover:'重置密码并登录'}
  let sendUntil=0, submitUntil=0, sending=false, submitting=false, timer
  const localLetter=el('section',{class:'login-letter',hidden:true})
  let selection=0
  function clearLetter(){
    selection++
    localLetter.ondragover=null
    localLetter.ondrop=null
    localLetter.hidden=true
    localLetter.replaceChildren()
  }
  function offerLetter(reply){
    clearLetter()
    const context={host:location.hostname,purpose:mode,reply,email:email.value.trim()}
    if(!localLogin||!canUseLocalLetter(context.host,mode,reply))return false
    const prefix=reply.challenge.slice(0,8)
    const picker=el('input',{type:'file',hidden:true,accept:'.eml,message/rfc822','aria-label':'选择本次开发邮件'})
    const status=el('span',{role:'status'},'仅在本机读取所选邮件，文件不会上传。')
    const pick=button('选择验证邮件',()=>picker.click(),'btn small')
    async function read(files){
      if(submitting||sending||localLetter.hidden||challenge!==reply.challenge)return
      const version=++selection
      const file=files.length===1?files[0]:null
      const digits=await localLoginCode(file,context).catch(()=>'')
      if(selection!==version||submitting||sending||challenge!==reply.challenge)return
      if(!digits){
        status.textContent='邮件与本次申请不符，请选择 '+prefix+' 开头的原始邮件。'
        return
      }
      code.value=digits
      err.textContent=''
      status.textContent='验证码已填入。请核对本次操作后再提交。'
      submit.focus()
    }
    picker.onchange=()=>{if(picker.files.length)void read(picker.files);picker.value=''}
    localLetter.ondragover=e=>e.preventDefault()
    localLetter.ondrop=e=>{e.preventDefault();if(e.dataTransfer)void read(e.dataTransfer.files)}
    localLetter.replaceChildren(el('strong',{},'本机开发信箱'),
      el('span',{},'双击项目里的「打开开发信箱.command」。'),
      el('span',{},'将 ',el('b',{},prefix),' 开头的 .eml 拖到这里，或点下方按钮。'),
      picker,pick,status)
    localLetter.hidden=false
    return true
  }
  code.addEventListener('input',()=>selection++)
  function updateButtons(){
    const now=Date.now()
    const sendSeconds=Math.max(0,Math.ceil((sendUntil-now)/1000))
    const submitSeconds=Math.max(0,Math.ceil((submitUntil-now)/1000))
    sendBtn.disabled=sending || submitting || sendSeconds>0
    submit.disabled=sending || submitting || submitSeconds>0
    sendBtn.classList.toggle('auth-waiting',sendSeconds>0)
    submit.classList.toggle('auth-waiting',submitSeconds>0)
    sendBtn.textContent=sendSeconds ? sendSeconds+' 秒' : '发送验证码'
    submit.textContent=submitSeconds ? submitSeconds+' 秒后可重试' : submitNames[mode]
    if(!sendSeconds && !submitSeconds)clearInterval(timer)
  }
  function waitFor(kind,ms){
    if(kind==='send')sendUntil=Date.now()+ms
    else submitUntil=Date.now()+ms
    clearInterval(timer)
    updateButtons()
    timer=setInterval(updateButtons,500)
  }
  function resetForm(){
    formVersion++
    clearLetter()
    challenge='';code.value='';otp.value='';recovery.value='';factorNeeded=false;err.textContent=''
    sendUntil=0;submitUntil=0;sending=false;submitting=false
    updateButtons()
  }
  function switchTo(next,keepPassword=false){
    mode=next
    nextPassword.value=''
    if(!keepPassword)pw.value=''
    resetForm();render()
  }
  function identity(){return{email:email.value.trim(),...(mode==='migrate'?{login:old.value.trim()}:{})}}
  async function send(){
    if(sending || submitting || sendUntil>Date.now())return
    const v=formVersion
    try{
      if(!email.reportValidity())return
      if((mode==='migrate'||mode==='device')&&!pw.value)throw Error('请先输入密码')
      selection++
      sending=true;updateButtons()
      const q=await api('/auth/challenge','POST',{...identity(),purpose:mode,...(mode==='device'?{deviceLabel:'工作台浏览器'}:{}),...(['migrate','device'].includes(mode)?{password:pw.value}:{})})
      if(v!==formVersion)return
      challenge=q.challenge
      code.value=''
      waitFor('send',q.resendAfter*1000)
      err.textContent=offerLetter(q)?'':q.delivery==='local-mailbox'?'调试验证码仅投递到开发机。打开项目中的「打开开发信箱.command」，查找文件名以 '+q.challenge.slice(0,8)+' 开头的邮件。':'验证码已发送至邮箱。'
    }catch(e){
      if(v===formVersion){err.textContent=e.message;if(e.authRetryMs)waitFor('send',e.authRetryMs)}
    }finally{
      if(v===formVersion){sending=false;updateButtons()}
    }
  }
  const sendBtn=button('发送验证码',send),submit=el('button',{type:'submit',class:'btn primary'})
  for(const input of [email,old])input.addEventListener('input',resetForm)
  dispose=()=>{formVersion++;clearLetter();clearInterval(timer)}
  function render(){
    const needs=mode!=='login'
    const form=el('form',{},...(mode==='migrate'?[field('原账号',old)]:[]),field('邮箱',email),
      ...(mode==='authenticator_reset'?[field('离线恢复凭据',recovery)]:[field(mode==='recover'?'设置新密码':'密码',pw)]),...(mode==='migrate'?[field('设置登录密码',nextPassword)]:[]),...(needs?[el('div',{class:'login-code'},field('邮箱验证码',code),sendBtn),localLetter]:[]),...(factorNeeded?[field('验证器动态码',otp)]:[]),err,submit)
    updateButtons()
    form.onsubmit=async e=>{
      e.preventDefault()
      if(sending || submitting || submitUntil>Date.now())return
      const v=formVersion
      try{
        if(needs&&(!challenge||!/^\d{8}$/.test(code.value)))throw Error('请先获取并输入邮箱验证码')
        submitting=true;updateButtons()
        if(mode==='authenticator_reset'){
          if(!recovery.value.trim())throw Error('请输入离线恢复凭据')
          const r=await revokeAuthenticator('reset',{...identity(),challenge,code:code.value,recoveryKey:recovery.value},(path,body)=>api(path,'POST',body))
          if(v!==formVersion)return
          if(!r.owner || r.enabled!==false)throw Error('请重新核对恢复结果')
          switchTo('login');err.textContent='验证器已解除，请重新验证设备登录。';return
        }
        if(factorNeeded && !/^\d{6}$/.test(otp.value))throw Error('请输入六位验证器动态码')
        const path=mode==='migrate'?'/auth/migrate':mode==='recover'?'/auth/recover':'/login'
        const result=await api(path,'POST',{...identity(),password:pw.value,...(mode==='migrate'?{newPassword:nextPassword.value}:{}),challenge,code:code.value,authenticatorCode:otp.value,deviceLabel:'工作台浏览器'})
        if(v!==formVersion)return
        if(result.step==='verify_device'){switchTo('device',true);factorNeeded=result.authenticatorRequired===true;render();return}
        if(result.step==='verify_authenticator'){factorNeeded=true;render();return}
        if(typeof result.token!=='string')throw Error('登录响应无效')
        pw.value='';code.value='';await setToken(result.token);await start()
      }catch(x){
        if(v===formVersion){if(x.status===428){factorNeeded=true;render()}err.textContent=x.message;if(x.authRetryMs)waitFor('submit',x.authRetryMs)}
      }finally{
        if(v===formVersion){submitting=false;updateButtons()}
      }
    }
    const actions=mode==='login'?[button('首次绑定或迁移邮箱',()=>switchTo('migrate')),button('忘记密码',()=>switchTo('recover')),button('验证器遗失',()=>switchTo('authenticator_reset'))]:[...(factorNeeded?[button('验证器遗失',()=>switchTo('authenticator_reset'))]:[]),button('返回邮箱登录',()=>switchTo('login'))]
    root.replaceChildren(el('div',{class:'login-page'},el('section',{class:'login-card'},
      el('div',{class:'brand'},el('span',{class:'logo'}),'交易运营'),el('h1',{},mode==='device'?'验证登录设备':mode==='migrate'?'绑定登录邮箱':mode==='recover'?'重置密码':mode==='authenticator_reset'?'解除验证器':'工作人员登录'),
      note(mode==='authenticator_reset'?'使用绑定邮箱和恢复凭据解除绑定。所有设备会退出，提币和 C2C 交易暂停 48 小时。':mode==='device'?(localLogin?'验证码发到开发信箱。验证通过后旧设备将退出。':'授权新设备后，旧设备的会话立即失效。'):sandbox?'C2C 隔离联调工作台':mode==='login'&&localLogin?'已绑定的浏览器可直接使用邮箱和密码登录。':'使用已绑定邮箱登录客服或管理工作台。'),form,el('div',{class:'login-actions'},...actions))))
  }
  render()
}

async function start() {
  await staffSessionReady
  const initialSession = session()
  if (!initialSession) return loginView()
  try {
    const p = await api('/me?positions=paged&c2c=paged')
    user = p.user
    sandbox = !!p.sandbox
    labMode = p.environment
    if (!['admin', 'support'].includes(user.role) || user.frozen) {
      await api('/logout', 'POST')
      if (session() !== initialSession) return
      setToken('')
      return loginView('此入口需要有效的工作人员账户')
    }
    current =
      user.role === 'support'
        ? (location.hash==='#reviews'?'reviews':'chat')
        : sections[location.hash.slice(1)]
          ? location.hash.slice(1)
          : 'overview'
    shell()
    show()
  } catch (e) {
    if (session() === initialSession) loginView(e.message)
  }
}
function shell() {
  const nav = el('nav', { class: 'nav', 'aria-label': '工作台导航' })
  for (const [key, name] of Object.entries(sections)) {
    if (user.role !== 'admin' && !['chat','reviews','feedback'].includes(key)) continue
    const b = button(
      el('span', {}, el('span', { 'aria-hidden': 'true' }, icons[key] + '　'), name),
      () => navigate(key)
    )
    b.dataset.section = key
    nav.append(b)
  }
  const role = user.role === 'admin' ? '管理员' : '客服坐席'
  const rail = el(
    'aside',
    { class: 'rail' },
    el(
      'div',
      { class: 'brand' },
      el('span', { class: 'logo' }),
      el('div', {}, '交易运营', el('small', {}, '运营工作台'))
    ),
    nav,
    el('div', { class: 'staff-user' }, el('strong', {}, user.nick), note(role))
  )
  content = el('main', { class: 'content' })
  root.replaceChildren(
    el(
      'div',
      { class: 'layout' },
      rail,
      el(
        'div',
        { class: 'workspace' },
        el(
          'header',
          { class: 'topbar' },
          el('strong', {}, role + '工作台' + (dualReference ? (sandbox?' · 双源隔离联调':' · 双源计价') : sandbox ? (bitgetReference?' · 隔离联调 · Bitget 永续行情':' · C2C 隔离联调') : labMode === 'tron-lab' ? ' · TRON 私链联调' : labMode === 'btc-regtest' ? ' · Bitcoin 回归链' : '')),
          el('div', {class:'row'}, button('验证器',()=>authenticatorDialog(user,loginView),'btn small'), button('邮件防钓鱼码',()=>mailCodeDialog(user),'btn small'), button('登录活动',()=>deviceActivityDialog(user),'btn small'), button('更换密码', () => passwordDialog(user,loginView), 'btn small'), button(
            '退出登录',
            async () => {
              const token = session()
              try {
                await api('/logout', 'POST')
              } finally {
                if (session() === token) {
                  setToken('')
                  loginView()
                }
              }
            },
            'btn small'
          ))
        ),
        content
      )
    )
  )
}
function navigate(key) {
  current = key
  offset = 0
  tradingPages = []
  query = ''
  history.replaceState(null, '', '#' + key)
  show()
}
function metric(label, value) {
  return el(
    'div',
    { class: 'metric' },
    el('small', {}, label),
    el('strong', { class: 'metric-value' }, value)
  )
}
function tradingQueuePanel(initial) {
  const content = el('div')
  const sampled = el('small', { class:'muted', role:'status' })
  function render(q) {
    const rows = [
      ['正在处理', q.inFlight+' / '+q.capacity], ['涉及账户', q.accounts],
      ['普通委托容量', q.ordinaryCapacity], ['单账户普通 / 总容量', q.ordinaryAccountCapacity+' / '+q.accountCapacity],
      ['等待写入的普通委托', q.waitingOrders], ['等待写入的撤单与减仓', q.waitingReductions],
      ['启动后并发峰值', q.peak], ['直接返回原回执', q.replayed],
      ...(q.waitingReplays === undefined ? [] : [
        ['同号重发正在等待', q.waitingReplays + ' / ' + q.capacity],
        ['累计合并同号重发', q.joined], ['重发等待名额已满次数', q.replayBusy]
      ]),
      ...(q.audits ? [
        ['财务对账正在执行', q.audits.inFlight + ' / ' + q.audits.capacity],
        ['财务对账并发峰值', q.audits.peak], ['对账名额已满次数', q.audits.busy]
      ] : []),
      ...(q.wal ? [
        ['账本写前日志', (q.wal.bytes / 1048576).toFixed(1) + ' MiB'],
        ['写前日志峰值', (q.wal.peakBytes / 1048576).toFixed(1) + ' MiB'],
        ['本进程完成日志回收', q.wal.checkpoints], ['日志回收暂缓对账次数', q.wal.deferredAudits]
      ] : []),
      ['账户并发已满次数', q.accountBusy], ['进程并发已满次数', q.processBusy]
    ].map(([name, value]) => ({name, value}))
    content.replaceChildren(table(rows, [['name','项目'],['value','当前值']]))
    sampled.textContent='实例 '+id(q.instance)+' · '+beijingTime(q.sampledAtMs)+' 采样'
  }
  const refresh = button('刷新队列', async () => {
    refresh.disabled = true
    try { render(await api('/staff/trading-queue')) }
    catch (e) { sampled.textContent = '读取队列失败 · '+e.message }
    finally { refresh.disabled = false }
  }, 'btn small')
  render(initial)
  return panel('本进程委托队列', el('div',{class:'actions'},refresh,sampled),content)
}
async function show() {
  dispose()
  dispose = () => {}
  const v = ++version
  document.querySelectorAll('[data-section]').forEach((b) => {
    b.classList.toggle('active', b.dataset.section === current)
    if (b.dataset.section === current) b.setAttribute('aria-current', 'page')
    else b.removeAttribute('aria-current')
  })
  const host = el('div', {})
  content.replaceChildren(
    el(
      'div',
      { class: 'page-head' },
      el('h1', {}, sections[current]),
      current !== 'chat' ? button('刷新', show, 'btn small') : null
    ),
    host
  )
  try {
    if(current==='convert'){dispose=convertDesk(host,user.id,sandbox);return}
    if(current==='earn'){dispose=earnDesk(host,user.id);return}
    if(current==='outbound'){const uid=outboundOwner;outboundOwner='';dispose=outboundDesk(host,user.id,uid);return}
    if(current==='walletPay'){dispose=walletPayDesk(host);return}
    if(current==='invites'){dispose=inviteDesk(host,user.id);return}
    if(current==='vip'){dispose=vipDesk(host,user.id);return}
    if(current==='xlan'){dispose=xlanDesk(host,()=>navigate('xlanDrop'));return}
    if(current==='launchpool'){dispose=launchDesk(host,user.id,()=>navigate('xlanDrop'),sandbox);return}
    if(current==='xlanDrop'){dispose=dropDesk(host,user.id);return}
    if(current==='fees'){dispose=tradeFeesDesk(host);return}
    if(current==='orderLimits'){dispose=orderLimitsDesk(host);return}
    if(current==='positionGuard'){dispose=positionGuardDesk(host,user.id);return}
    if(current==='insurance'){dispose=insuranceDesk(host);return}
    if(current==='withdrawals'){ dispose=withdrawalQueue(host);return }
    if(current==='quality'){dispose=qualityDesk(host,user,ticket=>{selectedTicket=ticket;navigate('chat')});return}
    if(current==='feedback'){dispose=feedbackDesk(host,user,ticket=>{selectedTicket=ticket;navigate('chat')});return}
    if(current==='reviews'){
      dispose=reviewQueue(host,user,ticket=>{selectedTicket=ticket;navigate('chat')},selectedReview)
      selectedReview=''
      return
    }
    if (current === 'chat') {
      dispose = inbox(host, user, selectedTicket,seq=>{selectedReview=seq;navigate('reviews')})
      selectedTicket = ''
      return
    }
    if (current === 'overview') {
      const r = await api('/staff/overview')
      if (v !== version) return
      host.append(
        el(
          'div',
          { class: 'metrics' },
          metric('客户账户', r.counts.users),
          metric('待审核商家', r.counts.applications),
          metric('待处理会话', r.counts.tickets),
          metric('未结 C2C 订单', r.counts.unsettled)
        ),
        ...(r.tradingQueue ? [tradingQueuePanel(r.tradingQueue)] : []),
        el(
          'div',
          { class: 'columns' },
          panel(
            '客户资产分布',
            el('div',{},button('核对平台资金总账',ledgerAudit,'btn small'),table(r.totals, [
              ['asset', '资产'],
              ['free', '可用'],
              ['held', '冻结']
            ]))
          ),
          panel(
            '链上收款地址',
            table(r.addresses, [
              ['network', '网络'],
              ['count', '地址总数'],
              ['unused', '待分配']
            ])
          )
        ),
        ...(r.tronDepositScan && (r.tronDepositScan.enabled || r.tronDepositScan.pendingReceipts || r.tronDepositScan.lastVerifiedBlock!=null) ? [panel('USDT · TRON 充值扫描',table([r.tronDepositScan],[
          ['source','来源',v=>v==='solidBlocks'?'自建固化节点':'TronGrid 已确认转入'],
          ['addresses','已分配地址'],['checkedAddresses','已有完整进度的地址'],
          ...(r.tronDepositScan.source==='solidBlocks' ? [['lowestBlock','最慢已扫描区块',v=>v??'—']] :
            [['checkedThroughMs','最慢已完成时段',v=>v==null?'—':beijingTime(v)],['pendingPages','分页进行中的地址']]),
          ['lastReceiptHeight','最近入账高度',v=>v??'—'],['lastVerifiedBlock','已核对固化高度',v=>v??'—']
        ]),table([r.tronDepositScan],[
          ['pendingReceipts','待复核历史交易'],['conflictingReceipts','凭证不符'],['affectedAccounts','受保护账户'],
          ['conflictHeight','网络状态',v=>v==null?'正常':'暂停 · 区块 '+v]
        ]),button('查看固化凭证复核',tronDepositReviews,'btn small'))] : []),
        panel('原生币充值核验',table(r.nativeNetworks,[
          ['network','主网'],['enabled','节点',v=>v?'已配置':'待配置'],['lastBlock','已扫描区块',v=>v==null?'—':String(v)],
          ['lastDeposit','最近原生币入账高度',v=>v==null?'—':String(v)],['pendingAddresses','待补扫地址',v=>String(v??0)],['affected','复核账户数'],['conflictHeight','区块复核',v=>v==null?'正常':'暂停 · '+v]
        ])),
        panel(
          '借贷资金池',
          el(
            'div',
            { class: 'row' },
            ...Object.entries(r.pools).map(([asset,amount])=>el('strong', {}, amount+' '+asset+' 可出借')),
            sandbox && r.sandboxAssets ? (r.sandboxAssets.claimed
              ? el('small',{class:'muted bundle-issued'},'四种测试币已领取，可从资金账户注资')
              : button('领取四种测试币',()=>dialog('领取现货与杠杆测试币',[],'确认领取',async()=>{
                  const receipt=await act({kind:'sandbox_trade_assets'})
                  if(!receipt?.claimed || !receipt.id)throw Error('请刷新核对测试币到账状态')
                  await show()
                },note('仅限当前隔离库，每个管理员限领一次。资金账户将增加 '+r.sandboxAssets.assets.map(x=>x.amount+' '+x.asset).join('、')+'。领取后可选择注资币种与数量。')),'btn small bundle-grant')):null,
            button(
              '从管理员资金账户注资',
              () =>
                dialog(
                  '向逐仓借贷池注资',
                  [{key:'asset',label:'注资币种',options:Object.keys(r.pools).map(s=>[s,s])},{ key: 'quantity', label: '从本管理员资金账户扣除的数量' }],
                  '确认注资',
                  async (f) => {
                    await act({ kind: 'fund_pool', ...f })
                    await show()
                  }
                ),
              'btn small'
            )
          )
        )
      )
      return
    }
    let section = current === 'trading' ? tableName : current
    if (current === 'p2p') {
      const field=el('input',{type:'search',placeholder:'输入完整 C2C 订单号',maxlength:36,required:true,pattern:'[a-fA-F0-9]{8}(-[a-fA-F0-9]{4}){3}-[a-fA-F0-9]{12}'})
      const form=el('form',{class:'toolbar'},field,el('button',{class:'btn',type:'submit'},'查订单号'))
      form.onsubmit=e=>{e.preventDefault();orderReceipt(field.value.toLowerCase())}
      host.append(form,button('平台待核收订单',releaseQueue,'btn small'))
    }
    if (current === 'users') {
      const field = el('input', { type: 'search', placeholder: '搜索账号、昵称或用户 ID', value: query })
      const f = el(
        'form',
        { class: 'toolbar' },
        field,
        el('button', { class: 'btn', type: 'submit' }, '搜索')
      )
      f.onsubmit = (e) => {
        e.preventDefault()
        query = field.value.trim()
        offset = 0
        show()
      }
      host.append(f)
    }
    if (current === 'trading')
      host.append(
        el(
          'div',
          { class: 'toolbar' },
          Object.entries(dataTabs).map(([k, n]) =>
            button(
              n,
              () => {
                tableName = k
                offset = 0
                tradingPages = []
                show()
              },
              'btn small' + (section === k ? ' primary' : '')
            )
          )
        )
      )
    if(section==='portfolio'){const uid=portfolioOwner;portfolioOwner='';dispose=portfolioDesk(host,user.id,uid);return}
    if(section==='pnlTarget'){const uid=targetOwner;targetOwner='';dispose=targetDesk(host,user.id,uid);return}
    if(section==='iceberg'){const uid=icebergOwner;icebergOwner='';dispose=icebergDesk(host,user.id,uid);return}
    if(section==='scaled'){const uid=scaledOwner;scaledOwner='';dispose=scaledDesk(host,user.id,uid);return}
    if(section==='grid'){const uid=gridOwner;gridOwner='';dispose=gridDesk(host,user.id,uid);return}
    if(section==='disconnect'){const uid=disconnectOwner;disconnectOwner='';dispose=disconnectDesk(host,user.id,uid);return}
    if(section==='twap'){const uid=twapOwner;twapOwner='';dispose=twapDesk(host,user.id,uid);return}
    if(section==='cooling'){const uid=coolingOwner;coolingOwner='';dispose=coolingDesk(host,user.id,uid);return}
    if(section==='futuresPnl'){const uid=pnlOwner;pnlOwner='';dispose=pnlDesk(host,uid);return}
    if(section==='leverageBatch'){dispose=leverageBatchDesk(host,user.id);return}
    if(section==='reductions'){dispose=reductionDesk(host,user.id);return}
    if(section==='reversals'){dispose=reversalDesk(host,user.id);return}
    if(section==='marketReferences'){dispose=referenceDesk(host,user.id);return}
    if(section==='fundingCover'){dispose=coverDesk(host,user.id,auditFunding);return}
    if(section==='transferBatch'){dispose=transferDesk(host,user.id);return}
    if(section==='walletRepay'){dispose=repayDesk(host,user.id);return}
    if(section==='marginExits'){dispose=marginExitDesk(host,user.id);return}
    if (['closeSettlements','positionMargin','positionLeverage','spotLists','spotConditions','positionExits','entryExits','perpConditions','fundingFees','closeBatches','orderCancellations','selfTrades'].includes(section)) {
      const closes=section==='closeSettlements'
      const openConditions=section==='perpConditions'
      const entries=section==='entryExits'
      const lists=section==='spotLists'
      const protection=section==='selfTrades'
      const cancellations = section === 'orderCancellations'
      const batches = section === 'closeBatches'
      const conditions = section === 'spotConditions'
      const exits = section === 'positionExits'
      const funding = section === 'fundingFees'
      const before = tradingPages[tradingPages.length - 1]
      const leverage=section==='positionLeverage'
      const resource = leverage ? '/positions/leverage/history' : openConditions ? '/perp/conditions' : entries ? '/positions/entry-exits' : closes ? '/positions/settlements' : lists ? '/spot/order-lists' : protection ? '/orders/prevented-matches' : cancellations ? '/orders/cancel-all' : batches ? '/positions/close-all' : exits ? '/positions/exits' : funding ? '/funding/payments' : conditions ? '/spot/conditions' : '/positions/margin/history'
      const page = await api(resource + '?scope=platform&limit=50' + (exits ? '&strategy=all' : '') + (before ? '&before=' + encodeURIComponent(before) : ''))
      if (v !== version) return
      const columns = leverage ? leverageColumns : openConditions ? conditionalColumns : entries ? [
        ['createdMs','设置时间',t=>date(t/1000)],['id','主单号',id],['owner','账户',id],['symbol','合约'],['side','方向',v=>v==='long'?'多仓':'空仓'],
        ['quantity','授权上限'],['exitProtection','价差保护',r=>r?[r.bps/100+'% · 规则 '+r.revision,...r.samples.map(s=>(s.leg==='takeProfit'?'止盈':'止损')+(s.qualified?'放行':'暂缓')+' · 标记 '+s.markPrice+' / 成交 '+s.tradePrice+' #'+s.fillSeq)].join('；'):'—'],['workingType','触发来源',v=>v==='mark'?'标记价':'合约成交价'],['takeProfit','止盈'],['stopLoss','止损'],
        ['state','状态',v=>({waiting:'等待主单首笔成交',armed:'保护已生效',triggered:'保护已执行',expired:'已结束',cancelled:'已撤销'})[v]],
        ['activation','首笔成交',v=>v?'#'+v.fillSeq+' · '+v.price:'—'],['attempts','触发及成交',xs=>xs.map(a=>(a.leg==='takeProfit'?'止盈':'止损')+' '+a.price+' · 成交 '+a.filled+(a.reason?' · '+a.reason:'')).join(' / ')||'—'],['reason','原因']
      ] : closes ? closeColumns : lists ? listColumns : protection ? preventionColumns : cancellations ? cancelColumns : batches ? batchColumns : exits ? exitColumns : funding ? [
        ['endsMs','结算时间',t=>date(t/1000)], ['symbol','合约'], ['ref','流水号'], ['contract','仓位',id],
        ['payer','付款账户',id], ['payee','收款账户',id], ['quantity','持仓数量'], ['mark','结算标记价'],
        ['ratePercent','资金费率',r=>r+'%'], ['expected','应付 USDT'], ['paid','实付 USDT'], ['shortfall','未收付'],
        ['fromFree','可用余额支付'], ['fromMargin','逐仓保证金支付']
      ] : conditions ? [
        ['createdAt','设单时间',t=>date(t/1000)], ['id','条件单号',id], ['owner','账户',id], ['wallet','钱包',w=>w==='spot'?'现货':'逐仓'],
        ['symbol','交易对'], ['side','方向',s=>s==='buy'?'买入':'卖出'], ['quantity','数量',(q,r)=>q+' '+r.symbol], ['state','状态',s=>({armed:'等待触发',working:'子单挂单中',filled:'已成交',expired:'到期',cancelled:'已撤余'})[s]],
        ['takeProfit','止盈',legTerms], ['stopLoss','止损',legTerms], ['trailing','跟踪进度',v=>v?Object.entries(v).map(([k,t])=>(k==='stopLoss'?'止损':'止盈')+' · '+({waiting:'等待开始',tracking:'跟踪中',ended:'已结束',triggered:'回调已触发'}[t.status])+(t.extreme?' · 极值 '+t.extreme.price+' / 触发线 '+t.stopPrice:'')+(t.crossing?' · 成交 #'+t.crossing.seq:'')).join(' / '):'—'], ['executionPricing','取价凭证',v=>v?(v.quote?v.quote.peggedPrice+' USDT · 盘口 #'+v.quote.bookRevision:v.reason)+' · 参照成交 #'+v.fill:'—'], ['reserved','当前冻结'], ['asset','冻结币种'],
        ['marginCredit','逐仓借还',(v,r)=>v?creditLabels[v.sideEffectType]+' · 借入 '+v.borrowed+' · 剩余本金 '+v.openPrincipal+' '+r.asset:'—'],['referencePrice','设单参考价'], ['observedPrice','实际触发价'], ['observedSeq','触发成交编号'], ['order','子单成交量',o=>o?.filled || '—'], ['reason','原因']
      ] : [
        ['createdMs', '时间', t => date(t / 1000)], ['id', '流水号', id], ['owner', '账户', id],
        ['contract','仓位',id], ['symbol','合约'], ['side','持仓方向', s => s === 'long' ? '多仓' : '空仓'],
        ['direction','操作', (s,r) => r.automatic?'自动追加':s === 'add' ? '追加' : '取回'], ['amount','数量 USDT'],
        ['marginBefore','调整前'], ['marginAfter','调整后'], ['freeAfter','钱包可用'],
        ['mark','核验标记价'], ['triggerAfter','调整后本方触发价']
      ]
      const actions = leverage ? row=>button("查看回执",()=>showLeverage(row),"btn small") : entries ? row=>row.attempts.map(a=>button((a.leg==='takeProfit'?'止盈':'止损')+'逐仓记录',()=>showEntryLeg(row,a),'btn small')) : closes ? row=>button('查看结算流水',()=>closeDetail(row),'btn small') : lists ? row=>button('查看明细',()=>showList(row,legTerms,showSpotListVersions),'btn small') : conditions ? row => [row.marginCredit ? button('本组借还流水',()=>showMarginCredit(row),'btn small') : null, row.sizeRevision && row.sizeRevision!=='0' ? button('减量记录',()=>showReductions(row),'btn small') : null] : protection ? row => button('查看保护回执',()=>showPrevention(row),'btn small') : cancellations ? row => button('查看撤单',()=>showCancelBatch(row),'btn small') : batches ? row => button('查看平仓',()=>showCloseBatch(row),'btn small') : exits ? row => button('查看执行',()=>showExit(row),'btn small') : funding ? row => button('核对本期', () => auditFunding(row), 'btn small') : undefined
      if (leverage)host.append(button('核对持仓杠杆和总账',ledgerAudit,'btn small'))
      if (conditions) host.append(button('核对逐仓条件借还',auditMarginCredit,'btn small'))
      if(openConditions)host.append(button('价差保护规则',conditionalRules,'btn small'),button('核对条件开仓',auditConditions,'btn small'))
      if(entries)host.append(button('核对开仓保护',auditEntryExits,'btn small'))
      if (exits) host.append(button('核对换手保护',auditExitCoverage,'btn small'))
      if (closes) host.append(button('核对平仓账本',auditCloses,'btn small'))
      const records=table(page.items,columns,actions)
      if(leverage)records.classList.add('leverage-records')
      if(lists)records.classList.add('spot-list-table')
      host.append(panel(leverage?'持仓杠杆调整记录':openConditions?'合约条件开仓':entries?'开仓止盈止损':closes?'平仓结算明细 · USDT':lists?'成交后止盈止损记录':protection ? '自成交保护记录' : cancellations ? '批量撤单记录' : batches ? '市价全部平仓记录' : exits ? '合约平仓条件记录' : funding ? '永续资金费收付明细' : conditions ? '现货与逐仓条件委托' : '逐仓保证金调整记录', records), el('div', {class: 'toolbar'},
        tradingPages.length ? button('上一页', () => { tradingPages.pop(); show() }, 'btn small') : null,
        el('span', {class:'muted'}, '第 ' + (tradingPages.length + 1) + ' 页'),
        page.next ? button('下一页', () => { tradingPages.push(page.next); show() }, 'btn small') : null
      ))
      return
    }
    const rows = await api('/staff/' + section + '?offset=' + offset + '&q=' + encodeURIComponent(query))
    if (v !== version) return
    const fields = {
      users: [
        ['login', '账号'],
        ['nick', '显示名称'],
        ['role', '角色', (s) => ({ customer: '客户', admin: '管理员', support: '客服' })[s]],
        ['merchant', 'U 商', (s) => (s === 'pending' ? '待审核' : status(s))],
        ['bond_required', '应缴 USDT'],
        ['bond_posted', '已缴 USDT'],
        ['ad_cleanup','广告清算',v=>v?'正在下架':'—'],
        ['exit_state','最近退保',v=>merchantExitStates[v]||'—'],
        ['frozen', '资金', (s) => (s ? '已冻结' : '正常')],
        ['authenticator_enabled', '验证器', value=>value?'已绑定':'未绑定'],
        ['banned', '登录', (s,r) => r.self_disabled ? (r.manual_banned ? '自主停用 · 平台封禁' : '自主停用') : (s ? '已封禁' : '正常')]
      ],
      p2p: [
        ['id', '订单', id],
        ['buyer', '买方', id],
        ['seller', '卖方', id],
        ['quantity', 'USDT'],
        ['fiat', 'CNY'],
        ['method', '支付方式'],
        ['payment_reference', '通道回执', (v) => v || '—'],
        ['state', '状态', status],
        ['created', '时间', date]
      ],
      claims: [
        ['order_id', '订单', id],
        ['merchant_name', '商家'],
        ['beneficiary_name', '赔付给'],
        ['amount', '赔付 USDT'],
        ['disposition','处理方式',v=>dispositions[v]||v],
        ['proposer_name', '提议人'],
        ['reason', '核验意见'],
        [
          'state',
          '状态',
          (v, r) =>
            v === 'rejected' && r.reviewed_by === r.proposed_by
              ? '已撤回'
              : { pending: '待复核', approved: '已执行', rejected: '已退回' }[v]
        ],
        ['reviewer_name', '复核人'],
        ['review_reason', '复核意见']
      ],
      orders: [
        ['id', '委托', id],
        ['uid', '用户', id],
        ['venue', '市场'],
        ['symbol', '币种'],
        ['side', '方向'],
        ['quoteOrder','按金额市价委托',quoteOrderDetails],
        ['chart_trade','K 线取价',(v,r)=>{
          const o=r.drawingOrigin
          if(o)return el('details',{},el('summary',{},drawingTitle(o.drawing)),el('small',{},o.price+' USDT · '+o.interval),el('small',{},beijingTime(o.drawing.atMs)))
          return v?el('details',{},el('summary',{},'#'+v),el('small',{},r.chart_trade_price+' USDT · '+beijingTime(r.chart_trade_ms))):'—'
        }],
        ['price', '委托价格', (price,r) => {
          const quote=r.spotPeg || r.pricing
          if(!quote)return price
          const label=r.spotPeg ? (quote.pegPriceType==='PRIMARY_PEG'?'排队价':'对手价')+' · 第 '+quote.level+' 档' : bookPricing(r.price_match)
          return el('details',{},el('summary',{},price,el('small',{},label)),el('small',{},beijingTime(quote.atMs)+' · 盘口 #'+quote.bookRevision),el('small',{},quote.levels.join(' / ')))
        }],
        ['time_in_force', '有效方式', (v, r) => v === 'GTD' ? el('div', {}, 'GTD 至', el('small', {}, beijingTime(r.good_till_ms))) : r.kind === 'market' ? '保护市价' : v === 'POST_ONLY' ? '只挂单' : v],
        ['quantity','数量',(v,r)=>r.iceberg_qty?el('div',{},v,el('small',{},'冰山上限 '+r.iceberg_qty+' · 展示 '+r.book_left)):r.quoteOrder?v+' '+r.symbol+'（撮合前估算）':v],
        ['remaining','余量',(v,r)=>r.quoteOrder?v+' '+r.symbol+'（未使用估算量）':v],
        ['state', '状态', (v,r) => {
          if (!r.expired_ms) return v === 'expired' ? '已到期' : v === 'filled' ? '已成交' : status(v)
          const unit=r.venue==='spot' && r.side==='sell' ? r.symbol : 'USDT'
          return el('div', {}, '定时到期', el('small', {}, beijingTime(r.expired_ms)),
            el('small',{},r.intent==='close'?'释放可平 '+r.expired_quantity+' '+r.symbol:'解冻 '+r.expiry_release+' '+unit),
            r.expiry_repaid && r.expiry_repaid!=='0'?el('small',{},'其中还款 '+r.expiry_repaid+' '+unit):null)
        }]
      ],
      fills: [
        ['seq', '序号'],
        ['venue', '市场'],
        ['symbol', '币种'],
        ['price', '成交价'],
        ['quantity', '成交量'],
        ['created', '时间', date]
      ],
      contracts: [
        ['id', '仓位', id],
        ['symbol', '合约'],
        ['buyer', '多方', id],
        ['seller', '空方', id],
        ['quantity', '数量'],
        ['entry', '开仓价'],
        ['state', '状态', status]
      ],
      loans: [
        ['uid', '账户', id],
        ['symbol', '逐仓'],
        ['asset', '币种'],
        ['principal', '未还本金'],
        ['interest', '当前应还利息'],
        ['owed', '应还本息'],
        ['as_of', '估算时间', date]
      ],
      loan_events: [
        ['reference','流水编号'],['uid','账户',id],['symbol','逐仓交易对',v=>v+'/USDT'],['asset','币种'],['action','操作',v=>({borrow:'借入',repay:'还款',opening:'期初负债'}[v] || v)],
        ['source','来源',v=>(loanSources[v] || v)],
        ['amount','总额'],['principal_part','本金'],['interest_part','利息'],['order_id','委托编号',id],['created','时间',date]
      ],
      movements: [
        ['seq', '序号'],
        ['uid', '账户', id],
        ['wallet', '子账户'],
        ['asset', '资产'],
        ['free_delta', '可用变动'],
        ['held_delta', '冻结变动'],
        ['reason', '业务'],
        ['created', '时间', date]
      ],
      deposits: [
        ['network', '网络'],
        ['txid', '交易哈希'],
        ['asset', '资产'],
        ['amount', '到账数量'],
        ['uid', '用户', id],
        ['height', '区块高度']
      ],
      audit: [
        ['created', '时间', date],
        ['actor', '操作人', id],
        ['action', '操作', value => ({android_hardware_bind:'绑定 Android 硬件密钥',margin_limit:'逐仓杠杆上限',set_bnb_fee:'现货与逐仓 BNB 抵扣设置',set_perp_bnb_fee:'合约 BNB 抵扣设置'})[value] || value],
        ['target', '目标'],
        ['reason', '原因']
      ]
    }
    const acts =
      section === 'loans' || section === 'loan_events' ? r=>[
        button('利息账单',()=>showInterest(r),'btn small inspect-interest'),
        button('杠杆上限',()=>showMarginLimit(r),'btn small inspect-margin-limit')
      ] : section === 'fills' ? r=>r.venue==='spot'
        ? [button('买方交割',()=>spotDelivery(r.buy,r.delivery_fill),'btn small'),button('卖方交割',()=>spotDelivery(r.sell,r.delivery_fill),'btn small')]
        : [] : section === 'users'
        ? userActions
        : section === 'claims'
          ? (r) =>
              r.state === 'pending' && r.proposed_by !== user.id
                ? [
                    button('通过赔付', () => reviewClaim(r, 'approved'), 'btn small'),
                    button('退回申请', () => reviewClaim(r, 'rejected'), 'btn small')
                  ]
                : []
          : section === 'p2p'
            ? (o) => [
                button('订单回执',()=>orderReceipt(o.id),'btn small'),
                ...(o.review_restricted ? [button('进入安全复核',()=>{selectedReview=o.review_id;navigate('reviews')},'btn small')] : o.state === 'disputed'
                  ? [
                      button('裁决放币', () => resolve(o, 'resolve_release'), 'btn small'),
                      button('退回卖方', () => resolve(o, 'resolve_refund'), 'btn small danger')
                    ]
                  : [])
              ]
            : null
    if (section === 'loans' || section === 'loan_events') host.append(el('div',{class:'toolbar'},button('核对逐仓借贷',auditMarginLoans,'btn small'),button('杠杆设置记录',()=>showMarginLimit({}),'btn small lookup-margin-limit'),button('自动补仓记录',showTopUps,'btn small'),button('核对自动补仓',auditTopUps,'btn small'),button('逐仓风险通知',showMarginCalls,'btn small'),button('核对风险通知',auditMarginCalls,'btn small')))
    if(section==='fills')host.append(el('div',{class:'toolbar'},button('核对现货交割',auditDeliveries,'btn small')))
    const records = table(rows, fields[section], acts)
    if (section==='orders') records.classList.add('order-table')
    host.append(
      section === 'claims'
        ? el('section', { class: 'panel' }, records)
        : panel(
            current === 'trading' ? dataTabs[section] : sections[current],
            records
          ),
      el(
        'div',
        { class: 'toolbar' },
        el('span', { class: 'muted' }, '第 ' + (Math.floor(offset / 100) + 1) + ' 页'),
        offset
          ? button(
              '上一页',
              () => {
                offset -= 100
                show()
              },
              'btn small'
            )
          : null,
        rows.length === 100
          ? button(
              '下一页',
              () => {
                offset += 100
                show()
              },
              'btn small'
            )
          : null
      )
    )
  } catch (e) {
    if (v === version) host.replaceChildren(el('p', { class: 'notice bad' }, e.message))
  }
}
function changeUser(r, k) {
  const prior = k === 'banned' ? r.manual_banned : r[k]
  const label = k === 'frozen' ? (prior ? '解冻' : '冻结资金') : prior ? '解除平台封禁' : '封禁登录'
  dialog(
    label + ' · ' + r.login,
    [{ key: 'reason', label: '操作原因', area: true }],
    label,
    async (f) => {
      await act({ kind: 'user_control', target: r.id, field: k, value: !prior, ...f })
      feedback('账户状态已更新')
      await show()
    }
  )
}
function review(r, decision) {
  dialog(
    (decision === 'approved' ? '通过' : '退回') + ' U 商申请 · ' + r.login,
    [
      ...(decision === 'approved'
        ? [{ key: 'required', label: '履约保证金 USDT', placeholder: '填写核定额度' }]
        : []),
      { key: 'reason', label: '审核意见' }
    ],
    '确认审核',
    async (f) => {
      await act({ kind: 'merchant_review', target: r.id, decision, ...f })
      await show()
    }
  )
}
function resolve(r, step) {
  refundDialog(r.review_id,
    '裁决 C2C 申诉 · ' + id(r.id),
    [{ key: 'reason', label: '核验依据与裁决原因', area: true }],
    '确认结算 ' + r.quantity + ' USDT',
    async (f) => {
      await act({ kind: 'p2p_step', id: r.id, review:r.review_id, step, ...f })
      await show()
    }
  )
}
function reviewClaim(r, decision) {
  const verdict = decision === 'approved' ? '通过赔付' : '退回申请'
  const disposition=dispositions[r.disposition]
  refundDialog(r.review_seq,
    verdict + ' · ' + r.beneficiary_name + ' · ' + r.amount + ' USDT',
    [{ key: 'reason', label: '复核依据', area: true }],
    decision === 'approved' ? disposition + ' · 保证金 '+r.amount+' USDT' : '确认退回',
    async (f) => {
      await act({ kind: 'bond_review', id: r.id, decision, ...f })
      await show()
    }
  )
}
function userActions(r) {
  if (r.role !== 'customer') return []
  return [
    button('商家广告',()=>merchantListings(r),'btn small'),
    r.merchant === 'approved' ? button('营业记录',()=>merchantListings(r,'business'),'btn small') : null,
    r.exit_state ? button('退保记录',()=>merchantListings(r,'exits'),'btn small') : null,
    button(r.frozen ? '解冻' : '冻结', () => changeUser(r, 'frozen'), 'btn small'),
    button('资产分析',()=>{portfolioOwner=r.id;tableName='portfolio';navigate('trading')},'btn small'),
    button('资金流水',()=>walletHistory(r.id),'btn small'),
    button('合约盈亏',()=>{pnlOwner=r.id;tableName='futuresPnl';navigate('trading')},'btn small'),
    button('导出账单',()=>customerStatements(r.id),'btn small'),
    button('转出保护',()=>{outboundOwner=r.id;navigate('outbound')},'btn small'),
    button('盈亏全平',()=>{targetOwner=r.id;tableName='pnlTarget';navigate('trading')},'btn small'),
    button('冰山委托',()=>{icebergOwner=r.id;tableName='iceberg';navigate('trading')},'btn small'),
    button('分批委托',()=>{scaledOwner=r.id;tableName='scaled';navigate('trading')},'btn small'),
    button('现货网格',()=>{gridOwner=r.id;tableName='grid';navigate('trading')},'btn small'),
    button('断线保护',()=>{disconnectOwner=r.id;tableName='disconnect';navigate('trading')},'btn small'),
    button('分时委托',()=>{twapOwner=r.id;tableName='twap';navigate('trading')},'btn small'),
    button('交易冷静期',()=>{coolingOwner=r.id;tableName='cooling';navigate('trading')},'btn small'),
    button('紧急保护记录',()=>accountProtectionHistory(r),'btn small'),
    button(r.manual_banned ? '解封' : '封禁', () => changeUser(r, 'banned'), 'btn small danger'),
    button(
      '联系',
      () =>
        dialog(
          '联系 ' + r.nick,
          [
            { key: 'subject', label: '主题', max: 80 },
            { key: 'body', label: '首条消息', area: true, max: 3000 }
          ],
          '发送',
          async (f) => {
            const t = await act({ kind: 'staff_contact', target: r.id, ...f })
            selectedTicket = t.id
            navigate('chat')
          }
        ),
      'btn small'
    ),
    ...(r.merchant === 'pending'
      ? [
          button('通过', () => review(r, 'approved'), 'btn small'),
          button('退回', () => review(r, 'rejected'), 'btn small')
        ]
      : r.merchant === 'approved' && r.bond_required === '0'
        ? [button('核定保证金', () => review(r, 'approved'), 'btn small')]
        : [])
  ]
}
addEventListener('staff-logout', event => loginView(event.detail || '登录已过期'))
document.addEventListener('visibilitychange', verifyStaffSession)
addEventListener('focus', verifyStaffSession)
addEventListener('pageshow', verifyStaffSession)
setInterval(verifyStaffSession, 30_000)
async function boot() {
  try {
    const service = await api('/health')
    localLogin = /^[0-9a-f]{64}$/.test(service.testLoginScope || '')
    sandbox = service.mode === 'c2c-sandbox'
    dualReference = service.perpetualSource===dualSource
    bitgetReference = sandbox && service.perpetualSource==='bitget-usdt-futures'
    labMode = service.mode
    await requireStaffTransport()
    await start()
  } catch (error) {
    root.replaceChildren(el('section', { class: 'login' },
      el('h1', {}, '交易运营工作台'), el('p', { role: 'alert' }, error.message || '无法连接工作台'),
      button('重新连接', boot, 'btn')))
  }
}
void boot()
