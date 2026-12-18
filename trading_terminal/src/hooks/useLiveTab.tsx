// Cross-browser-tab singleton: only one visible terminal tab owns live
// sockets. Background tabs release their claim and close their private and
// public feeds; the focused/visible tab claims ownership and reopens them.
//
// Ownership is a lease in localStorage: a tab writes {id, at}, reads the value
// back, and stays live only when it sees its own (or a tied id) claim. A 2 s
// heartbeat refreshes the lease and notices a newer claim, and a claim older
// than 6 s is free to take over (a crashed tab cannot strand the terminal).
// BroadcastChannel and storage events are wake-ups for that same check, so a
// missed message cannot leave two tabs live. Claims are ordered by timestamp
// and then tab id, so simultaneous claims still have one winner.
//
// The visibility check is the primary signal; `document.hasFocus()` is
// intentionally not required because embedded webviews and automation
// browsers can report false while visible.

import {
  createContext,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";

const CHANNEL = "matchengine-terminal-live-tab";
const STORAGE_KEY = "matchengine-terminal-live-tab";
const HEARTBEAT_MS = 2_000;
const LEASE_MS = 6_000;

export interface LiveTabControl {
  /** True while this tab owns the single live feed/socket lease. */
  live: boolean;
  /** Explicit user takeover from an inactive tab's "Use here" notice. */
  takeOver: () => void;
}

const LiveTabContext = createContext<LiveTabControl | null>(null);

interface Claim {
  id: string;
  at: number;
}

function isNewer(a: Claim, b: Claim): boolean {
  return a.at > b.at || (a.at === b.at && a.id > b.id);
}

function readStoredClaim(): Claim | null {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as { id?: unknown; at?: unknown };
    if (typeof parsed.id !== "string" || typeof parsed.at !== "number") return null;
    if (!Number.isFinite(parsed.at)) return null;
    // A wall-clock jump (or a tab with a skewed clock) can publish a claim
    // far in the future; without this guard its 6 s lease never expires and
    // every other tab stays "live in another tab" indefinitely.
    if (parsed.at > Date.now() + LEASE_MS) return null;
    return { id: parsed.id, at: parsed.at };
  } catch {
    return null;
  }
}

export function LiveTabProvider({ children }: { children: ReactNode }) {
  const [live, setLive] = useState(false);
  const liveRef = useRef(false);
  const claimAtRef = useRef(0);
  const idRef = useRef("");
  const takeOverRef = useRef<() => void>(() => {});

  useEffect(() => {
    const id =
      typeof crypto !== "undefined" && "randomUUID" in crypto
        ? crypto.randomUUID()
        : `${Date.now()}-${Math.random()}`;
    idRef.current = id;
    const channel =
      typeof BroadcastChannel !== "undefined" ? new BroadcastChannel(CHANNEL) : null;
    let storageWritable = true;

    const visible = () => document.visibilityState === "visible";

    const setLocalLive = (next: boolean) => {
      if (liveRef.current === next) return;
      liveRef.current = next;
      setLive(next);
    };

    const publish = (type: "claim" | "release", at: number): boolean => {
      channel?.postMessage({ type, id, at });
      try {
        if (type === "claim") {
          localStorage.setItem(STORAGE_KEY, JSON.stringify({ id, at }));
        } else {
          const current = localStorage.getItem(STORAGE_KEY);
          if (current) {
            const parsed = JSON.parse(current) as { id?: string };
            if (parsed.id === id) localStorage.removeItem(STORAGE_KEY);
          }
        }
        return true;
      } catch {
        // A blocked storage area is fine; claims then rely on channel messages
        // and explicit focus/pointer events only.
        storageWritable = false;
        return false;
      }
    };

    const yieldToPeer = () => {
      setLocalLive(false);
    };

    const claim = (steal: boolean) => {
      if (!visible()) return;
      const peer = readStoredClaim();
      if (peer && peer.id !== id && !steal && Date.now() - peer.at < LEASE_MS) {
        // Another visible tab holds a fresh lease; stay a follower.
        return;
      }
      const at = Math.max(
        Date.now(),
        claimAtRef.current + 1,
        peer && peer.id !== id ? peer.at + 1 : 0,
      );
      const mine = { id, at };
      if (!publish("claim", at)) {
        // Storage is unavailable: keep the in-memory claim so this tab still
        // has a live view, but do not heartbeat a claim we cannot compare.
        claimAtRef.current = at;
        setLocalLive(true);
        return;
      }
      const after = readStoredClaim();
      if (after && after.id !== id && isNewer(after, mine)) {
        yieldToPeer();
        return;
      }
      claimAtRef.current = at;
      setLocalLive(true);
    };

    takeOverRef.current = () => claim(true);

    const refresh = () => {
      if (!storageWritable) return;
      const peer = readStoredClaim();
      if (
        peer &&
        peer.id !== id &&
        isNewer(peer, { id, at: claimAtRef.current })
      ) {
        yieldToPeer();
        return;
      }
      const at = Math.max(Date.now(), claimAtRef.current + 1);
      const mine = { id, at };
      if (!publish("claim", at)) return;
      const after = readStoredClaim();
      if (after && after.id !== id && isNewer(after, mine)) {
        yieldToPeer();
        return;
      }
      claimAtRef.current = at;
    };

    const release = () => {
      publish("release", Date.now());
      setLocalLive(false);
    };

    const sync = () => {
      if (!visible()) {
        release();
        return;
      }
      if (liveRef.current) {
        refresh();
      } else if (storageWritable) {
        claim(false);
      }
    };

    const onPeerWake = () => sync();

    channel?.addEventListener("message", onPeerWake);

    const onStorage = (event: StorageEvent) => {
      if (event.key === STORAGE_KEY) sync();
    };
    const onFocus = () => claim(true);
    const onPointer = () => claim(true);
    const onKey = () => claim(true);
    const onPageShow = () => claim(true);
    const onPageHide = () => release();
    const onVisibility = () => {
      if (visible()) claim(true);
      else release();
    };

    window.addEventListener("storage", onStorage);
    window.addEventListener("focus", onFocus);
    window.addEventListener("pointerdown", onPointer);
    window.addEventListener("keydown", onKey);
    window.addEventListener("pageshow", onPageShow);
    window.addEventListener("pagehide", onPageHide);
    document.addEventListener("visibilitychange", onVisibility);
    const heartbeat = window.setInterval(sync, HEARTBEAT_MS);

    // Adopt an existing fresh claim only when this tab is already the visible
    // one; otherwise wait for focus/pointer to take ownership.
    if (visible()) claim(false);

    return () => {
      takeOverRef.current = () => {};
      window.clearInterval(heartbeat);
      window.removeEventListener("storage", onStorage);
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("pointerdown", onPointer);
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("pageshow", onPageShow);
      window.removeEventListener("pagehide", onPageHide);
      document.removeEventListener("visibilitychange", onVisibility);
      channel?.removeEventListener("message", onPeerWake);
      // Removing our own claim lets a background tab take over; if a peer
      // already owns it, publish release leaves that peer untouched.
      release();
      channel?.close();
    };
  }, []);

  useEffect(() => {
    document.documentElement.dataset.liveTab = live ? "true" : "false";
  }, [live]);

  const takeOver = useMemo(() => () => takeOverRef.current(), []);
  const value = useMemo<LiveTabControl>(
    () => ({ live, takeOver }),
    [live, takeOver],
  );
  return <LiveTabContext.Provider value={value}>{children}</LiveTabContext.Provider>;
}

export function useLiveTab(): boolean {
  const value = useContext(LiveTabContext);
  if (value === null) throw new Error("useLiveTab requires LiveTabProvider");
  return value.live;
}

export function useLiveTabControl(): LiveTabControl {
  const value = useContext(LiveTabContext);
  if (value === null) throw new Error("useLiveTabControl requires LiveTabProvider");
  return value;
}
