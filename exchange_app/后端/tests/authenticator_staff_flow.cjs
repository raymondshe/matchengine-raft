const assert=require('node:assert/strict')
const crypto=require('node:crypto')

// Independent verifier used only with a disposable staff account.
function otp(secret, offset=0) {
  let value=0, bits=0
  const decoded=[]
  for(const c of secret) {
    value=(value<<5)|'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'.indexOf(c)
    bits+=5
    if(bits>=8){bits-=8;decoded.push((value>>>bits)&255)}
  }
  const counter=Buffer.alloc(8)
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now()/30000)+offset))
  const tag=crypto.createHmac('sha1',Buffer.from(decoded)).update(counter).digest()
  return String((tag.readUInt32BE(tag[19]&15)&0x7fffffff)%1000000).padStart(6,'0')
}

async function enroll(page,admin,mailbox,{field,click,codeFor}) {
  const modal='dialog[aria-label="验证器"]'
  await click(page,'.topbar button','验证器')
  await field(page,modal+' input[type=password]',admin.password)
  const send=()=>click(page,modal+' button','发送验证码')
  await field(page,modal+' input[maxlength="8"]',await codeFor(page,send,mailbox))
  await click(page,modal+' button','获取设置密钥')
  await page.waitForSelector(modal+' .authenticator-qr',{visible:true})
  const secret=await page.$eval(modal+' code',node=>node.textContent)
  assert.ok(/^[A-Z2-7]{32}$/.test(secret))
  await page.click(modal+' input[type=checkbox]')
  // Exercise the previous valid window, leaving time for the browser and server
  // to finish the request before this code becomes two windows old.
  const timeLeft=30000-Date.now()%30000
  if(timeLeft<12000)await new Promise(resolve=>setTimeout(resolve,timeLeft+150))
  await field(page,modal+' input[maxlength="6"]',otp(secret,-1))
  const accepted=page.waitForResponse(r=>new URL(r.url()).pathname==='/api/auth/authenticator/enable' && r.request().method()==='POST' && r.status()!==428)
  await click(page,modal+' button','确认绑定')
  assert.equal((await accepted).status(),200,'staff authenticator enrollment')
  await page.waitForSelector(modal,{hidden:true})
  return (offset=0) => otp(secret,offset)
}

module.exports=async function verify(page,admin,mailbox,{field,click,codeFor}) {
  const modal='dialog[aria-label="验证器"]'
  const code=await enroll(page,admin,mailbox,{field,click,codeFor})
  const send=()=>click(page,modal+' button','发送验证码')
  await click(page,'.topbar button','退出')
  await field(page,'form input[name=email]',admin.email)
  await field(page,'form input[name=password]',admin.password)
  await click(page,'form button[type=submit]','进入工作台')
  await field(page,'form input[name=authenticatorCode]',code())
  await click(page,'form button[type=submit]','进入工作台')
  await page.waitForSelector('.staff-user')
  await click(page,'.topbar button','验证器')
  await field(page,modal+' input[type=password]',admin.password)
  await field(page,modal+' input[maxlength="8"]',await codeFor(page,send,mailbox))
  await field(page,modal+' input[maxlength="6"]',code(1))
  await click(page,modal+' button','验证并解除绑定')
  await page.waitForSelector('form input[name=email]')
  assert.equal(await page.$(modal+' code'),null)
  console.log('Staff verified authenticator setup, independent OTP login and two-factor removal in the secure browser.')
}
module.exports.enroll=enroll
