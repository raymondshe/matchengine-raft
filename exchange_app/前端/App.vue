<script>
import { chartAppVisible } from './components/chart/navigation.js'
import { startSession, stopSession } from './services/session.js'

export default {
  onShow() {
    chartAppVisible.value = true
    startSession()
  },
  onHide() {
    chartAppVisible.value = false
    stopSession()
  }
}
</script>
<style>
@import './styles/base.css';
</style>
