import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { spawnSync } from 'node:child_process'

test('原生调试仅向选定的 22 型号无线设备启动 HBuilder', t => {
  const dir = mkdtempSync(join(tmpdir(), 'exchange-android-target-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const cli = join(dir, 'cli')
  const calls = join(dir, 'calls')
  writeFileSync(join(dir, 'adb'), '#!/bin/sh\nif [ "$1" = "devices" ]; then cat "$TEST_INVENTORY"; elif [ "$2" = "192.168.1.4:5555" ]; then echo 1; fi\n', { mode: 0o700 })
  writeFileSync(cli, '#!/bin/sh\nprintf "%s\\n" "$*" >> "$TEST_CALLS"\n', { mode: 0o700 })
  const inventory = join(dir, 'devices')
  const script = fileURLToPath(new URL('../scripts/run-android.mjs', import.meta.url))
  const run = (...args) => spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
    env: { ...process.env, ANDROID_SERIAL: '', PATH: dir + ':' + process.env.PATH,
      HBUILDER_CLI: cli, TEST_INVENTORY: inventory, TEST_CALLS: calls } })
  const unrelated = 'adb-other._adb-tls-connect._tcp device model:24053PY09C\nusb-target device model:2206123SC\n'
  writeFileSync(inventory, unrelated)
  assert.notEqual(run().status, 0)
  assert.notEqual(run('usb-target').status, 0)
  writeFileSync(inventory, '192.168.1.4:5555 device model:2206123SC\n')
  assert.notEqual(run().status, 0)
  writeFileSync(inventory, '10.0.0.1:1234 device usb:1-2 model:2206123SC\n')
  assert.notEqual(run().status, 0)
  const selected = 'adb-target._adb-tls-connect._tcp'
  writeFileSync(inventory, unrelated + selected + ' device model:2206123SC\n')
  assert.notEqual(run('adb-other._adb-tls-connect._tcp').status, 0)
  assert.equal(run().status, 0)
  writeFileSync(inventory, selected + ' device model:2206123SC\n192.168.1.9:37001 device model:22081212C\n')
  assert.notEqual(run().status, 0)
  assert.equal(run('192.168.1.9:37001').status, 0)
  const launches = readFileSync(calls, 'utf8').split('\n').filter(line => line.startsWith('launch '))
  assert.equal(launches.length, 2)
  assert.ok(launches[0].includes('--deviceId ' + selected + ' '))
  assert.ok(launches[1].includes('--deviceId 192.168.1.9:37001 '))
})
