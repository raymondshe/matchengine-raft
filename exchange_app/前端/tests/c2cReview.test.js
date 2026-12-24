import test from 'node:test'
import assert from 'node:assert/strict'
import {afterSaleIssues, endedOrder, reviewProgress, remainingReply, noticeStatus, escrowIssues, appealBody} from '../utils/c2cReview.js'
import {chooseEvidence} from '../services/c2cEvidence.js'

test('售后问题按原单状态和买卖角色提供',()=>{
  for(const state of ['expired','cancelled']){
    assert.ok(afterSaleIssues(state,true).includes('paid_after_cancel'))
    assert.ok(!afterSaleIssues(state,false).includes('paid_after_cancel'))
  }
  assert.deepEqual(afterSaleIssues('filled',false),['not_received','underpaid','chargeback','other'])
  assert.deepEqual(afterSaleIssues('filled',true),['overpaid','other'])
  assert.ok(endedOrder('refunded'));assert.equal(endedOrder('disputed'),false)
})
test('托管本金、售后赔付、和解和待复核分别显示',()=>{
  assert.match(reviewProgress({state:'open',phase:'escrow',restricted:true}),/安全复核/)
  assert.match(reviewProgress({state:'open',claim:{state:'pending'}}),/独立复核/)
  assert.match(reviewProgress({state:'open',agreement:{}}),/对方确认/)
  assert.match(reviewProgress({state:'closed',result:'bond_paid'}),/保证金/)
  assert.match(reviewProgress({state:'closed',result:'resolve_release'}),/托管款/)
})

test('申诉事由按付款状态和当事人提供，截止时间以服务端毫秒为准', () => {
  assert.equal(escrowIssues('paid', true)[0], 'release_delay')
  assert.equal(escrowIssues('paid', false)[0], 'payment_missing')
  assert.deepEqual(escrowIssues('pending', true), ['payment_details','order_dispute'])
  assert.deepEqual(escrowIssues('filled', false), [])
  assert.equal(remainingReply(600001, 1), '10 分 00 秒')
  assert.equal(remainingReply(600001, 600000), '0 分 01 秒')
  assert.equal(remainingReply(600001, 800000), '0 分 00 秒')
  assert.match(noticeStatus({state:'sent', transport:'smtp'}), /邮件服务已接收/)
  assert.match(noticeStatus({state:'sent', transport:'local-mailbox'}), /开发信箱/)
  assert.equal(noticeStatus({state:'queued', attempts:1}), '等待重试')
})
test('协商操作绑定订单、本轮案件和角色，并区分保证金复核', () => {
  const r = {seq:'23', order:'order', phase:'escrow', orderState:'disputed', state:'open', originState:'paid', openedBy:'buyer', appeal:{stage:'reply'}}
  assert.deepEqual(appealBody(r,'failed','seller'), {kind:'c2c_appeal_reply', id:'order', review:'23', response:'failed'})
  assert.deepEqual(appealBody(r,'withdraw','buyer'), {kind:'c2c_appeal_withdraw', id:'order', review:'23', restore:'paid'})
  for (const [row,act,user] of [[r,'agreed','buyer'],[r,'withdraw','seller'],[r,'failed',''],[{...r,restricted:true},'withdraw','buyer'],
      [{...r,state:'closed'},'withdraw','buyer'],[{...r,originState:'unknown'},'withdraw','buyer'],[{...r,claim:{state:'pending'}},'withdraw','buyer'],
      [{...r,appeal:{stage:'staff',response:'failed'}},'withdraw','buyer']]) {
    assert.throws(() => appealBody(row,act,user))
  }
  assert.match(reviewProgress({...r, appeal:{stage:'agreement'}}), /发起人/)
  assert.match(reviewProgress({...r, state:'closed', result:'appeal_withdrawn'}), /已撤回/)
})

test('相册凭证向上传器传递系统返回的路径，并处理取消和大小限制', async () => {
  const prior = globalThis.uni
  try {
    for (const path of ['blob:https://exchange.test/receipt', '_doc/uniapp_temp/gallery/receipt.png']) {
      globalThis.uni = { chooseImage(options) {
        assert.deepEqual(options.sourceType, ['album'])
        assert.equal(options.count, 1)
        options.success({ tempFilePaths: [path], tempFiles: [{ size: 1000 }] })
      } }
      assert.equal(await chooseEvidence(), path)
    }
    globalThis.uni = { chooseImage: o => o.fail({ errMsg: 'chooseImage:fail cancel' }) }
    assert.equal(await chooseEvidence(), null)
    globalThis.uni = { chooseImage: o => o.success({ tempFilePaths: [], tempFiles: [] }) }
    await assert.rejects(chooseEvidence(), /无法读取/)
    globalThis.uni = { chooseImage: o => o.success({ tempFilePaths: ['local'], tempFiles: [{ size: 4194305 }] }) }
    await assert.rejects(chooseEvidence(), /4 MB/)
  } finally {
    if (prior === undefined) delete globalThis.uni
    else globalThis.uni = prior
  }
})
