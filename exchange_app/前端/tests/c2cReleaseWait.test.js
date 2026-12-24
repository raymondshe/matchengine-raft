import test from 'node:test'
import assert from 'node:assert/strict'
import { validReleaseWait, releaseDuration, releaseRemindTerms, matchesReleaseReminder } from '../utils/c2cReleaseWait.js'
import { operationTerms } from '../services/c2cOperations.js'

const notice = { seq:'90', period:'7', atMs:100, event:'paid' }
const wait = { period:'7', previousReminder:'0', startedMs:100, serverTime:350000, nextAtMs:300100,
  active:true, migrated:false, resumed:false, items:[notice], next:null }

test('buyer and seller timeline enforce private delivery fields and the recorded time window', () => {
  assert.ok(validReleaseWait(wait,'buyer','paid'))
  const delivery = {state:'sent', attempts:1, atMs:115, transport:'local-mailbox'}
  const seller = {...wait, items:[{...notice,delivery}]}
  assert.ok(validReleaseWait(seller,'seller','paid'))
  assert.equal(validReleaseWait(seller,'buyer','paid'),false)
  for (const patch of [{state:'sent',attempts:0},{transport:'invalid'},{atMs:NaN},{state:'sending'}]) {
    assert.equal(validReleaseWait({...seller,items:[{...notice,delivery:{...delivery,...patch}}]},'seller','paid'),false)
  }
  assert.equal(validReleaseWait({...wait, nextAtMs:0},'buyer','paid'),false)
  assert.equal(validReleaseWait(wait,'seller','paid'),false)
  assert.equal(validReleaseWait(wait,'buyer','filled'),false)
})

test('legacy null start, descending string cursors and terminal rounds survive paging', () => {
  assert.ok(validReleaseWait({...wait,migrated:true,startedMs:null,nextAtMs:0,items:[]},'buyer','paid'))
  const old={...notice, seq:'9'}
  const w={...wait,active:false,items:[notice,old],next:'9'}
  assert.ok(validReleaseWait(w,'buyer','filled'))
  for(const patch of [{items:[old,notice]},{items:[old,old]},{next:'8'},{period:'9223372036854775808'},
                       {items:[{...old,event:'toString'}]},{startedMs:null}]) {
    assert.equal(validReleaseWait({...w,...patch},'buyer','filled'),false)
  }
  assert.deepEqual([0,1999,61000,3601000,90000000,null].map(releaseDuration),
    ['不足 1 秒','1 秒','1 分 1 秒','1 小时 0 分','1 天 1 小时','时间待核对'])
})

test('reminder recovery binds the command to this user, order, paid round and previous acknowledgment', () => {
  const body={kind:'c2c_release_remind',id:'order',period:'7',previousReminder:'0'}
  const entry=operationTerms(body)
  assert.equal(entry.action,'release_remind')
  assert.deepEqual(releaseRemindTerms(body),{period:'7',previousReminder:'0'})
  assert.throws(()=>operationTerms({...body,previousReminder:0}))
  assert.throws(()=>releaseRemindTerms({...body,period:'07'}))
  const ack={owner:'buyer',id:'order',period:'7',previousReminder:'0',reminder:'91',atMs:310000,nextAtMs:610000}
  assert.ok(matchesReleaseReminder(ack,entry,'buyer'))
  for (const change of [{owner:'seller'},{id:'other'},{period:'8'},{previousReminder:'91'},{reminder:'0'},{nextAtMs:310000}]) {
    assert.equal(matchesReleaseReminder({...ack,...change},entry,'buyer'),false)
  }
})
