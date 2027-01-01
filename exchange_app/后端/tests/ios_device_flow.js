// Copied into a disposable uni-app project by run_ios_devices.py.
import sha256 from 'js-sha256'
import { createI18n, VERSION } from 'vue-i18n'
import * as native from '@/uni_modules/exchange-apple-device'
import {photoPath,thumbnail,fullPhoto} from '../shared/security/support-photos.js'
import { beginMailCode, finishMailCode } from '../shared/security/mail-code.js'
import {
  command, livePage, platformApiOrigin, profile, request, resumeStoredSession,
  scanPaymentCode, signIn, signOut, token, uploadChatPhoto
} from './services/platform.js'

const control = '__TEST_ORIGIN__'
function host(path, data = {}) {
  return new Promise((resolve, reject) => uni.request({
    url: control + path, method: 'POST', data, timeout: 90000,
    success: r => r.statusCode === 200 ? resolve(r.data) : reject(Error(path + ' ' + r.statusCode)),
    fail: e => reject(Error(e.errMsg))
  }))
}
function expect(ok, message) { if (!ok) throw Error(message) }
async function bind(account) {
  let challenge
  for (;;) {
    try {
      challenge = await request('/auth/challenge', 'POST', { ...account, purpose: 'device', deviceLabel: 'iOS 联调' })
      break
    } catch (e) {
      if (!e.authRetry || e.authRetry.wait > 90000) throw e
      await new Promise(resolve => setTimeout(resolve, e.authRetry.wait + 100))
    }
  }
  const proof = await host('/mail', { challenge: challenge.challenge })
  await signIn('login', { ...account, ...proof })
}
import {addIceberg,validIceberg} from './utils/iceberg.js'
import {matchesTradingAck} from './utils/tradingRequests.js'
async function tradeIceberg(stage){
  await command({kind:'transfer',asset:'USDT',from:'funding',to:'spot',quantity:'9'})
  const body=addIceberg({kind:'order',symbol:'ETH',venue:'spot',wallet:'spot',side:'buy',quantity:'0.0056',price:'2000',type:'limit',intent:'open',timeInForce:'GTC'},'0.0028',10)
  const ack=await command(body,'ice-'+stage.uid)
  expect(matchesTradingAck(body,ack,stage.uid)&&ack.filled==='0.003'&&ack.iceberg.visibleQty==='0.0026','原生冰山成交回执不符')
  const path='/orders/receipt?order='+ack.id
  const report=await request(path)
  expect(validIceberg(report.detail)&&report.detail.iceberg.refills.length===1&&report.items.length===2,'冰山分段记录不符')
  await command({kind:'cancel_order',id:ack.id})
  const done=(await request(path)).detail
  expect(done.state==='cancelled'&&validIceberg(done)&&done.reserve==='0','撤单后的冻结或盘口有误')
  await host('/iceberg',{order:ack.id})
}
async function transferAndScan(stage) {
  const trade = { kind: 'transfer', asset: 'USDT', from: 'funding', to: 'spot', quantity: '2.5' }
  const original = await command(trade, stage.nonce), replay = await command(trade, stage.nonce)
  expect(original.id?.length === 36 && replay.id === original.id, '划转重试的回执有误')
  await host('/ledger', { journal: original.id })
  await tradeIceberg(stage)
  const file = await new Promise((resolve, reject) => uni.downloadFile({
    url: control + '/qr.png', success: resolve, fail: reject
  }))
  const image = await scanPaymentCode('wechat', file.tempFilePath)
  expect(image.qr === 'wxp://AppleDeviceQA', '签名原图未能识别')
  const room=await command({kind:'ticket',receipt:{type:'transfer',id:original.id},body:'模拟器核对划转回执'})
  const path=photoPath(room.id), op='photo-'+stage.uid
  const sent=await uploadChatPhoto(path,file.tempFilePath,op)
  const ack=await request(path+'/resolve','POST',{},op)
  expect(ack.id===sent.id && ack.owner===stage.uid && ack.status==='posted','原生客服图片回执错误')
  const messages=await request('/tickets/'+room.id+'/messages')
  const last=messages.messages[messages.messages.length-1]
  expect(last.cursor===sent.id && thumbnail(last),'原生客服图片缩略图错误')
  const jpg=await request(path+'/'+sent.id)
  expect(fullPhoto(jpg,stage.uid,room.id,last).startsWith('data:image/jpeg;base64,'),'原生客服图片内容错误')
  await host('/photo',{ticket:room.id,id:sent.id})
  let hash=''
  await new Promise((resolve,reject)=>{
    const watchdog=setTimeout(()=>reject(Error('模拟器遮挡图片未完成')),42000)
    uni.$once('qa-photo-ready',id=>{ if(id===room.id)uni.$emit('qa-photo-file',file.tempFilePath) })
    uni.$once('qa-mask-hash',data=>{hash=sha256(data)})
    uni.$once('qa-photo-result',r=>{
      clearTimeout(watchdog)
      if(r.error)reject(Error(r.error))
      else resolve()
    })
    uni.navigateTo({url:'/pages/support/index?id='+room.id,fail:reject})
  })
  expect(hash.length===64,'遮挡文件未生成')
  await host('/masked',{ticket:room.id,hash})
}

export async function run() {
  let phase = 'boot'
  try {
    const stage = await host('/stage')
    phase = stage.phase
    const locale = createI18n({ legacy: false, locale: 'zh-CN', messages: { 'zh-CN': { transfer: '划转 {amount} {asset}' } } })
    expect(VERSION === '__TEST_I18N_VERSION__' && locale.global.t('transfer', { amount: '0.1', asset: 'ETH' }) === '划转 0.1 ETH', '原生包的国际化运行时不匹配')
    locale.dispose()
    await resumeStoredSession()
    const legacy = 'exchange.platform.session.v2.' + platformApiOrigin
    const device = 'exchange.device.v1.' + platformApiOrigin
    const scope = sha256(platformApiOrigin)
    let publicKey
    if (phase === 'seed') {
      uni.setStorageSync(legacy, stage.oldSession)
      uni.setStorageSync(device, stage.oldInstallation)
    } else if (phase === 'upgrade' || phase === 'reinstall') {
      expect(!token.value && !uni.getStorageSync(legacy) && !uni.getStorageSync(device), '旧凭据仍可用')
      expect(native.readDeviceSession(scope) === '', '新安装恢复了上次安装的令牌')
      publicKey = native.publicDeviceKey(scope)
      expect(publicKey?.length === 124 && publicKey !== native.publicDeviceKey(sha256(scope)), '后端密钥隔离失败')
      expect((await signIn('login', stage.account)).step === 'verify_device', '新密钥未经邮箱绑定')
      await bind(stage.account)
      expect(profile.value?.user?.id === stage.uid && (await request('/auth/security')).deviceSignature, '签名会话归属错误')
      expect(native.readDeviceSession(scope) === token.value, '系统钥匙串未保存本次令牌')
      expect(uni.getStorageInfoSync().keys.every(k => !JSON.stringify(uni.getStorageSync(k))?.includes(token.value)),
        '普通存储出现会话令牌')
      if (phase === 'upgrade') {
        const operation='mail-code-'+stage.uid
        const terms={revision:0,newCode:'Ios_7Q'}
        const issued=await beginMailCode(request,stage.uid,terms,operation)
        const mail=await host('/mail',{challenge:issued.challenge})
        const receipt=await finishMailCode(request,stage.uid,terms,operation,issued,mail.code,'')
        expect(receipt.mailCode.enabled && receipt.mailCode.revision===1,'邮件防钓鱼码设置未生效')
        await host('/mail-code-applied',{operation})
        await transferAndScan(stage)
      } else {
        expect((await request('/auth/security')).mailCode.enabled,'重新安装后未识别账户邮件防钓鱼码')
      }
      livePage('security')
    } else if (phase === 'restore') {
      expect(token.value && (await request('/auth/session')).owner === stage.uid, '重启未恢复会话')
      publicKey = native.publicDeviceKey(scope)
      await host('/switch')
      let denied = false
      try { await request('/auth/session') } catch (e) { denied = e.status === 401 }
      expect(denied && !token.value && native.readDeviceSession(scope) === '', '换机后旧会话仍可用')
      expect((await signIn('login', stage.account)).step === 'verify_device', '重新绑定跳过邮箱验证')
      await bind(stage.account)
      await signOut()
      expect(!token.value && native.readDeviceSession(scope) === '', '退出未删除本机会话')
    } else if (phase === 'signed-out') {
      expect(!token.value && native.readDeviceSession(scope) === '', '已退出会话在重启后恢复')
      await signIn('login', stage.account)
      expect(!!token.value, '同一设备未能再次登录')
      publicKey = native.publicDeviceKey(scope)
    } else throw Error('未知测试阶段')
    await host('/result', { phase, publicKey, passed: true })
  } catch (e) {
    await host('/result', { phase, passed: false, error: String(e.message || e).slice(0, 320) })
  }
}
