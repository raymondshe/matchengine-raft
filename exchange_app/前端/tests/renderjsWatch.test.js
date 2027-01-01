import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { build } from 'vite'
import { watchRenderjs } from '../scripts/watch-renderjs.mjs'

test('真机调试的 renderjs 虚拟模块在二级导入更新后重新编译', { timeout: 25000 }, async () => {
  const root = await mkdtemp(join(tmpdir(), 'app-render-watch-'))
  const entry = join(root, 'entry.js'), deep = join(root, 'deep.js')
  const renderer = join(root, 'surface.vue') + '?vue&type=renderjs'
  const done = watcher => new Promise((resolve, reject) => {
    const cleanup = () => { clearTimeout(timer); watcher.off('event', event) }
    const event = e => {
      if (e.code === 'END') { cleanup(); resolve() }
      if (e.code === 'ERROR') { cleanup(); reject(e.error) }
    }
    const timer = setTimeout(() => { cleanup(); reject(Error('导入文件更新后没有收到编译结果')) }, 8500)
    watcher.on('event', event)
  })
  let watcher
  try {
    await writeFile(entry, "import result from 'renderer'; globalThis.renderResult = result")
    await writeFile(join(root, 'draw.js'), "export { value } from './deep.js'")
    await writeFile(deep, "export const value = 'initial'")
    watcher = await build({
      root, configFile:false, logLevel:'silent',
      build:{ watch:{}, minify:false, rollupOptions:{ input:entry, output:{entryFileNames:'result.js'} } },
      plugins:[watchRenderjs(), {
        name:'fixture-renderjs-block',
        resolveId(id) { if(id==='renderer') return renderer },
        load(id) { if(id===renderer) return "import { value } from './draw.js'; export default value" },
        async transform(code,id) {
          if(id===renderer) return "export default "+JSON.stringify(await readFile(deep,'utf8'))
        }
      }]
    })
    await done(watcher)
    const out=join(root,'dist/result.js')
    assert.match(await readFile(out,'utf8'),/initial/)
    const next=done(watcher)
    await writeFile(deep, "export const value = 'revised'")
    await next
    assert.match(await readFile(out,'utf8'),/revised/)
  } finally {
    await watcher?.close()
    await rm(root,{recursive:true,force:true})
  }
})
