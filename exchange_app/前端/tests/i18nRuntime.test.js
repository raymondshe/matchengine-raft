import assert from 'node:assert/strict'
import { realpathSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath, pathToFileURL } from 'node:url'

test('App-Plus 的最终配置使用项目锁定的国际化组件并能渲染中文成交数量', async () => {
  const root = fileURLToPath(new URL('../', import.meta.url))
  const require = createRequire(import.meta.url)
  const env = { UNI_INPUT_DIR: root, UNI_PLATFORM: 'app', VITE_PLATFORM_API: 'https://exchange-qa.invalid/api' }
  const saved = Object.fromEntries(Object.keys(env).map(key => [key, process.env[key]]))
  Object.assign(process.env, env)
  try {
    const { resolveConfig } = await import('vite')
    const config = await resolveConfig({ configFile: join(root, 'vite.config.js'), logLevel: 'silent' }, 'build', 'production')
    const selected = config.resolve.alias.find(({ find }) => typeof find === 'string' ? find === 'vue-i18n' : find.test('vue-i18n'))
    const runtime = require.resolve('vue-i18n/dist/vue-i18n.mjs')
    assert.equal(realpathSync(selected.replacement), realpathSync(runtime))
    const { createI18n, VERSION } = await import(pathToFileURL(runtime).href)
    assert.equal(VERSION, require('vue-i18n/package.json').version)
    const i18n = createI18n({ legacy: false, locale: 'zh-CN', messages: { 'zh-CN': { fill: '成交 {amount} {asset}' } } })
    assert.equal(i18n.global.t('fill', { amount: '0.1', asset: 'ETH' }), '成交 0.1 ETH')
    i18n.dispose()
  } finally {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
  }
})
