import { defineConfig, loadEnv } from 'vite'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'
import { releaseApi, withoutCloudAuthSdk } from './scripts/platform-release.mjs'
import uniPlugin from '@dcloudio/vite-plugin-uni'
import debugServer from './config/debug-server.json'
import { watchRenderjs } from './scripts/watch-renderjs.mjs'
import { localTestAccounts } from './scripts/local-test-accounts.mjs'
import './scripts/prepare-chart-renderer.mjs'

const i18nRuntime = createRequire(import.meta.url).resolve('vue-i18n/dist/vue-i18n.mjs')
const uni = uniPlugin.default || uniPlugin
const target = 'http://' + debugServer.host + ':' + debugServer.port
const root = fileURLToPath(new URL('./', import.meta.url))
export default defineConfig(({ mode, command }) => {
  const app = ['app', 'app-plus'].includes(process.env.UNI_PLATFORM)
  const release = command === 'build' && process.env.NODE_ENV === 'production'
  const lanWeb = !app && mode === 'lan' && process.env.EXCHANGE_LAN_H5 === '1'
  const api = app && release ? releaseApi(loadEnv(mode, root, 'VITE_').VITE_PLATFORM_API) : ''
  return {
    define: {
      __EXCHANGE_RELEASE_API__: JSON.stringify(api),
      __EXCHANGE_REQUIRE_TLS__: JSON.stringify(release && !lanWeb),
      __EXCHANGE_LOCAL_TEST_ACCOUNTS__: JSON.stringify(localTestAccounts(mode))
    },
    plugins: [watchRenderjs(), uni(), {
      // App-Plus sets its own alias in the compiler's config hook.
      name: 'exchange-i18n-runtime',
      enforce: 'post',
      config() {
        return { resolve: { alias: [{ find: /^vue-i18n$/, replacement: i18nRuntime }] } }
      }
    }, {
      name: 'omit-unused-cloud-auth-sdk', enforce: 'post',
      transformIndexHtml: { order: 'post', handler: withoutCloudAuthSdk }
    }],
    // Development web requests use the same origin, including the LAN preview.
    server: {
      cors: false,
      // DCloud 5.07 prepends a 71-byte globalThis compatibility shim before
      // the document's meta policy. Only that exact inline script is permitted.
      headers: { 'Content-Security-Policy': "script-src 'self' 'sha256-F8u38iitOUi3oYP3Lb/Szow+WQ0EM14CKN9fnzcv070='; object-src 'none'; base-uri 'none'; form-action 'self'" },
      proxy: { '^/api/(?![^?]*\\.js(?:\\?|$))': { target, changeOrigin: true, ws: true } }
    }
  }
})
