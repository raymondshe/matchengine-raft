<template>
  <view :id="hostId" class="depth-canvas" :packet="packet" :change:packet="painter.update" />
</template>
<script>
let serial = 0
export default {
  props: { plot: Object, selection: Object },
  emits: ['pick'],
  data() {
    return { hostId: 'depth-surface-' + ++serial }
  },
  computed: {
    packet() {
      return { host: this.hostId, plot: this.plot, selection: this.selection }
    }
  },
  methods: {
    pick(value) {
      this.$emit('pick', value)
    }
  }
}
</script>
<script module="painter" lang="renderjs">
const bindings=new WeakMap()
const colors={bids:['#00866d','rgba(0,134,109,.14)'],asks:['#c13e5e','rgba(193,62,94,.12)']}
function paint(b){
  const cv=b.canvas
  if(!cv || !b.data.plot)return
  const rect=cv.getBoundingClientRect(), w=rect.width,h=rect.height,scale=Math.min(window.devicePixelRatio||1,3)
  if(!w||!h)return
  const pixelWidth=Math.round(w*scale),pixelHeight=Math.round(h*scale)
  if(cv.width!==pixelWidth)cv.width=pixelWidth
  if(cv.height!==pixelHeight)cv.height=pixelHeight
  const c=cv.getContext('2d');c.setTransform(scale,0,0,scale,0,0);c.clearRect(0,0,w,h)
  c.lineWidth=1;c.strokeStyle='#e4e9ed';c.setLineDash([3,4]);c.beginPath()
  for(const f of [.25,.5,.75]){c.moveTo(0,h*f);c.lineTo(w,h*f);c.moveTo(w*f,0);c.lineTo(w*f,h)}
  c.stroke();c.setLineDash([])
  let selection
  for(const side of ['bids','asks']){
    const path=b.data.plot[side]
    if(!path.length)continue
    const [line,fill]=colors[side]
    const xy=p=>[.8+Math.max(0,Math.min(1,p.x))*(w-1.6),h-1.5-p.y*(h-5)]
    function trace(){
      const [start]=xy(path[0])
      c.beginPath();c.moveTo(start,h-1)
      let y=h-1
      for(const p of path){
        const [x,next]=xy(p);c.lineTo(x,y);c.lineTo(x,next);y=next
        if(p.price && b.data.selection?.side===side && b.data.selection.price===p.price)selection={x,y,line}
      }
    }
    trace();c.lineTo(xy(path[path.length-1])[0],h-1);c.closePath();c.fillStyle=fill;c.fill()
    trace();c.lineWidth=1.65;c.strokeStyle=line;c.stroke()
  }
  if(selection){
    const {x,y,line}=selection;c.strokeStyle=line;c.setLineDash([3,3]);c.lineWidth=1
    c.beginPath();c.moveTo(x,0);c.lineTo(x,h);c.moveTo(0,y);c.lineTo(w,y);c.stroke();c.setLineDash([])
    c.beginPath();c.arc(x,y,3.5,0,Math.PI*2);c.fillStyle='#fff';c.fill();c.lineWidth=2;c.stroke()
  }
}
function attach(vm,b){
  if(bindings.get(vm)!==b)return
  const host=document.getElementById(b.data.host)
  if(!host){b.raf=requestAnimationFrame(()=>attach(vm,b));return}
  const cv=document.createElement('canvas');cv.style.cssText='display:block;width:100%;height:100%;touch-action:none;cursor:crosshair'
  host.appendChild(cv);b.canvas=cv
  const pick=e=>{
    const rect=cv.getBoundingClientRect(),x=e.clientX-rect.left,y=e.clientY-rect.top
    let closest,dist=Infinity
    for(const side of ['bids','asks']){
      for(const p of b.data.plot?.[side]||[]){
        if(!p.price)continue
        const d=Math.abs(p.x*rect.width-x)+Math.abs((1-p.y)*rect.height-y)*.035
        if(d<dist){closest=p;dist=d}
      }
    }
    if(closest && (b.data.selection?.side!==closest.side||b.data.selection?.price!==closest.price)){
      (b.owner||vm.$ownerInstance).callMethod('pick',{side:closest.side,price:closest.price})
    }
  }
  cv.onpointerdown=e=>{cv.setPointerCapture?.(e.pointerId);pick(e)}
  cv.onpointermove=e=>{if(e.pointerType==='mouse'||e.buttons)pick(e)}
  b.resize=()=>paint(b)
  if(typeof ResizeObserver==='function'){b.ro=new ResizeObserver(b.resize);b.ro.observe(host)}
  window.addEventListener('resize',b.resize);paint(b)
}
export default {
  beforeUnmount(){const b=bindings.get(this);if(!b)return;bindings.delete(this);cancelAnimationFrame(b.raf);b.ro?.disconnect();if(b.resize)window.removeEventListener('resize',b.resize);b.canvas?.remove()},
  methods:{update(data,old,owner){
    if(!data)return
    let b=bindings.get(this)
    if(!b){b={data,owner};bindings.set(this,b);attach(this,b)}
    else{b.data=data;if(owner)b.owner=owner;paint(b)}
  }}
}
</script>
<style scoped>
.depth-canvas {
  height: 162px;
  width: 100%;
  overflow: hidden;
  border-bottom: 1px solid #e4e9ed;
  background: #fff;
}
@media (min-width: 680px) {
  .depth-canvas {
    height: 192px;
  }
}
</style>
