import { restoreMarket, refreshMarket, refreshFutures, refreshSparks } from './market.js'
import { account, syncAccount, transact } from './account.js'
import { settle } from './ledger.js'
import { watch } from 'vue'
import { accountSubscription } from './accountStream.js'
import { streamUrl } from './chartStream.js'
import {
  liveMode,
  refresh,
  resumeStoredSession,
  identifyServer,
  token,
  profile,
  platformApiOrigin,
  request,
  applyAccountUpdate,
  accountFeedStatus
} from './platform.js'
import { guardForeground } from './disconnect.js'
import { toast } from '../utils/format.js'

let timer
let subscription, stopWatching, feedTimer
function watchAccount() {
  stopWatching = watch(
    [liveMode, token, () => profile.value?.accountStream?.owner],
    ([live, session, owner]) => {
      subscription?.stop()
      subscription = null
      accountFeedStatus.value = 'idle'
      if (!live || !session || !owner) return
      const url = streamUrl(
        platformApiOrigin,
        typeof window === 'undefined' ? null : window.location,
        {},
        '/account/stream'
      )
      subscription = accountSubscription({
        url,
        owner,
        connect: (options) => uni.connectSocket(options),
        cursor: () => profile.value?.accountStream?.cursor,
        authorize: (challenge) => request('/account/stream/authorize', 'POST', { challenge }),
        apply: applyAccountUpdate,
        reload: () => refresh(),
        status: (mode) => {
          accountFeedStatus.value = mode
        }
      })
    },
    { immediate: true, flush: 'sync' }
  )
  feedTimer = setInterval(() => subscription?.tick(), 1000)
}
let active = false
let spotPending = false
let futuresPending = false
let futuresViews = 0
let tick = 0

async function applyTick(quotes, marks) {
  if (!active || liveMode.value) return
  try {
    await transact((book) => settle(book, quotes, marks))
  } catch (err) {
    toast(err.message || '本机账户保存失败')
  }
}

async function updateSpot() {
  if (spotPending) return
  spotPending = true
  try {
    const quotes = await refreshMarket()
    await applyTick(quotes, {})
    if (active && tick % 4 === 0) void refreshSparks()
  } finally {
    spotPending = false
  }
}

async function updateContracts() {
  if (futuresPending || !active) return
  futuresPending = true
  try {
    const marks = await refreshFutures()
    if (Object.keys(marks).length) await applyTick({}, marks)
  } finally {
    futuresPending = false
  }
}

export function watchContracts() {
  futuresViews++
  void updateContracts()
}

export function unwatchContracts() {
  futuresViews = Math.max(0, futuresViews - 1)
}

function poll() {
  if (!active) return
  if (liveMode.value) void refresh(false)
  tick++
  void updateSpot()
  const pendingContracts = account.value.orders.some((o) => o.status === 'open' && o.market === 'futures')
  if (tick % 2 === 1 && (futuresViews || account.value.positions.length || pendingContracts))
    void updateContracts()
}

export function startSession() {
  if (active) return
  active = true
  guardForeground(true)
  void resumeStoredSession()
  void identifyServer()
  syncAccount()
  watchAccount()
  if (liveMode.value) void refresh(false)
  restoreMarket()
  if (typeof window !== 'undefined') window.addEventListener('storage', syncAccount)
  void refreshSparks()
  poll()
  timer = setInterval(poll, 15000)
}

export function stopSession() {
  active = false
  guardForeground(false)
  stopWatching?.()
  subscription?.stop()
  subscription = null
  clearInterval(feedTimer)
  accountFeedStatus.value = 'idle'
  clearInterval(timer)
  if (typeof window !== 'undefined') window.removeEventListener('storage', syncAccount)
}
