import { onLoad, onShow, onHide, onUnload } from '@dcloudio/uni-app'
import { computed } from 'vue'
import { liveMode, platformRoute } from '../services/platform.js'
export const tabs = [
  { id: 'home', title: '首页', icon: 'home' },
  { id: 'markets', title: '行情', icon: 'market' },
  { id: 'trade', title: '交易', icon: 'trade' },
  { id: 'futures', title: '合约', icon: 'futures' },
  { id: 'assets', title: '资产', icon: 'wallet' }
]

export function queryPath(path, query = {}) {
  const params = Object.entries(query)
    .filter(([, v]) => v != null && v !== '')
    .map(([k, v]) => encodeURIComponent(k) + '=' + encodeURIComponent(v))
  return '/pages/' + path + (params.length ? '?' + params.join('&') : '')
}
export function usePageQuery(path, apply) {
  onLoad((options) => apply(options || {}))
  // #ifdef H5
  function syncHash() {
    const [current, query = ''] = location.hash.slice(1).split('?')
    if (current === '/pages/' + path) apply(Object.fromEntries(new URLSearchParams(query)))
  }
  const detach = () => window.removeEventListener('hashchange', syncHash)
  onShow(() => {
    syncHash()
    window.addEventListener('hashchange', syncHash)
  })
  onHide(detach)
  onUnload(detach)
  // #endif
}
export function go(path, query) {
  const resolved = platformRoute(path, query)
  const url = resolved ? queryPath(resolved.path, resolved.query) : queryPath(path, query)
  if (getCurrentPages().length >= 9) uni.redirectTo({ url })
  else uni.navigateTo({ url })
}
// Bookmarks and cold app links can enter a practice page without passing through go().
export function usePracticePage(path) {
  onLoad(options => {
    const current = platformRoute(path, options || {})
    if (current) uni.redirectTo({url:queryPath(current.path, current.query)})
  })
  return computed(() => !liveMode.value)
}
export function main(tab = 'home', options = {}) {
  uni.reLaunch({ url: queryPath('main/main', { tab, ...options }) })
}
export function back() {
  if (getCurrentPages().length > 1) uni.navigateBack()
  else main('home')
}
export const detail = (symbol, source) => go('market/detail', { symbol, source })
export const serviceList = [
  {
    id: 'deposit',
    title: '充币',
    subtitle: '添加模拟资金',
    icon: 'deposit',
    path: 'funds/index',
    query: { mode: 'deposit' }
  },
  {
    id: 'withdraw',
    title: '提币',
    subtitle: '模拟资产转出',
    icon: 'withdraw',
    path: 'funds/index',
    query: { mode: 'withdraw' }
  },
  {
    id: 'transfer',
    title: '划转',
    subtitle: '账户间划转',
    icon: 'swap',
    path: 'funds/index',
    query: { mode: 'transfer' }
  },
  { id: 'convert', title: '闪兑', subtitle: '按报价兑换币种', icon: 'convert', path: 'convert/index' },
  { id: 'earn', title: '赚币', subtitle: '模拟活期申购与赎回', icon: 'earn', path: 'earn/index' },
  { id: 'p2p', title: 'C2C 买币', subtitle: '模拟法币订单与放币', icon: 'people', path: 'p2p/index' },
  {
    id: 'margin',
    title: '逐仓杠杆',
    subtitle: '模拟借币、还款与买卖',
    icon: 'layers',
    path: 'margin/index'
  },
  { id: 'orders', title: '订单', subtitle: '现货与合约记录', icon: 'orders', path: 'orders/index' },
  {
    id: 'square',
    title: '广场',
    subtitle: '市场话题与本机交易笔记',
    icon: 'chat',
    path: 'square/index'
  },
  { id: 'academy', title: '交易学院', subtitle: '了解市场与订单', icon: 'book', path: 'academy/index' },
  { id: 'account', title: '账户中心', subtitle: '管理本机账户偏好', icon: 'user', path: 'account/index' }
]
export function openService(id) {
  const entry = serviceList.find((s) => s.id === id)
  if (entry) go(entry.path, entry.query)
}
