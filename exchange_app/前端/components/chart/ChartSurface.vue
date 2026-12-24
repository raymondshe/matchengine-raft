<template>
  <view
    :id="hostId"
    class="chart-canvas-host"
    :settings="surfaceSettings"
    :change:settings="painter.settingsChanged"
    :seed="seed"
    :change:seed="painter.seedChanged"
    :tail="tail"
    :change:tail="painter.tailChanged"
    :addition="addition"
    :change:addition="painter.pageArrived"
    :personal="personal"
    :change:personal="painter.accountsChanged"
    :tool="tool"
    :change:tool="painter.execute"
  />
</template>
<script>
let surfaceSerial = 0
export default {
  data() {
    return { hostId: 'kline-surface-' + ++surfaceSerial }
  },
  computed: {
    surfaceSettings() {
      return { ...this.settings, hostId: this.hostId }
    }
  },
  props: {
    settings: Object,
    seed: Object,
    tail: Object,
    addition: Object,
    tool: Object,
    personal: Object
  },
  emits: ['chart-event'],
  methods: {
    chartEvent(event) {
      this.$emit('chart-event', event)
    }
  }
}
</script>
<script module="painter" lang="renderjs">
import { ChartViewport } from './viewport.js'
// On App-Plus the renderjs instance is detached from the view. Resolve the chart's real DOM host by id.
const bridges = new WeakMap()
function apply(vm, method, value, owner) {
  if (!value) return
  let bridge = bridges.get(vm)
  if (!bridge) {
    bridge = { saved: {}, owner: null }
    bridges.set(vm, bridge)
  }
  if (owner) bridge.owner = owner
  if (bridge.viewport) {
    bridge.viewport[method](value)
    return
  }
  bridge.saved[method] = value
  if (method === 'configure') bridge.hostId = value.hostId
  function attach() {
    bridge.raf = null
    if (bridges.get(vm) !== bridge) return
    const el = bridge.hostId && document.getElementById(bridge.hostId)
    if (!el) {
      if (bridge.hostId) bridge.raf = requestAnimationFrame(attach)
      return
    }
    bridge.viewport = new ChartViewport(el, (e) =>
      (bridge.owner || vm.$ownerInstance).callMethod('chartEvent', e)
    )
    for (const action of ['configure', 'replace', 'update', 'addPage', 'setAccount', 'command']) {
      if (bridge.saved[action]) bridge.viewport[action](bridge.saved[action])
    }
    bridge.saved = {}
  }
  if (!bridge.raf && bridge.hostId) attach()
}
export default {
  beforeUnmount() {
    const bridge = bridges.get(this)
    if (bridge) {
      cancelAnimationFrame(bridge.raf)
      bridge.viewport?.destroy()
      bridges.delete(this)
    }
  },
  methods: {
    settingsChanged(v, old, owner) {
      apply(this, 'configure', v, owner)
    },
    seedChanged(v, old, owner) {
      apply(this, 'replace', v, owner)
    },
    tailChanged(v, old, owner) {
      apply(this, 'update', v, owner)
    },
    pageArrived(v, old, owner) {
      apply(this, 'addPage', v, owner)
    },
    accountsChanged(v, old, owner) {
      apply(this, 'setAccount', v, owner)
    },
    execute(v, old, owner) {
      apply(this, 'command', v, owner)
    }
  }
}
</script>
<style scoped>
.chart-canvas-host {
  display: block;
  position: relative;
  z-index: 0;
  width: 100%;
  height: 100%;
  min-width: 0;
  overflow: hidden;
  user-select: none;
  -webkit-user-select: none;
}
</style>
