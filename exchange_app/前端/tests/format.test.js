import assert from 'node:assert/strict'
import test from 'node:test'
import { num, pct, qty, price } from '../utils/format.js'

test('App-Plus 金额格式在缺少 Intl 选项支持时保留分组和指定小数位', () => {
  assert.equal(num(21620.0448), '21,620.04')
  assert.equal(num(-314.4412722096403), '-314.44')
  assert.equal(qty(0.00000001), '0.00000001')
  assert.equal(qty(1.25), '1.25')
  assert.equal(pct(-1.4335474794097334), '-1.43%')
  assert.equal(pct(-0.00001), '0.00%')
})

test('行情和盘口显示真实变化的小数位，稳定币价格不会挤在同一价位', () => {
  assert.equal(price('1.00096000'), '1.00096')
  assert.equal(price(1.00094), '1.00094')
  assert.equal(price(58234.5), '58,234.50')
  assert.equal(price(0.00000345, 'BTC'), '0.00000345')
})
