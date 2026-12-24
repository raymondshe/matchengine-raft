import { useC2cOperations } from './c2cOperations.js'
import { token, request, newKey, pendingCommand, forgetCommand, platformApiOrigin } from './platform.js'

export const orderOperationsKey = Symbol('c2cOrderOperations')
export function usePlatformC2cOperations(owner, posted) {
  return useC2cOperations(owner, {
    token, request, newKey, origin:platformApiOrigin, legacy:pendingCommand, forget:forgetCommand, posted,
    store:{
      get:k=>uni.getStorageSync(k),
      set:(k,v)=>uni.setStorageSync(k,v),
      remove:k=>uni.removeStorageSync(k)
    }
  })
}
