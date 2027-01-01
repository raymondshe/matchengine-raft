import { computed, inject, onBeforeUnmount, provide, shallowRef } from 'vue'

import { onShow, onHide } from '@dcloudio/uni-app'

export const chartAppVisible = shallowRef(true)
const chartPageVisible = Symbol('chart-page-visible')
export function useChartVisibility() {
  const page = inject(chartPageVisible, null)
  return computed(() => chartAppVisible.value && (page?.value ?? true))
}

const chartBack = Symbol('chart-back')

export function provideChartBack(visible = shallowRef(true)) {
  const handler = shallowRef(null)
  provide(chartPageVisible, visible)
  onShow(() => {
    visible.value = true
  })
  onHide(() => {
    visible.value = false
  })
  provide(chartBack, handler)
  return (event) => event.from === 'backbutton' && !!handler.value?.()
}

export function registerChartBack(dismiss) {
  const handler = inject(chartBack, null)
  if (!handler) return
  handler.value = dismiss
  onBeforeUnmount(() => {
    if (handler.value === dismiss) handler.value = null
  })
}
