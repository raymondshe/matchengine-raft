import { fileURLToPath } from 'node:url'
import { existsSync } from 'node:fs'
import path from 'node:path'

const root = fileURLToPath(new URL('../', import.meta.url))
const lanOutput = path.join(root, 'dist/lan/h5')
// Keep an opted-in LAN preview in sync when the usual H5 build is run again.
if (process.argv[2] === '--refresh-local-preview') {
  if (!existsSync(path.join(lanOutput, 'index.html'))) process.exit(0)
  process.argv.splice(2, 1, 'build', '-p', 'h5', '--mode', 'lan')
}
process.env.UNI_INPUT_DIR = root
if (process.argv.includes('app')) {
  process.env.UNI_OUTPUT_DIR ||= path.join(root, 'unpackage/dist/build/app-plus')
} else if (process.argv.includes('h5') && process.argv.includes('lan')) {
  process.env.EXCHANGE_LAN_H5 = '1'
  process.env.UNI_OUTPUT_DIR = lanOutput
}
await import('@dcloudio/vite-plugin-uni/bin/uni.js')
