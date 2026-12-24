import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtemp, mkdir, copyFile, readFile, writeFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawnSync } from 'node:child_process'

test('一键更改 IP 同步保存内网地址和端口，错误输入保留有效配置', async (t) => {
  const dir = await mkdtemp(join(tmpdir(), 'exchange-debug-ip-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  await Promise.all([mkdir(join(dir, 'scripts')), mkdir(join(dir, 'config'))])
  const script = join(dir, 'scripts', 'set-debug-ip.mjs')
  const config = join(dir, 'config', 'debug-server.json')
  await copyFile(new URL('../scripts/set-debug-ip.mjs', import.meta.url), script)
  await writeFile(config, JSON.stringify({ host: '192.168.1.10', port: 9386 }))
  const run = (...args) => spawnSync(process.execPath, [script, ...args], { encoding: 'utf8' })
  assert.equal(run('10.0.0.22').status, 0)
  assert.deepEqual(JSON.parse(await readFile(config)), { host: '10.0.0.22', port: 9386 })
  assert.equal(run('172.16.2.5', '8088').status, 0)
  const expected = await readFile(config, 'utf8')
  for (const args of [
    ['8.8.8.8'],
    ['192.168.1.999'],
    ['10.0.0.1', '0'],
    ['10.0.0.1', '65536'],
    ['10.0.0.1', '8.5']
  ]) {
    assert.notEqual(run(...args).status, 0)
    assert.equal(await readFile(config, 'utf8'), expected)
  }
  assert.equal(run('172.16.2.5').status, 0)
  assert.equal(await readFile(config, 'utf8'), expected)
})
