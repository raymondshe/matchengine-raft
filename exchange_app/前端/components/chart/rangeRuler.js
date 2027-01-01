import { registerOverlay } from './renderer.js'
import { rangeRuler } from '../../utils/chart.js'

let registered = false
export function registerRangeRuler() {
  if (registered) return
  registerOverlay({
    name: rangeRuler,
    totalStep: 3,
    needDefaultPointFigure: true,
    needDefaultXAxisFigure: false,
    needDefaultYAxisFigure: false,
    createPointFigures({ coordinates, overlay, bounding }) {
      if (coordinates.length !== 2) return []
      const [a, b] = coordinates
      const rising = overlay.points[1].value >= overlay.points[0].value
      const color = rising ? '#08795c' : '#ad364e'
      return [
        {
          type: 'rect',
          ignoreEvent: true,
          attrs: {
            x: Math.min(a.x, b.x),
            y: Math.min(a.y, b.y),
            width: Math.abs(b.x - a.x),
            height: Math.abs(b.y - a.y)
          },
          styles: {
            style: 'stroke_fill',
            color: rising ? 'rgba(13,153,118,.09)' : 'rgba(212,77,100,.09)',
            borderColor: color,
            borderSize: 1,
            borderStyle: 'dashed',
            borderDashedValue: [3, 3]
          }
        },
        { type: 'line', attrs: { coordinates: [a, b] }, styles: { color, size: 1.7, style: 'solid' } },
        {
          type: 'text',
          ignoreEvent: true,
          attrs: coordinates.map((p, i) => ({
            x: p.x,
            y: p.y + (p.y < 18 ? 4 : -4),
            align: p.x > bounding.width - 18 ? 'right' : 'left',
            baseline: p.y < 18 ? 'top' : 'bottom',
            text: i ? 'B' : 'A'
          })),
          styles: {
            color: '#fff',
            backgroundColor: color,
            size: 10,
            paddingLeft: 3,
            paddingRight: 3,
            borderRadius: 2
          }
        }
      ]
    }
  })
  registered = true
}
