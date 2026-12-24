// Refresh the small Chinese city/territory index without shipping the full CLDR packages.
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import moment from 'moment-timezone'

const version = '49.0.0'
const root = fileURLToPath(new URL('../', import.meta.url))
const work = mkdtempSync(join(tmpdir(), 'exchange-cldr-'))
const extract = (name, file) => execFileSync('tar',
  ['-xOf', join(work, name + '-' + version + '.tgz'), 'package/' + file], { encoding: 'utf8' })
try {
  for (const name of ['cldr-dates-full', 'cldr-localenames-full', 'cldr-bcp47']) {
    execFileSync('npm', ['pack', name + '@' + version, '--registry=https://registry.npmjs.org',
      '--ignore-scripts', '--pack-destination', work, '--silent'])
  }
  const zones = JSON.parse(extract('cldr-dates-full', 'main/zh/timeZoneNames.json')).main.zh.dates.timeZoneNames.zone
  const territories = JSON.parse(extract('cldr-localenames-full', 'main/zh/territories.json')).main.zh.localeDisplayNames.territories
  const ids = JSON.parse(extract('cldr-bcp47', 'bcp47/timezone.json')).keyword.u.tz
  const aliases = new Map()
  for (const { _alias } of Object.values(ids)) {
    if (!_alias) continue
    const list = _alias.split(' ')
    for (const name of list) aliases.set(name, list)
  }
  const rows = []
  const chartIds = [...new Set(moment.tz.countries().flatMap(code => moment.tz.zonesForCountry(code)))].sort()
  for (const id of chartIds) {
    const alternatives = (aliases.get(id) || []).filter(name => name !== id && name.includes('/'))
    const city = [id, ...alternatives].map(name =>
      name.split('/').reduce((data, key) => data?.[key], zones)?.exemplarCity).find(Boolean)
    const countries = moment.tz.zone(id).countries().map(code => territories[code])
    if (!city || !countries.length || countries.some(name => !name)) throw Error('缺少时区地名 ' + id)
    const row = [city, countries.join('、')]
    if (alternatives.length) row.push(alternatives.join(' '))
    rows.push('  ' + JSON.stringify(id) + ': ' + JSON.stringify(row))
  }
  writeFileSync(join(root, 'data/chartZoneLocations.js'),
    '// Generated from Unicode CLDR ' + version + ' by scripts/update-chart-zones.mjs.\n' +
    '// Values are the exemplar city, territories, and optional IANA search aliases.\n' +
    'export default {\n' + rows.join(',\n') + '\n}\n')
  const notices = join(root, 'static/licenses/chart-timezones')
  mkdirSync(notices, { recursive: true })
  writeFileSync(join(notices, 'LICENSE-CLDR'), extract('cldr-dates-full', 'LICENSE'))
} finally {
  rmSync(work, { recursive: true, force: true })
}
