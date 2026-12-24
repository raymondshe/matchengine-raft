import { maskEditor, jpegPayload } from '/shared/security/photo-mask.js'
import { api, session } from './api.js'
import { el, button, feedback, date } from './ui.js'
import {
  thumbnail,
  fullPhoto,
  fitPhoto,
  photoCaption,
  photoPath,
  photoRule,
  photoLimit,
  photoRequests
} from '/shared/security/support-photos.js'
const key = () =>
  Array.from(crypto.getRandomValues(new Uint8Array(18)), (b) => b.toString(16).padStart(2, '0')).join('')
const accept = 'image/jpeg,image/png'
export function photoDesk(owner, composer, refresh) {
  const login = session(),
    list = new Map()
  let state,
    dlg,
    choosing,
    epoch = 0
  const live = (s) => s && s === state && session() === login
  const picker = el('input', {
    hidden: true,
    type: 'file',
    accept,
    class: 'chat-picker',
    'aria-label': '选择聊天图片'
  })
  const attach = button(
    '图片',
    () => {
      choosing = state
      picker.click()
    },
    'btn chat-attach'
  )
  attach.title = '发送图片，也可粘贴截图'
  const repair = button('核对发送结果', () => submit(true), 'btn small staff-photo-resolve')
  const banner = el('div', { class: 'chat-retry', hidden: true }, '一张图片待核对', repair)
  composer.before(banner)
  composer.prepend(attach, picker)
  attach.hidden = true
  function render() {
    if (!state) {
      banner.hidden = attach.hidden = true
      return
    }
    try {
      const k = state.ops.pending()
      attach.hidden = !state.send
      attach.disabled = !!k || state.busy
      repair.disabled = state.busy
      banner.hidden = !k || state.busy
    } catch (e) {
      attach.disabled = true
      feedback(e.message, true)
    }
  }
  function reset() {
    epoch++
    state = choosing = null
    if (dlg?.open) dlg.close()
    list.clear()
    picker.value = ''
    render()
  }
  function sync(ticket, visible, send) {
    if (!visible || !ticket || login !== session()) {
      reset()
      return
    }
    if (state?.ticket !== ticket) {
      reset()
      const name = 'exchange.staff.photo.v1.' + owner + '.' + ticket
      const ops = photoRequests(owner, ticket, {
        get: () => sessionStorage.getItem(name),
        set: (k) => sessionStorage.setItem(name, k),
        remove: () => sessionStorage.removeItem(name)
      })
      state = { ticket, ops, send, busy: false }
    }
    state.send = send
    if (!send && dlg?.classList.contains('staff-image-send')) dlg.close()
    for (const [id, { message: m, element }] of list) {
      if (!element.isConnected) {
        list.delete(id)
        continue
      }
      if (m.image.expires * 1000 <= Date.now()) {
        element.replaceWith(el('span', {}, '图片已过期'))
        list.delete(id)
        if (dlg?.dataset.photo === id) dlg.close()
      }
    }
    render()
  }
  function modal(name, cls) {
    if (dlg?.open) dlg.close()
    const d = el('dialog', { 'aria-label': name, class: cls })
    d.addEventListener(
      'close',
      () => {
        d.remove()
        if (dlg === d) dlg = null
      },
      { once: true }
    )
    document.body.append(d)
    dlg = d
    return d
  }
  function pick(file, s) {
    if (!file || !live(s) || !s.send || s.busy) return
    if (!accept.split(',').includes(file.type) || !file.size || file.size > 4194304) {
      feedback(photoLimit, true)
      return
    }
    const src = URL.createObjectURL(file)
    const d = modal('发送图片', 'staff-image-send')
    let upload = file,
      dispose
    const send = button('确认发送', () => submit(false, upload, d), 'btn primary staff-photo-send')
    const back = button('取消', () => d.close())
    const edit = button(
      '遮挡隐私',
      () => {
        if (!live(s) || !s.send || s.busy || send.disabled) return
        const host = el('div', {})
        const children = Array.from(d.childNodes)
        d.replaceChildren(el('h2', {}, '遮挡隐私'), host)
        const restore = () => {
          dispose?.()
          dispose = null
          d.replaceChildren(...children)
        }
        dispose = maskEditor(
          host,
          preview.src,
          (value) => {
            const data = Uint8Array.from(atob(jpegPayload(value)), (ch) => ch.charCodeAt(0))
            if (!data.length || data.byteLength > 4194304) throw Error('图片过大')
            upload = new Blob([data], { type: 'image/jpeg' })
            send.disabled = true
            preview.src = value
            edit.textContent = '继续遮挡'
            restore()
          },
          restore
        )
      },
      'btn staff-photo-edit'
    )
    const preview = el('img', {
      src,
      alt: '待发送图片',
      onload: () => {
        send.disabled = false
      },
      onerror: () => {
        send.disabled = true
        feedback('无法预览所选图片', true)
      }
    })
    send.disabled = true
    d.append(
      el('h2', {}, '发送图片'),
      preview,
      el('p', {}, photoRule),
      el('small', {}, photoLimit),
      el('div', { class: 'row' }, back, edit, send)
    )
    d.addEventListener(
      'close',
      () => {
        dispose?.()
        URL.revokeObjectURL(src)
      },
      { once: true }
    )
    d.showModal()
  }
  picker.onchange = () => {
    const file = picker.files[0]
    picker.value = ''
    pick(file, choosing)
    choosing = null
  }
  composer.addEventListener('paste', (e) => {
    const file = Array.from(e.clipboardData?.files || []).find((x) => x.type.startsWith('image/'))
    if (file) {
      e.preventDefault()
      pick(file, state)
    }
  })
  async function submit(resolve, file, d) {
    const s = state
    if (!live(s) || s.busy || (!resolve && !s.send)) return
    s.busy = true
    render()
    if (d) for (const b of d.querySelectorAll('button')) b.disabled = true
    try {
      const path = photoPath(s.ticket)
      let id
      if (resolve) id = await s.ops.resolve((k) => api(path + '/resolve', 'POST', {}, k))
      else {
        const data = await file.arrayBuffer()
        if (!live(s) || !s.send || !d.open) return
        id = await s.ops.post(key(), (k) => api(path, 'POST', data, k))
      }
      if (live(s) && resolve) feedback(id ? '已核对，图片已发送' : '原图片未受理，已作废，可以重新选择')
    } catch (e) {
      if (live(s)) feedback(e.message, true)
    } finally {
      if (d?.open) d.close()
      s.busy = false
      if (live(s)) {
        render()
        await refresh()
      }
    }
  }
  function bubble(m) {
    if (!m.image) return el('div', {}, m.body)
    const src = thumbnail(m)
    if (!src) return el('div', {}, photoCaption(m))
    const { width, height } = fitPhoto(m.image.width, m.image.height, 190, 188)
    const element = button(
      el('img', { src, width, height, alt: '查看聊天图片' }),
      () => view(m),
      'staff-chat-image'
    )
    list.set(m.cursor, { message: m, element })
    return element
  }
  async function view(m) {
    const s = state
    if (!live(s) || !thumbnail(m)) return
    const v = ++epoch
    const d = modal('聊天图片', 'staff-image-view')
    d.dataset.photo = m.cursor
    const all = Array.from(list.values())
      .map((x) => x.message)
      .sort((a, b) => a.cursor.length - b.cursor.length || a.cursor.localeCompare(b.cursor))
    const i = all.indexOf(m)
    const canvas = el('div', { class: 'staff-image-canvas' }, '正在读取图片…')
    const close = button('关闭', () => d.close(), 'btn small')
    const back = button('上一张', () => view(all[i - 1]), 'btn small staff-photo-prev')
    const next = button('下一张', () => view(all[i + 1]), 'btn small staff-photo-next')
    let zoom = 1
    const img = el('img', { alt: '聊天大图' })
    const resize = (n) => {
      zoom = n
      const dims = fitPhoto(
        m.image.width,
        m.image.height,
        canvas.clientWidth - 16,
        canvas.clientHeight - 16,
        n
      )
      img.width = dims.width
      img.height = dims.height
      minus.disabled = n === 1
      plus.disabled = n === 4
      fit.textContent = n === 1 ? '适应窗口' : n + '×'
    }
    const minus = button('缩小', () => resize(zoom - 1), 'btn small')
    const plus = button('放大', () => resize(zoom + 1), 'btn small staff-photo-zoom')
    const fit = button('适应窗口', () => resize(1), 'btn small')
    back.disabled = i <= 0
    next.disabled = i >= all.length - 1
    d.append(
      el('div', { class: 'panel-head' }, el('strong', {}, m.nick + ' · ' + date(m.created)), close),
      canvas,
      el(
        'div',
        { class: 'row' },
        back,
        i + 1 + ' / ' + all.length,
        next,
        minus,
        fit,
        plus,
        el('small', {}, '可查看至 ' + date(m.image.expires))
      )
    )
    d.showModal()
    resize(1)
    try {
      const r = await api(photoPath(s.ticket) + '/' + m.cursor)
      if (!live(s) || !d.open || epoch !== v) return
      img.src = fullPhoto(r, owner, s.ticket, m)
      img.onclick = () => resize(zoom === 1 ? 2 : 1)
      canvas.replaceChildren(img)
    } catch (e) {
      if (live(s) && d.open && epoch === v) canvas.replaceChildren(el('p', { class: 'bad' }, e.message))
    }
  }
  return { sync, reset, bubble }
}
