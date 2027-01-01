import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync, renameSync } from 'node:fs'
import { isIPv4 } from 'node:net'
import { networkInterfaces, platform } from 'node:os'
import { fileURLToPath } from 'node:url'

const configPath = fileURLToPath(new URL('../config/debug-server.json', import.meta.url))
const args = process.argv.slice(2)

function privateIPv4(value) {
  if (!isIPv4(value)) return false
  const [a, b] = value.split('.').map(Number)
  return a === 10 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31)
}

function defaultInterface() {
  try {
    if (platform() === 'darwin') {
      return execFileSync('/sbin/route', ['-n', 'get', 'default'], { encoding: 'utf8' }).match(
        /interface:\s*(\S+)/
      )?.[1]
    }
    if (platform() === 'linux') {
      return execFileSync('ip', ['-4', 'route', 'show', 'default'], { encoding: 'utf8' }).match(
        /\bdev\s+(\S+)/
      )?.[1]
    }
  } catch {}
  return ''
}

function detect() {
  const route = defaultInterface()
  const options = Object.entries(networkInterfaces())
    .flatMap(([name, addresses]) =>
      (addresses || [])
        .filter((a) => !a.internal && privateIPv4(a.address))
        .map((a) => ({
          ip: a.address,
          priority: name === route ? 0 : /^(en\d|enp|eno|eth|wl|wi-fi|ethernet)/i.test(name) ? 1 : 2
        }))
    )
    .sort((a, b) => a.priority - b.priority)
  if (!options.length || (options.length > 1 && options[0].priority === options[1].priority)) {
    throw Error('请指定后端的内网 IPv4 地址，例如 npm run set-ip -- 192.168.1.100')
  }
  return options[0].ip
}

function main() {
  if (args.includes('--help')) {
    console.log(
      '用法 npm run set-ip -- [内网 IPv4 或 auto] [端口]。无参数时自动识别，默认沿用当前端口。'
    )
    return
  }
  if (args.length > 2) throw Error('最多指定 IP 和端口两个参数')
  const previous = JSON.parse(readFileSync(configPath, 'utf8'))
  const host = !args[0] || args[0] === 'auto' ? detect() : args[0]
  if (!privateIPv4(host)) throw Error('请输入有效的内网 IPv4 地址')
  const port = args[1] === undefined ? previous.port : Number(args[1])
  if ((args[1] && !/^\d+$/.test(args[1])) || !Number.isInteger(port) || port < 1 || port > 65535)
    throw Error('端口应在 1 至 65535 之间')
  if (previous.host !== host || previous.port !== port) {
    const temporary = configPath + '.' + process.pid + '.tmp'
    writeFileSync(temporary, JSON.stringify({ host, port }, null, 2) + '\n', { flag: 'wx' })
    renameSync(temporary, configPath)
  }
  console.log('本地调试 API  http://' + host + ':' + port + '/api')
  console.log('客服管理工作台  http://' + host + ':' + port + '/staff/')
  console.log(port === 9393
    ? '双源联调库使用「启动双源联调.command」。请在 HBuilderX 同步至手机，主调试服务继续使用 9386。'
    : port === 9392
    ? '合约隔离库使用「启动合约联调.command」。请在 HBuilderX 同步至手机，主调试服务继续使用 9386。'
    : '请确认此地址运行目标服务。平台使用 serve-lan，C2C 隔离联调使用 serve-c2c-sandbox。修改后请在 HBuilderX 同步至手机。')
}
try {
  main()
} catch (error) {
  console.error(error.message)
  process.exitCode = 1
}
