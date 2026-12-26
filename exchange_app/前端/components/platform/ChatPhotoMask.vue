<template>
  <view :id="host" class="chat-mask" :packet="packet" :change:packet="paint.open" />
</template>
<script>
let serial = 0
export default {
  props: { source: String },
  emits: ['apply', 'cancel'],
  data() {
    return { host: 'chat-mask-' + ++serial }
  },
  computed: {
    packet() {
      return { host: this.host, src: this.source }
    }
  },
  methods: {
    finish(data) {
      if (data?.src) this.$emit('apply', data.src)
      else this.$emit('cancel')
    }
  }
}
</script>
<script module="paint" lang="renderjs">
import {maskEditor} from '../../../shared/security/photo-mask.js'
const bindings=new WeakMap()
export default {
 beforeUnmount(){
  const state=bindings.get(this)
  if(state){bindings.delete(this);cancelAnimationFrame(state.frame);state.drop?.()}
 },
 methods:{
  open(packet,old,owner){
   if(!packet?.src)return
   const last=bindings.get(this)
   if(last)last.drop?.()
   const state={}
   bindings.set(this,state)
   const emit=src=>{if(bindings.get(this)===state)(owner||this.$ownerInstance).callMethod('finish',{src})}
   const attach=()=>{
    if(bindings.get(this)!==state)return
    const host=document.getElementById(packet.host)
    if(!host){state.frame=requestAnimationFrame(attach);return}
    state.drop=maskEditor(host,packet.src,emit,()=>emit(''))
   }
   attach()
  }
 }
}
</script>
<style scoped>
.chat-mask {
  min-height: 180px;
}
</style>
