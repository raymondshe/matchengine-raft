// The value compiled into an App release must be a usable HTTPS API base.
export function releaseApi(value) {
  if (typeof value !== 'string' || !value)
    throw Error('App 发行构建需要设置 VITE_PLATFORM_API，例如 https://你的域名/api')
  let url
  try {
    url = new URL(value)
  } catch {
    /* Report the configuration name without exposing its value. */
  }
  if (
    !url ||
    url.protocol !== 'https:' ||
    !/^https:\/\//i.test(value) ||
    /[\s\\?#]/u.test(value) ||
    url.username ||
    url.password ||
    !url.hostname
  )
    throw Error('VITE_PLATFORM_API 须为完整 HTTPS 地址，不能包含账号、查询参数或片段')
  return url.href.replace(/\/+$/, '')
}
// uni:h5-api can detect its own development runtime and request the optional
// facial-recognition SDK. This project does not use that API.
const cloudAuthSdk = 'https://cn-shanghai-aliyun-cloudauth.oss-cn-shanghai.aliyuncs.com/web_sdk_js/jsvm_all.js'
export function withoutCloudAuthSdk(html) {
  return html.replace(/<script\b[^>]*?\ssrc\s*=\s*(["'])([^"']+)\1[^>]*>\s*<\/script>/gi,
    (tag, _quote, url) => url.split(/[?#]/, 1)[0] === cloudAuthSdk ? '' : tag)
}
