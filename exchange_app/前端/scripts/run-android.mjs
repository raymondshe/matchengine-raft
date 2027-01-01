import { execFileSync, spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const project = fileURLToPath(new URL('../', import.meta.url)).replace(/[\\/]$/, '')
const cli = process.env.HBUILDER_CLI || '/Applications/HBuilderX.app/Contents/MacOS/cli'
if (!existsSync(cli)) throw new Error('请用 HBUILDER_CLI 指定 HBuilderX 的 cli 可执行文件')

const devices = execFileSync('adb', ['devices', '-l'], { encoding: 'utf8' })
  .split('\n')
  .filter((line) => !/\susb:\S+/.test(line))
  .map((line) => line.match(/^(\S+)\s+device\s+.*?model:(\S+)/))
  .filter(Boolean)
  .map(([, serial, model]) => ({ serial, model }))

const specified = process.argv[2] || process.env.ANDROID_SERIAL
const wireless = devices.filter((d) => /^22/.test(d.model) && /:\d+$|_adb-tls-connect\._tcp\.?$/.test(d.serial))
const candidates = wireless.filter((d) => !specified || d.serial === specified)
if (!candidates.length) throw new Error('请通过无线调试连接型号以 22 开头的 Android 真机')
if (candidates.length > 1) throw new Error('已连接多台符合条件的真机，请用 npm run dev:android -- 设备序列号指定一台')

const device = candidates[0]
const emulated = ['ro.kernel.qemu', 'ro.boot.qemu'].some((prop) =>
  execFileSync('adb', ['-s', device.serial, 'shell', 'getprop', prop], { encoding: 'utf8' }).trim() === '1')
if (emulated) throw new Error('所选设备是模拟器，请连接型号以 22 开头的无线真机')
console.log('运行到 ' + device.model + ' · ' + device.serial)
execFileSync(cli, ['project', 'open', '--path', project], { stdio: 'inherit' })
const child = spawn(
  cli,
  [
    'launch',
    'app-android',
    '--project',
    project,
    '--deviceId',
    device.serial,
    '--playground',
    'standard'
  ],
  { stdio: 'inherit' }
)
child.on('error', (error) => {
  console.error(error.message)
  process.exitCode = 1
})
child.on('exit', (code) => {
  process.exitCode = code ?? 1
})
