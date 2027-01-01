import test from 'node:test'
import assert from 'node:assert/strict'
import { releaseApi, withoutCloudAuthSdk } from '../scripts/platform-release.mjs'
import { streamUrl } from '../services/chartStream.js'

test('release accepts explicit HTTPS API roots, and uses TLS for private sockets', () => {
  const root = releaseApi('https://exchange.test:8443/service/api/')
  assert.equal(root, 'https://exchange.test:8443/service/api')
  assert.equal(
    streamUrl(root, null, {}, '/account/stream'),
    'wss://exchange.test:8443/service/api/account/stream'
  )
  assert.equal(releaseApi('https://exchange.test'), 'https://exchange.test')
})
test('invalid release endpoints fail before packaging', () => {
  for (const url of [
    undefined,
    '',
    '/api',
    '//a.test/api',
    'http://10.0.0.8/api',
    'ftp://a.test/api',
    'https:example.test',
    ' https://a.test',
    'https://a.test/a b',
    'https://name:pw@a.test',
    'https://a.test/?',
    'https://a.test/#'
  ])
    assert.throws(() => releaseApi(url), /VITE_PLATFORM_API/)
})
test('the H5 compiler keeps local entry scripts and omits its unused face SDK', () => {
  const local = '<script type="module" src="/main.js"></script>'
  const sdk = 'https://cn-shanghai-aliyun-cloudauth.oss-cn-shanghai.aliyuncs.com/web_sdk_js/jsvm_all.js'
  assert.equal(withoutCloudAuthSdk(local + '<script src="' + sdk + '"></script>'), local)
  assert.equal(withoutCloudAuthSdk("<script defer src='" + sdk + "?v=1'></script>" + local), local)
  assert.equal(withoutCloudAuthSdk(local), local)
})
