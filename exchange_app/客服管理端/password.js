import { api, session, setToken } from './api.js'
import { el, button, note, feedback } from './ui.js'

export function passwordDialog(user, onLogout) {
  const owner = session()
  const modal = el('dialog', { class:'password-dialog', 'aria-label':'更换登录密码' })
  const old = el('input', { type:'password', name:'current', autocomplete:'current-password', required:true })
  const next = el('input', { type:'password', name:'new', autocomplete:'new-password', minlength:15, maxlength:128, required:true })
  const code = el('input', { name:'code', inputmode:'numeric', pattern:'[0-9]{8}', maxlength:8, autocomplete:'one-time-code', required:true })
  const status = el('div', {role:'status'})
  const field = (label, input) => el('label', {class:'field'}, label, input)
  let challenge = '', deadline = 0, timer, sending = false, saving = false
  const current = () => modal.open && session() === owner
  const send = button('发送验证码', async () => {
    if (sending || saving || Date.now() < deadline || !old.reportValidity()) return
    sending = true
    update()
    try {
      const r = await api('/auth/challenge', 'POST', {email:user.login, purpose:'password', password:old.value})
      if (!current()) return
      challenge = r.challenge
      code.value = ''
      deadline = Date.now() + r.resendAfter * 1000
      status.textContent = r.delivery === 'local-mailbox' ? '验证码已投递至后端开发信箱。' : '验证码已发送至绑定邮箱。'
      clearInterval(timer)
      timer = setInterval(update, 500)
    } catch (e) {
      if (current()) status.textContent = e.message
    } finally {
      sending = false
      update()
    }
  })
  const submit = el('button', {class:'btn primary',type:'submit'}, '更换密码并退出')
  const cancel = button('取消', () => modal.close())
  function update() {
    const seconds = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
    if (!seconds) clearInterval(timer)
    send.textContent = seconds ? seconds + ' 秒后重发' : '发送验证码'
    send.disabled = sending || saving || seconds > 0
    cancel.disabled = saving
    submit.disabled = sending || saving
  }
  const otp=el('input',{inputmode:'numeric',maxlength:6,autocomplete:'one-time-code',placeholder:'6 位动态码'})
  const factorField=field('验证器动态码',otp)
  factorField.hidden=true
  const form = el('form', {class:'stack'}, note('绑定邮箱 ' + user.login), field('当前密码',old),
    field('新密码（15 至 128 个字符）',next), field('邮箱验证码',code), send, factorField,
    note('更换后须重新登录，提币保护持续 24 小时。'), status, el('div',{class:'row'},cancel,submit))
  form.onsubmit = async event => {
    event.preventDefault()
    if (sending || saving || !current()) return
    if (!challenge || !/^[0-9]{8}$/.test(code.value)) { status.textContent = '请先获取并输入本次邮箱验证码'; return }
    if (old.value === next.value) { status.textContent = '新密码须与当前密码不同'; return }
    saving = true
    update()
    try {
      const r = await api('/auth/password','POST',{email:user.login,password:old.value,newPassword:next.value,challenge,code:code.value,authenticatorCode:otp.value})
      if (!current()) return
      if (!r?.ok || r.owner !== user.id) throw Error('请重新登录核对密码变更结果')
      modal.close()
      setToken('')
      onLogout()
      feedback('密码已更换，请重新登录')
    } catch (e) {
      if(current() && e.status===428){factorField.hidden=false;otp.focus()}
      if (current()) status.textContent = e.message
    } finally {
      saving = false
      update()
    }
  }
  const revoked = () => modal.close()
  addEventListener('staff-logout',revoked)
  modal.addEventListener('cancel', e => { if (saving) e.preventDefault() })
  modal.addEventListener('close', () => {
    clearInterval(timer)
    old.value = ''; next.value = ''; code.value = ''; otp.value=''; challenge = ''
    removeEventListener('staff-logout', revoked)
    modal.remove()
  }, {once:true})
  modal.append(el('h2',{},'更换登录密码'),form)
  document.body.append(modal)
  modal.showModal()
}
