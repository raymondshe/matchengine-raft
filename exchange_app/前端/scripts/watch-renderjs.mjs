import { readFile } from 'node:fs/promises'
import { extname } from 'node:path'

// uni-app builds the contents of each renderjs block with a separate esbuild call.
// Register its local imports on the outer Rollup transform so watch mode rebuilds
// app-renderjs.js when a dependency changes, including imports of other imports.
export function watchRenderjs() {
  return {
    name: 'watch-local-renderjs-imports',
    enforce: 'pre',
    async transform(code, id) {
      if (!this.meta.watchMode || !id.includes('vue&type=renderjs')) return
      const seen = new Set()
      const visit = async (source, importer) => {
        for (const statement of this.parse(source).body) {
          const specifier = statement.source?.value
          if (typeof specifier !== 'string' || !specifier.startsWith('.')) continue
          const resolved = await this.resolve(specifier, importer, { skipSelf: true })
          if (!resolved || resolved.external) continue
          const file = resolved.id.split('?')[0]
          if (seen.has(file)) continue
          seen.add(file)
          this.addWatchFile(file)
          if (['.js', '.mjs'].includes(extname(file))) await visit(await readFile(file, 'utf8'), file)
        }
      }
      await visit(code, id.split('?')[0])
    }
  }
}
