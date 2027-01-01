import test from 'node:test'
import assert from 'node:assert/strict'
import {installationKey} from '../services/deviceIdentity.js'

function installFixture(t) {
  const stored=new Map(), requests=[]
  const crypto=Object.getOwnPropertyDescriptor(globalThis,'crypto')
  const uni=Object.getOwnPropertyDescriptor(globalThis,'uni')
  Object.defineProperty(globalThis,'crypto',{configurable:true,value:undefined})
  Object.defineProperty(globalThis,'uni',{configurable:true,value:{
    getStorageSync:k=>stored.get(k),
    setStorageSync:(k,v)=>stored.set(k,v),
    request:args=>requests.push(args)
  }})
  t.after(()=>{
    if(crypto)Object.defineProperty(globalThis,'crypto',crypto);else delete globalThis.crypto
    if(uni)Object.defineProperty(globalThis,'uni',uni);else delete globalThis.uni
  })
  return {stored,requests}
}
const live='https://platform.test/api'
const sandbox='https://sandbox.test/api'
const keyA='af'.repeat(32),keyB='31'.repeat(32)
const success=(call,key)=>call.success({statusCode:200,data:{key}})

test('each backend receives its own installation key even when both requests overlap',async t=>{
  const {requests,stored}=installFixture(t)
  const first=installationKey(live),copy=installationKey(live),second=installationKey(sandbox)
  assert.deepEqual(requests.map(r=>r.url),[live+'/auth/device-key',sandbox+'/auth/device-key'])
  success(requests[1],keyB)
  assert.equal(await second,keyB)
  assert.equal(stored.size,1)
  success(requests[0],keyA)
  assert.deepEqual(await Promise.all([first,copy]),[keyA,keyA])
  assert.equal(await installationKey(live),keyA)
  assert.equal(await installationKey(sandbox),keyB)
  assert.equal(requests.length,2)
})
test('a failed or malformed device key can be retried without disturbing a different backend',async t=>{
  const {requests,stored}=installFixture(t)
  stored.set('exchange.device.v1.'+live,[keyA])
  const failed=installationKey(live),other=installationKey(sandbox)
  success(requests[0],[keyA])
  await assert.rejects(failed,/设备凭据/)
  const retry=installationKey(live)
  assert.equal(requests.length,3)
  success(requests[1],keyB)
  stored.set('exchange.device.v1.'+live,keyA)
  success(requests[2],'09'.repeat(32))
  assert.equal(await retry,keyA)
  assert.equal(await other,keyB)
})
