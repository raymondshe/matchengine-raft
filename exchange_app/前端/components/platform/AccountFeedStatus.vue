<template>
  <text class="small muted" role="status">{{ labels[accountFeedStatus] }}</text>
</template>
<script setup>
import { accountFeedStatus } from '../../services/platform.js'
const labels = {
  live: '账户实时更新',
  connecting: '正在连接账户推送',
  resync: '正在重新核对账户',
  fallback: '账户定时查询',
  idle: '账户定时查询'
}
</script>
