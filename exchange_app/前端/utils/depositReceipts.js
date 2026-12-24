import { coinNetworks } from './venueMarkets.js'
import { canonicalId, validDepositRows } from '../../shared/security/deposit-check.js'
export { solidStatusLabel } from '../../shared/security/deposit-check.js'

export function validDepositPage(page, owner, asset, network) {
  if (
    !coinNetworks[asset]?.includes(network) ||
    page?.owner !== owner ||
    page.asset !== asset ||
    page.network !== network ||
    !Array.isArray(page.items) ||
    page.items.length > 100 ||
    (page.next !== null && (!canonicalId(page.next) || page.items[page.items.length - 1]?.seq !== page.next))
  )
    return false
  return validDepositRows(page.items, asset, network)
}
