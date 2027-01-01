import test from 'node:test'
import assert from 'node:assert/strict'
import { protectionDeadlineText, validProtectionReceipt } from '../utils/accountProtection.js'

test('账户保护期限显示第一个可办理的整秒，包括北京午夜', () => {
  const midnight = Date.UTC(2026, 10, 21, 16)
  assert.equal(protectionDeadlineText(midnight - 1), '2026-11-22 00:00:00')
  assert.equal(protectionDeadlineText(midnight), '2026-11-22 00:00:00')
  assert.equal(protectionDeadlineText(midnight + 1), '2026-11-22 00:00:01')
})

const impact={orders:2,spotPlans:1,positionPlans:1,closeBatches:0,ads:3,escrows:1,positions:1,
  withdrawalsReturned:1,withdrawalsInFlight:1,returned:[{asset:'USDT',amount:'12.845678'}]}
const stop={id:'11',owner:'user',action:'disable',disabledMs:100,restoreAfterMs:7200100,impact}
test('只接受当前保护操作与完整非负资金摘要',()=>{
  assert.ok(validProtectionReceipt(stop,'disable'))
  assert.equal(validProtectionReceipt(stop,'restore'),false)
  assert.equal(validProtectionReceipt({...stop,impact:{...impact,orders:-1}},'disable'),false)
  assert.equal(validProtectionReceipt({...stop,impact:{...impact,returned:[{asset:'USDT',amount:'-1'}]}},'disable'),false)
})
test('恢复回执的解锁时间和资金保护截止不能早于停用或恢复',()=>{
  const result={...stop,action:'restore',restoredMs:7200101,outboundAfterMs:180000101}
  assert.ok(validProtectionReceipt(result,'restore'))
  assert.equal(validProtectionReceipt({...result,restoredMs:7199999},'restore'),false)
  assert.equal(validProtectionReceipt({...result,outboundAfterMs:result.restoredMs},'restore'),false)
})
