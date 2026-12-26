<template><image class="spark" :src="src" mode="scaleToFill" aria-hidden="true" /></template>
<script setup>
import { computed } from 'vue'
import { svgUrl } from '../utils/format.js'
const props = defineProps({
  values: { type: Array, default: () => [] },
  color: { type: String, default: '#0e9f70' },
  large: Boolean
})
const src = computed(() => {
  const values = props.values.filter(Number.isFinite)
  const w = props.large ? 350 : 130,
    h = props.large ? 94 : 40,
    inset = 4
  const lo = Math.min(...values),
    hi = Math.max(...values)
  const segments = []
  let line
  props.values.forEach((n, i) => {
    if (!Number.isFinite(n)) { line = null; return }
    if (!line) { line = []; segments.push(line) }
    const x = (inset + i*(w-2*inset)/Math.max(1,props.values.length-1)).toFixed(1)
    const y = (hi>lo ? h-inset-(n-lo)/(hi-lo)*(h-2*inset) : h/2).toFixed(1)
    line.push([x,y])
  })
  const guides = props.large
    ? [0.25, 0.6, 0.95]
        .map((f) => '<path d="M0 ' + h * f + 'h' + w + '" stroke="#ebedf0" stroke-dasharray="3 5"/>')
        .join('')
    : ''
  const paths = segments.map(points=>{
    const [x,y]=points[0]
    if(points.length===1)return '<circle cx="'+x+'" cy="'+y+'" r="2" fill="'+props.color+'"/>'
    const d='M'+points.map(p=>p.join(',')).join(' L')
    const area=d+' L'+points[points.length-1][0]+' '+h+' L'+x+' '+h+' Z'
    return '<path d="'+area+'" fill="url(#g)"/><path d="'+d+'" fill="none" stroke="'+props.color+
      '" stroke-width="'+(props.large?2.4:1.7)+'" stroke-linecap="round" stroke-linejoin="round" vector-effect="non-scaling-stroke"/>'
  }).join('')
  const svg='<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 '+w+' '+h+
    '"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1" gradientUnits="objectBoundingBox"><stop offset="0" stop-color="'+
    props.color+'" stop-opacity=".18"/><stop offset="1" stop-color="'+props.color+'" stop-opacity=".01"/></linearGradient></defs>'+guides+paths+'</svg>'
  return svgUrl(svg)
})
</script>
<style scoped>
.spark {
  display: block;
  width: 100%;
  height: 100%;
}
</style>
