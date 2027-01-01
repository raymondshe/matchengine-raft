import { readFileSync } from 'node:fs'

// Only prepared customer fixtures are compiled into a development client.
const privateFile = new URL('../../后端/var/login-fixtures.local.json', import.meta.url)

export function localTestAccounts(mode) {
  const development = mode === 'development' && process.env.NODE_ENV !== 'production'
  const lanH5 = mode === 'lan' && process.env.UNI_PLATFORM === 'h5' && process.env.EXCHANGE_LAN_H5 === '1'
  if (!development && !lanH5) return null
  let records
  try {
    records = JSON.parse(readFileSync(privateFile, 'utf8'))
  } catch (e) {
    if (e.code === 'ENOENT') return null
    throw Error('本机测试账号配置无法读取')
  }
  const accounts = {}
  for (const [scope, record] of Object.entries(records)) {
    if (record?.ready !== true) continue
    if (!/^[a-f0-9]{64}$/.test(scope) || !/^app-test-[a-f0-9]{16}@example\.test$/.test(record.email) ||
        typeof record.password !== 'string' || record.password.length < 15 || record.password.length > 128)
      throw Error('本机测试账号配置格式不正确')
    accounts[scope] = { email: record.email, password: record.password }
  }
  return accounts
}
