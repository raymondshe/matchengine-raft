const puppeteer=require(process.env.EXCHANGE_BROWSER_DRIVER || 'puppeteer-core')
const assert=require('node:assert/strict'), fs=require('node:fs'), path=require('node:path')
const crypto=require('node:crypto'), cp=require('node:child_process')
const sleep=ms=>new Promise(resolve=>setTimeout(resolve,ms))
async function until(fn,ms=28000){
  const end=Date.now()+ms
  while(Date.now()<end){const value=await fn();if(value)return value;await sleep(160)}
  throw Error('等待真机界面超时')
}
async function openApp(cfg){
  const adb=(...args)=>cp.execFileSync('adb',['-s',cfg.serial,...args],{maxBuffer:16<<20})
  const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:'+cfg.port,defaultViewport:null})
  let page
  async function select(selector){
    page=await until(async()=>{
      for(const p of (await browser.pages()).reverse()){
        if(await p.evaluate(s=>document.visibilityState==='visible'&&[...document.querySelectorAll(s)].some(e=>e.getBoundingClientRect().width),selector).catch(()=>false))return p
      }
    })
    return page
  }
  const wait=(fn,...args)=>page.waitForFunction(fn,{timeout:24000,polling:120},...args)
  async function tap(selector,term='',child=''){
    const h=(await wait((s,t,c)=>{
      const row=[...document.querySelectorAll(s)].find(e=>e.getBoundingClientRect().width && (!t||e.innerText.includes(t)))
      return c ? row?.querySelector(c) : row
    },selector,term,child)).asElement()
    await h.evaluate(e=>e.scrollIntoView({block:'center'}));await sleep(140)
    const [x,y]=await h.evaluate(e=>{const r=e.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]})
    await page.touchscreen.tap(x,y);await h.dispose();await sleep(190)
  }
  async function input(selector,value){
    const h=await page.waitForSelector(selector,{visible:true})
    await h.evaluate(e=>{e.focus();e.select()})
    await page.keyboard.press('Backspace');await page.keyboard.type(value,{delay:5});await h.evaluate(e=>e.blur())
    assert.equal(await h.evaluate(e=>e.value),value)
  }
  function shot(name){if(cfg.screens)fs.writeFileSync(path.join(cfg.screens,name+'.png'),adb('exec-out','screencap','-p'))}
  async function login(){
    await select('.shortcuts');await tap('.section-head .text-btn','全部服务')
    await select('.service-grid');await tap('.service-grid :is(uni-button,button)','账户中心')
    await select('.auth-panel,.page .list-row')
    if(await page.$('.auth-panel')){
      await input('.auth-panel .field input',cfg.credentials.email)
      await input('.auth-panel input[type=password]',cfg.credentials.password)
      await tap('.auth-panel .primary','登录')
      await wait(()=>document.querySelector('.auth-panel .email-code')||document.querySelector('.page .list-row'))
      if(await page.$('.email-code')){
        const old=new Set(fs.readdirSync(cfg.mailbox))
        await tap('.auth-panel .email-code')
        const code=await until(()=>{for(const n of fs.readdirSync(cfg.mailbox)){
          if(!old.has(n)&&n.endsWith('.eml')){const body=fs.readFileSync(path.join(cfg.mailbox,n),'utf8')
            if(body.includes(cfg.credentials.email)){const m=body.match(/验证码 (\d{8})/);if(m)return m[1]}}
        }})
        await input('.auth-panel .code-field input',code);await tap('.auth-panel .primary')
      }
    }
    await select('.page .list-row')
  }
  async function close(){
    if(page)await page.evaluate(({base,hash})=>{
      const store=plus.android.invoke('java.security.KeyStore','getInstance','AndroidKeyStore')
      plus.android.invoke(store,'load',null)
      for(const use of ['sign','session'])plus.android.invoke(store,'deleteEntry','exchange.pro.'+use+'.v1.'+hash)
      for(const slot of ['exchange.platform.session.keystore.v1.','exchange.platform.session.v2.','exchange.device.v1.'])
        for(const suffix of ['','__TYPE'])plus.storage.removeItem(slot+base+suffix)
    },{base:cfg.base+'/api',hash:crypto.createHash('sha256').update(cfg.base+'/api').digest('hex')}).catch(()=>{})
    await browser.disconnect()
  }
  return {select,wait,tap,input,shot,login,close,adb,get page(){return page}}
}
module.exports={openApp,until,sleep}
