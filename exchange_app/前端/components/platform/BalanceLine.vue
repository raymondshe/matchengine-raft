<template>
  <view :id="host" class="balance-plot" :packet="packet" :change:packet="paint.update" />
</template>
<script>
let serial = 0
export default {
  props: { values: Array, selected: Number },
  emits: ['pick'],
  data() {
    return { host: 'balance-line-' + ++serial }
  },
  computed: {
    packet() {
      return { host: this.host, points: this.values, cursor: this.selected }
    }
  },
  methods: {
    choose(index) {
      this.$emit('pick', index)
    }
  }
}
</script>
<script module="paint" lang="renderjs">
const views = new WeakMap()
function draw(b){
 const canvas=b.cv
 if(!canvas)return
 const {width:w,height:h}=canvas.getBoundingClientRect()
 if(!w||!h)return
 const scale=Math.min(3,window.devicePixelRatio||1)
 if(canvas.width!==Math.round(w*scale))canvas.width=Math.round(w*scale)
 if(canvas.height!==Math.round(h*scale))canvas.height=Math.round(h*scale)
 const c=canvas.getContext('2d')
 c.setTransform(scale,0,0,scale,0,0)
 c.clearRect(0,0,w,h)
 const {points,cursor}=b.data
 if(!points||points.length<2)return
 const x=i=>6+(w-12)*i/(points.length-1),y=i=>h-9-points[i]*(h-18)
 c.lineWidth=1
 c.setLineDash([3,4])
 c.strokeStyle='#e2e6ea'
 c.beginPath()
 for(let i=0;i<=4;i++){const t=9+(h-18)*i/4;c.moveTo(4,t);c.lineTo(w-4,t)}
 c.stroke()
 c.setLineDash([])
 const fill=c.createLinearGradient(0,0,0,h)
 fill.addColorStop(0,'rgba(246,190,24,.27)')
 fill.addColorStop(1,'rgba(251,202,49,.025)')
 c.beginPath()
 c.moveTo(x(0),y(0))
 for(let i=1;i<points.length;i++)c.lineTo(x(i),y(i))
 c.lineWidth=2
 c.strokeStyle='#dda800'
 c.lineJoin='round'
 c.stroke()
 c.lineTo(x(points.length-1),h);c.lineTo(x(0),h);c.closePath()
 c.fillStyle=fill;c.fill()
 if(cursor<0||cursor>=points.length||!Number.isInteger(cursor))return
 const u=x(cursor),v=y(cursor)
 c.setLineDash([3,3]);c.strokeStyle='#8994a1';c.lineWidth=1
 c.beginPath();c.moveTo(u,0);c.lineTo(u,h);c.stroke()
 c.setLineDash([]);c.beginPath();c.arc(u,v,4,0,2*Math.PI)
 c.lineWidth=2;c.strokeStyle='#ca9800';c.fillStyle='#fff';c.fill();c.stroke()
}
function mount(vm,b){
 if(views.get(vm)!==b)return
 const host=document.getElementById(b.data.host)
 if(!host){b.frame=requestAnimationFrame(()=>mount(vm,b));return}
 const cv=b.cv=document.createElement('canvas')
 cv.style.cssText='display:block;width:100%;height:100%;touch-action:pan-y;cursor:crosshair'
 host.appendChild(cv)
 const choose=e=>{
   const r=cv.getBoundingClientRect(),n=b.data.points.length-1
   const k=Math.max(0,Math.min(n,Math.round((e.clientX-r.left-6)*n/Math.max(1,r.width-12))))
   if(k!==b.data.cursor)(b.owner||vm.$ownerInstance).callMethod('choose',k)
 }
 cv.onpointerdown=e=>{cv.setPointerCapture?.(e.pointerId);choose(e)}
 cv.onpointermove=e=>{if(e.buttons)choose(e)}
 b.resize=()=>draw(b)
 if(typeof ResizeObserver==='function'){b.observer=new ResizeObserver(b.resize);b.observer.observe(host)}
 window.addEventListener('resize',b.resize)
 draw(b)
}
export default {
 beforeUnmount(){
  const b=views.get(this)
  if(!b)return
  views.delete(this);if(b.frame)cancelAnimationFrame(b.frame)
  b.observer?.disconnect()
  if(b.resize)window.removeEventListener('resize',b.resize)
  b.cv?.remove()
 },
 methods:{
  update(data,old,owner){
   if(!data)return
   let b=views.get(this)
   if(!b){b={data,owner};views.set(this,b);mount(this,b)}
   else {b.data=data;if(owner)b.owner=owner;draw(b)}
  }
 }
}
</script>
<style scoped>
.balance-plot {
  height: 146px;
  width: 100%;
  overflow: hidden;
}
@media (min-width: 680px) {
  .balance-plot {
    height: 205px;
  }
}
</style>
