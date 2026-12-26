import { createSSRApp } from 'vue'
import { platformRoute } from './services/platform.js'
import { queryPath } from './utils/navigation.js'
import App from './App.vue'

export function createApp() {
  const app = createSSRApp(App)
  app.mixin({
    onShow() {
      const pages = getCurrentPages()
      const top = pages[pages.length - 1]
      if (!top) return
      const route = String(top.route || '').replace(/^pages\//, '')
      const next = platformRoute(route, top.options || top.$page?.options || {})
      if (next) uni.redirectTo({ url: queryPath(next.path, next.query) })
    }
  })
  return { app }
}
