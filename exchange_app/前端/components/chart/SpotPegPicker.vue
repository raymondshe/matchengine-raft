<template>
  <view class="spot-peg">
    <view class="peg-choices" aria-label="现货限价取价方式">
      <button v-for="[key,label] in choices" :key="label" :class="{chosen:mode===key}" :aria-pressed="mode===key" @click="$emit('update:mode',key)">{{label}}</button>
    </view>
    <template v-if="mode">
      <view class="peg-ranks" aria-label="常用盘口档位">
        <button v-for="n in [1,5,10,20]" :key="n" :class="{chosen:Number(rank)===n}" @click="$emit('update:rank',String(n))">{{n}} 档</button>
      </view>
      <label class="peg-custom"><text>自选档位</text><input aria-label="自选盘口档位" type="number" :value="rank" maxlength="3" placeholder="1–101" @input="$emit('update:rank',$event.detail.value)"/><text>档</text></label>
    </template>
  </view>
</template>
<script setup>
import {computed} from 'vue'
import {pegPolicyAllowed} from '../../utils/spotPeg.js'
const props=defineProps({mode:String,rank:String,policy:String})
defineEmits(['update:mode','update:rank'])
const choices=computed(()=>[['','手动限价'],['PRIMARY_PEG','排队价'],['MARKET_PEG','对手价']].filter(([key])=>!key || !props.policy || pegPolicyAllowed(key,props.policy)))
</script>
<style scoped>
.spot-peg {display:flex;flex-direction:column;gap:6px;margin:5px 0 9px}
.peg-choices,.peg-ranks {display:flex;flex-wrap:wrap;gap:4px}
.spot-peg button {flex:1;min-width:34px;margin:0;padding:5px 2px;background:#fff;border:1px solid #e1e5ea;color:#52606c;border-radius:5px;font-size:12px;line-height:1.45}
.spot-peg button::after {border:0}
.spot-peg button.chosen {border-color:#27343e;color:#18232b;font-weight:650}
.peg-custom {display:flex;align-items:center;gap:6px;color:#60707d;font-size:12px}
.peg-custom input {box-sizing:border-box;width:52px;height:29px;border:1px solid #dbe1e6;border-radius:5px;text-align:center;color:#17242b;font-variant-numeric:tabular-nums}
</style>
