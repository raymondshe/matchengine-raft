import { api, session } from './api.js'
import { el, button, note, feedback } from './ui.js'
import { beginMailCode, finishMailCode, mailCodeReceipt, mailCodeRules, validMailCode, validMailCodeStatus } from '/shared/security/mail-code.js'

export function mailCodeDialog(user) {
  const original = session()
  const dialog = el('dialog',{class:'password-dialog','aria-label':'邮件防钓鱼码'})
  const body = el('div',{class:'mail-code-form'})
  const message = el('p',{'aria-live':'polite'})
  const draft = el('input',{type:'text',maxlength:8,autocomplete:'off',autocapitalize:'none',spellcheck:'false',name:'mailMarker'})
  const mail = el('input',{type:'text',inputmode:'numeric',maxlength:8,autocomplete:'one-time-code',name:'mailProof'})
  const factor = el('input',{type:'text',inputmode:'numeric',maxlength:6,name:'factorProof'})
  const key = 'exchange.staff.mail-code.operation.' + user.id
  let operation = sessionStorage.getItem(key), state, proof, busy = false, offset = 0
  const current = () => dialog.open && session() === original
  const close = () => dialog.close()
  const terms = () => ({revision:state.revision,newCode:draft.value})
  const field = (label,input) => el('label',{},el('span',{},label),input)

  function done() {
    if (sessionStorage.getItem(key) === operation) sessionStorage.removeItem(key)
    close()
    feedback('防钓鱼码已生效')
  }
  async function run(action) {
    if (!current() || busy) return
    busy = true
    message.textContent = ''
    update()
    try { await action() }
    catch (e) { if (current()) message.textContent = e.message }
    finally { busy = false; update() }
  }
  const send = button('发送验证码',() => run(async () => {
    if (!operation) {
      operation = [...crypto.getRandomValues(new Uint8Array(16))].map(n => n.toString(16).padStart(2,'0')).join('')
      sessionStorage.setItem(key,operation)
    }
    const r = await beginMailCode(api,user.id,terms(),operation)
    if (!current()) return
    if (r.item) { done(); return }
    proof = r
    offset = r.serverNow * 1000 - Date.now()
    mail.value = factor.value = ''
    render()
    mail.focus()
  }))
  const submit = button('确认设置',() => run(async () => {
    await finishMailCode(api,user.id,terms(),operation,proof,mail.value,factor.value)
    if (current()) done()
  }),'btn primary')
  const edit = button('修改',() => {
    proof = null
    mail.value = factor.value = ''
    render()
    draft.focus()
  },'btn small')
  function update() {
    const now = Math.floor((Date.now() + offset) / 1000)
    const left = Math.max(0,(proof?.resendAt || 0) - now)
    draft.disabled = busy || !!proof
    edit.disabled = busy
    send.disabled = busy || !state || !validMailCode(draft.value) || left > 0
    send.textContent = left ? left + ' 秒后重发' : proof ? '重新发送' : '发送验证码'
    submit.disabled = busy || !proof || proof.expires <= now || !/^\d{8}$/.test(mail.value) ||
      (proof.authenticatorRequired && !/^\d{6}$/.test(factor.value))
  }
  function render() {
    const enabled = state.enabled
    submit.textContent = enabled ? '确认更换' : '确认启用'
    body.replaceChildren(
      note((enabled ? '已启用。' : '未设置。') + '设置后可在平台邮件首行核对你选择的字符。'),
      field(enabled ? '新的防钓鱼码' : '防钓鱼码',draft),note(mailCodeRules),
      ...(proof ? [edit] : []),field('绑定邮箱 · ' + user.login,mail),send,
      ...(proof?.authenticatorRequired ? [field('验证器动态码',factor)] : []),
      message,el('div',{class:'row'},button('返回',close),submit))
    update()
  }
  for (const input of [draft,mail,factor]) input.addEventListener('input',update)
  const timer = setInterval(update,1000)
  dialog.addEventListener('close',() => {
    clearInterval(timer)
    removeEventListener('staff-logout',close)
    draft.value = mail.value = factor.value = ''
    proof = null
    dialog.remove()
  },{once:true})
  addEventListener('staff-logout',close)
  dialog.append(el('h2',{},'邮件防钓鱼码'),body)
  body.append(message,button('返回',close))
  document.body.append(dialog)
  dialog.showModal()
  void run(async () => {
    const r = await api('/auth/security')
    if (!current()) return
    if (r.owner !== user.id || !validMailCodeStatus(r.mailCode)) throw Error('无法核对当前账户防钓鱼码状态')
    state = r.mailCode
    if (operation && await mailCodeReceipt(api,user.id,operation)) { if (current()) done(); return }
    if (current()) render()
  })
}
