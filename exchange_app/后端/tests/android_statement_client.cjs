const {openApp,until,sleep}=require('./android_app_client.cjs')
const assert=require('node:assert/strict'), fs=require('node:fs'), path=require('node:path')
const crypto=require('node:crypto'), cp=require('node:child_process')
const cfg=JSON.parse(fs.readFileSync(0,'utf8'))
const adb=(...args)=>cp.execFileSync('adb',['-s',cfg.serial,...args],{maxBuffer:16<<20})
function saveControl(){
  let xml
  try{xml=adb('exec-out','uiautomator','dump','/dev/tty').toString()}catch{return null}
  for(const node of xml.match(/<node [^>]+>/g)||[]){
    const attrs=Object.fromEntries([...node.matchAll(/([\w-]+)="([^"]*)"/g)].map(m=>[m[1],m[2]]))
    if(!attrs.package?.includes('documentsui') || attrs.enabled!=='true' ||
        !(attrs['resource-id']==='android:id/button1'||/^(保存|Save)$/i.test(attrs.text)))continue
    const coords=(attrs.bounds.match(/\d+/g)||[]).map(Number)
    if(coords.length===4)return [Math.floor((coords[0]+coords[2])/2),Math.floor((coords[1]+coords[3])/2)]
  }
  return null
}
async function dismissPicker(){
  // Back first hides the filename keyboard or moves up a directory on some DocumentsUI versions.
  for(let i=0;i<6;i++){
    const top=adb('shell','dumpsys','activity','activities').toString().split('\n').find(s=>s.includes('topResumedActivity'))
    if(!top?.includes('documentsui'))return
    adb('shell','input','keyevent','4')
    await sleep(480)
  }
  throw Error('系统文件选择器未关闭')
}
async function main(){
  const app=await openApp(cfg), {wait,tap,input,shot}=app
  let page,stage='邮箱与受信设备登录'
  async function select(selector){page=await app.select(selector)}
  try{
    await app.login();page=app.page
    await tap('.page .list-row','邮箱与登录设备','.text-btn')
    await select('.open-mail-code')
    const markers=['Aa7_','Bb8_'].map(p=>p+crypto.randomBytes(2).toString('hex'))
    for(const [index,marker] of markers.entries()){
      const action=index?'更换邮件防钓鱼码':'启用邮件防钓鱼码'
      stage=action+' · 打开表单'
      await tap('.open-mail-code')
      await wait(()=>document.querySelector('.mail-code-value input'))
      if(!index)shot('2206123SC-邮件防钓鱼码设置')
      stage=action+' · 发送验证邮件'
      await input('.mail-code-value input',marker)
      const old=new Set(fs.readdirSync(cfg.mailbox))
      await tap('.mail-code-send','发送验证码')
      const emailCode=await until(()=>{
        for(const n of fs.readdirSync(cfg.mailbox)){
          if(old.has(n)||!n.endsWith('.eml'))continue
          const text=fs.readFileSync(path.join(cfg.mailbox,n),'utf8')
          if(!text.includes('Subject: Email anti-phishing code verification') || !text.includes('To: '+cfg.credentials.email))continue
          const first=text.split(/\r?\n\r?\n/)[1].split(/\r?\n/)[0]
          if(index)assert.equal(first,'交易所 Pro · 邮件防钓鱼码 '+markers[0])
          else assert.ok(!first.includes('交易所 Pro · 邮件防钓鱼码'))
          assert.ok(!text.includes(marker))
          return text.match(/验证码 (\d{8})/)[1]
        }
      })
      stage=action+' · 确认邮箱凭证'
      await input('.mail-code-otp input',emailCode)
      await tap('.mail-code-confirm')
      stage=action+' · 核对已生效回执'
      await wait(()=>document.querySelector('.open-mail-code')?.innerText.includes('管理邮件防钓鱼码'))
    }
    await wait(()=>document.querySelector('.page')?.innerText.includes('更换邮件防钓鱼码'))
    shot('2206123SC-邮件防钓鱼码已更换')
    stage='从账户安全返回订单与流水'
    await tap('.secondary-bar [aria-label="返回"]')
    await select('.page .list-row')
    await tap('.page .list-row','订单与流水','.text-btn')
    await select('.history-tools')
    for(const [tab,kind] of [['资金流水','ledger'],['成交记录','trades']]){
      stage=tab+'申请'
      await tap('.history-tabs .tab',tab);await tap('.statement-open')
      await wait(()=>document.querySelector('.export-form')?.innerText.includes('本月已申请'))
      if(kind==='ledger')shot('2206123SC-账单导出申请')
      if(kind==='ledger')await tap('.export-mail')
      await tap('.generate-statement','生成账单')
      const title = kind === 'ledger' ? '资产流水' : '成交明细'
      const card = (await wait(label => [...document.querySelectorAll('.export-record')].find(
        e => e.querySelector('.strong')?.innerText === label && e.querySelector('.save-statement')
      ), title)).asElement()
      const {row,id} = await card.evaluate(e => ({row:e.innerText,id:e.dataset.reportId}))
      await card.dispose()
      assert.match(id,/^[a-f0-9-]{36}$/)
      const saveButton = '.export-record[data-report-id="' + id + '"] .save-statement'
      if(kind==='ledger')await until(()=>{
        for(const n of fs.readdirSync(cfg.mailbox).filter(n=>n.endsWith('.eml'))){
          const text=fs.readFileSync(path.join(cfg.mailbox,n),'utf8')
          if(text.includes('Subject: Account statement ready') && text.includes(id)){
            assert.equal(text.split(/\r?\n\r?\n/)[1].split(/\r?\n/)[0],'交易所 Pro · 邮件防钓鱼码 '+markers[1])
            return true
          }
        }
      })
      const dates=row.match(/\d{4}-\d\d-\d\d/g)
      const filename=['exchange',kind,dates[0],dates[1],id].join('-')+'.csv'
      const devicefile='/sdcard/Download/'+filename
      assert.notEqual(cp.spawnSync('adb',['-s',cfg.serial,'shell','test','-f',devicefile]).status,0)
      if(kind==='ledger'){
        stage='取消系统文件保存'
        await tap(saveButton);await until(saveControl)
        await dismissPicker()
        await wait(()=>document.querySelector('.export-feedback')?.innerText.includes('已取消保存'))
      }
      stage='保存'+tab
      await tap(saveButton)
      const point=await until(saveControl)
      adb('shell','input','tap',...point.map(String))
      await wait(()=>document.querySelector('.export-feedback')?.innerText.includes('已保存到所选位置'))
      if(kind==='trades')shot('2206123SC-账单导出记录')
      adb('pull',devicefile,path.join(cfg.scratch,filename))
      console.log('2206123SC saved',kind,'using the Android system document picker')
      await tap('.sheet .icon-btn[aria-label=关闭]')
    }
  }catch(e){
    console.error(stage,e.message)
    if(page)console.error(await page.evaluate(()=>({
      error:document.querySelector('.mail-code-panel [role=alert],.export-feedback')?.innerText,
      title:document.querySelector('.mail-code-panel .h2,.sheet-head,.page-head .h1')?.innerText,
      management:document.querySelector('.open-mail-code')?.innerText,
      visible:document.visibilityState,
      send:document.querySelector('.mail-code-send')?.innerText,
      confirm:document.querySelector('.mail-code-confirm')?.innerText
    })).catch(()=>({})))
    throw e
  }finally{
    if(stage==='取消系统文件保存'||stage.startsWith('保存'))await dismissPicker().catch(()=>{})
    await app.close()
  }
}
main().catch(e=>{console.error(e.message);process.exitCode=1})
