<template>
  <view class="study-editor">
    <view v-for="(label, i) in spec.labels" :key="label" class="parameter-field">
      <text>{{ label }}</text>
      <input
        v-model="draft[i]"
        :type="name === 'BOLL' && i === 1 ? 'digit' : 'number'"
        :aria-label="label"
        maxlength="6"
        :adjust-position="true"
        @input="error = ''"
        @confirm="save"
      />
    </view>
    <text class="parameter-help">周期按当前 K 线根数计算，可设为 1 至 250。</text>
    <text v-if="name === 'RSI'" class="parameter-help"
      >采用 Wilder 平滑。起始区间全部平盘时，RSI 取 50。</text
    >
    <text v-if="error" class="parameter-error" role="alert">{{ error }}</text>
    <view class="parameter-actions">
      <button class="btn ghost" @click="reset">恢复默认</button>
      <button class="btn primary" @click="save">应用参数</button>
    </view>
  </view>
</template>
<script setup>
import { ref } from 'vue'
import { parseStudy, studies } from '../../utils/studies.js'
const props = defineProps({ name: String, values: Array })
const emit = defineEmits(['apply'])
const spec = studies[props.name]
const draft = ref(props.values.map(String))
const error = ref('')
function reset() {
  draft.value = spec.defaults.map(String)
  error.value = ''
}
function save() {
  try {
    emit('apply', parseStudy(props.name, draft.value))
  } catch (e) {
    error.value = e.message
  }
}
</script>
<style scoped>
.parameter-field,
.parameter-actions {
  display: flex;
  align-items: center;
  gap: 12px;
}
.parameter-field {
  justify-content: space-between;
  margin-bottom: 10px;
  color: #34414c;
  font-size: 14px;
}
.parameter-field input,
.parameter-field uni-input {
  width: 84px;
  height: 38px;
  padding: 0 10px;
  border: 1px solid #d9dfe3;
  border-radius: 7px;
  background: #fff;
  color: #202831;
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.parameter-help,
.parameter-error {
  display: block;
  font-size: 12px;
  line-height: 1.5;
}
.parameter-help {
  color: #68747e;
}
.parameter-error {
  margin-top: 6px;
  color: #ae324b;
}
.parameter-actions {
  margin-top: 18px;
}
.parameter-actions button {
  flex: 1;
}
</style>
