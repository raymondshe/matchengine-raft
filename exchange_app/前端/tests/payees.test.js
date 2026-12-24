import test from 'node:test'
import assert from 'node:assert/strict'
import {
  methodId,
  reference,
  salePayment,
  validCard,
  payeeCommand,
  operationTerms,
  matchesOperation,
  qrImage
} from '../utils/payees.js'
import { adForm, adCommand } from '../utils/merchantAds.js'

test('bank normalization, private receipts and stale selection', () => {
  const id = methodId('sample-payment-operation')
  const cmd = payeeCommand('add', id, 0, 'bank', {
    account: '0123-4567 8990',
    bank: ' 测试银行 ',
    label: '私人备注'
  })
  assert.equal(cmd.fields.account, '012345678990')
  const terms = operationTerms(cmd)
  assert.deepEqual(terms, { id, action: 'add', revision: 0 })
  assert.equal(matchesOperation(terms, { id, revision: 1, paymentMethodAction: 'add' }), true)
  assert.equal(
    matchesOperation(terms, { id, revision: 0, paymentMethodAction: 'add', abandoned: true }),
    true
  )
  assert.equal(matchesOperation(terms, { id, revision: 2, paymentMethodAction: 'add' }), false)
  const card = { id, revision: 3, channel: 'bank', masked: '••••8990', label: '例', hasQr: false }
  assert.ok(validCard(card))
  assert.deepEqual(salePayment(card, 'old manual information'), { payee: reference(card) })
  assert.deepEqual(salePayment(null, ' 当次备注 '), { payment: '当次备注' })
  assert.throws(() => reference({ ...card, removed: true }))
  assert.throws(() => salePayment(null, ' '))
  assert.throws(() => payeeCommand('add', id, 0, 'wechat', {}))
  assert.throws(() => payeeCommand('add', id, 0, 'bank', { bank: 'x', account: 'abcdef' }))
  assert.throws(() => qrImage({ mime: 'image/jpeg', base64: 'abcd' }))
  assert.match(qrImage({ mime: 'image/png', base64: 'iVBORw0KGgo=' }), /^data:image\/png;base64,/)
})
test('merchant can mix methods, retain bound accounts on reprice and explicitly switch back to manual', () => {
  const r = { id: methodId('rail'), revision: 2 }
  const current = {
    id: 'ad',
    revision: 2,
    side: 'sell',
    quantity: '40',
    minimum: '1',
    maximum: '10',
    price: '7',
    paymentMinutes: 15,
    methods: ['bank', 'wechat'],
    payAccounts: { bank: 'manual' },
    payMethods: { wechat: r }
  }
  const form = adForm(current)
  form.price = '7.25'
  assert.equal(adCommand('edit', current, form, false).methods, undefined)
  form.payAccounts.bank = 'new bank'
  const updated = adCommand('edit', current, form, false)
  assert.deepEqual(updated.payAccounts, { bank: 'new bank' })
  assert.deepEqual(updated.payMethods, { wechat: r })
  form.payMethods.wechat = null
  form.payAccounts.wechat = 'once'
  assert.deepEqual(adCommand('edit', current, form, false).payAccounts, {
    bank: 'new bank',
    wechat: 'once'
  })
  assert.equal(adCommand('edit', current, form, false).payMethods, undefined)
})
