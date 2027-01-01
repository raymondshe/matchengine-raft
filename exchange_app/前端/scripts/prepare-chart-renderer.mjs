import { mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

// uni-app builds renderjs independently of Vite. Give both compilers the same
// renderer while keeping the pinned npm distribution and its license intact.
const modules = fileURLToPath(new URL('../node_modules/', import.meta.url))
const source = readFileSync(join(modules, 'klinecharts/dist/index.esm.js'), 'utf8')
const start = source.indexOf('    Canvas.prototype._executeListener = function (fn) {')
const end = source.indexOf('    Canvas.prototype.update = function (w, h) {', start)
if (start < 0 || end < 0) throw Error('请核对 klinecharts 的画布更新接口')

// In 9.8.12 a pending ordinary paint can discard the resize callback from
// ResizeObserver. Keep the latest resize and apply it before painting that frame.
const render = `    Canvas.prototype._executeListener = function (resize) {
        var canvas = this;
        if (resize) canvas._pendingResize = resize;
        if (canvas._requestAnimationId !== DEFAULT_REQUEST_ID) return;
        canvas._requestAnimationId = requestAnimationFrame(function () {
            canvas._requestAnimationId = DEFAULT_REQUEST_ID;
            canvas._ctx.clearRect(0, 0, canvas._width, canvas._height);
            var pending = canvas._pendingResize;
            canvas._pendingResize = undefined;
            if (pending) pending();
            canvas._listener();
        });
    };
`
const output = source.slice(0, start) + render + source.slice(end)
const cache = join(modules, '.cache')
const file = join(cache, 'exchange-chart-renderer.mjs')
mkdirSync(cache, { recursive: true })
let existing
try { existing = readFileSync(file, 'utf8') } catch (e) { if (e.code !== 'ENOENT') throw e }
if (existing !== output) {
  const temp = file + '.' + process.pid
  writeFileSync(temp, output)
  renameSync(temp, file)
}
