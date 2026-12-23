// Header notification centre store: order lifecycle, transfers and system
// alerts, partitioned by `(userId, account)`. Optional sound is a short
// WebAudio tone; no external assets.

import {
  createContext,
  useCallback,
  useContext,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  clearScope,
  markScopeRead,
  notificationFromOrderReport,
  notificationFromTransfer,
  notificationFromTransferResult,
  notificationAnnouncement,
  notificationScopeKey,
  notificationsForScope,
  pushNotificationToStore,
  shouldBeepNotification,
  unreadForScope,
  type NotificationAccount,
  type NotificationDraft,
  type NotificationScope,
  type NotificationStore,
  type TerminalNotification,
} from "../lib/notifications";
import type {
  DeskOrderReport,
  DeskWalletTransfer,
  DeskTransferAccount,
} from "../lib/types";

const SOUND_KEY = "matchengine-terminal-notification-sound";

interface NotificationContextValue {
  notificationsFor: (scope: NotificationScope) => TerminalNotification[];
  unreadFor: (scope: NotificationScope) => number;
  soundEnabled: boolean;
  toggleSound: () => void;
  markAllRead: (scope: NotificationScope) => void;
  clear: (scope: NotificationScope) => void;
  setActiveScope: (scope: NotificationScope) => void;
  notify: (draft: NotificationDraft, scope: NotificationScope) => void;
  notifyOrderReport: (
    report: DeskOrderReport,
    scope: NotificationScope,
    symbolLabel?: string,
  ) => void;
  notifyTransfer: (
    entry: Pick<
      DeskWalletTransfer,
      "transfer_id" | "direction" | "state" | "amount" | "reason" | "account" | "from" | "to"
    >,
    scope: NotificationScope,
    asset?: string,
  ) => void;
  notifyTransferResult: (
    result: {
      transfer_id: string;
      state: string;
      amount?: string;
      message?: string;
      route?: DeskTransferAccount[];
    },
    scope: NotificationScope,
    asset?: string,
  ) => void;
}

const NotificationContext = createContext<NotificationContextValue | null>(null);

function beep(enabled: boolean) {
  if (!enabled || typeof window === "undefined") return;
  const AudioCtor =
    window.AudioContext ??
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (!AudioCtor) return;
  try {
    const context = new AudioCtor();
    const oscillator = context.createOscillator();
    const gain = context.createGain();
    oscillator.type = "sine";
    oscillator.frequency.value = 660;
    gain.gain.value = 0.03;
    oscillator.connect(gain);
    gain.connect(context.destination);
    oscillator.start();
    oscillator.stop(context.currentTime + 0.08);
    oscillator.onended = () => void context.close().catch(() => undefined);
  } catch {
    // Audio can be blocked before a user gesture; notifications still render.
  }
}

export function NotificationProvider({ children }: { children: ReactNode }) {
  const [storeState, setStoreState] = useState<NotificationStore>({});
  const storeRef = useRef(storeState);
  const activeScopeRef = useRef<NotificationScope | null>(null);
  const [liveAnnouncement, setLiveAnnouncement] = useState("");
  const liveAnnouncementRef = useRef("");
  const [soundEnabled, setSoundEnabled] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(SOUND_KEY) === "1";
    } catch {
      return false;
    }
  });
  const counter = useRef(0);
  const soundRef = useRef(soundEnabled);
  soundRef.current = soundEnabled;

  const storeNotificationState = useCallback(
    (next: NotificationStore) => {
      storeRef.current = next;
      setStoreState(next);
    },
    [],
  );

  const push = useCallback(
    (draft: NotificationDraft, scope: NotificationScope) => {
      if (!scope || !Number.isFinite(scope.userId)) return;
      counter.current += 1;
      const id = `n-${Date.now()}-${counter.current}`;
      const result = pushNotificationToStore(
        storeRef.current,
        draft,
        id,
        Date.now(),
        100,
        scope,
      );
      if (result.effect === "duplicate" || result.store === storeRef.current) return;
      storeNotificationState(result.store);
      const announcement = notificationAnnouncement(draft);
      if (announcement) {
        // Toggle an invisible mark when identical text arrives twice so the
        // live region mutates and screen readers repeat the announcement.
        const next =
          liveAnnouncementRef.current === announcement
            ? `${announcement}\u200B`
            : announcement;
        liveAnnouncementRef.current = next;
        setLiveAnnouncement(next);
      }
      const active = activeScopeRef.current;
      if (
        (!active ||
          notificationScopeKey(active) === notificationScopeKey(scope)) &&
        shouldBeepNotification(draft, result.effect)
      ) {
        beep(soundRef.current);
      }
    },
    [storeNotificationState],
  );

  const notificationsFor = useCallback(
    (scope: NotificationScope): TerminalNotification[] =>
      notificationsForScope(storeState, scope),
    [storeState],
  );

  const unreadFor = useCallback(
    (scope: NotificationScope): number => unreadForScope(storeState, scope),
    [storeState],
  );

  const setActiveScope = useCallback((scope: NotificationScope) => {
    activeScopeRef.current = scope;
  }, []);

  const notify = useCallback(
    (draft: NotificationDraft, scope: NotificationScope) => push(draft, scope),
    [push],
  );
  const notifyOrderReport = useCallback(
    (report: DeskOrderReport, scope: NotificationScope, symbolLabel?: string) => {
      const draft = notificationFromOrderReport(report, symbolLabel);
      if (draft) push(draft, scope);
    },
    [push],
  );
  const notifyTransfer = useCallback(
    (
      entry: Parameters<typeof notificationFromTransfer>[0],
      scope: NotificationScope,
      asset?: string,
    ) => push(notificationFromTransfer(entry, asset), scope),
    [push],
  );
  const notifyTransferResult = useCallback(
    (
      result: Parameters<typeof notificationFromTransferResult>[0],
      scope: NotificationScope,
      asset?: string,
    ) => push(notificationFromTransferResult(result, asset), scope),
    [push],
  );
  const toggleSound = useCallback(() => {
    setSoundEnabled((current) => {
      const next = !current;
      try {
        window.localStorage.setItem(SOUND_KEY, next ? "1" : "0");
      } catch {
        // local-only preference
      }
      return next;
    });
  }, []);
  const markAllRead = useCallback(
    (scope: NotificationScope) => {
      const next = markScopeRead(storeRef.current, scope);
      if (next !== storeRef.current) storeNotificationState(next);
    },
    [storeNotificationState],
  );
  const clear = useCallback(
    (scope: NotificationScope) => {
      const next = clearScope(storeRef.current, scope);
      if (next !== storeRef.current) storeNotificationState(next);
    },
    [storeNotificationState],
  );

  const value = useMemo<NotificationContextValue>(() => {
    return {
      notificationsFor,
      unreadFor,
      soundEnabled,
      toggleSound,
      markAllRead,
      clear,
      setActiveScope,
      notify,
      notifyOrderReport,
      notifyTransfer,
      notifyTransferResult,
    };
  }, [
    notificationsFor,
    unreadFor,
    soundEnabled,
    toggleSound,
    markAllRead,
    clear,
    setActiveScope,
    notify,
    notifyOrderReport,
    notifyTransfer,
    notifyTransferResult,
  ]);

  return (
    <NotificationContext.Provider value={value}>
      {children}
      <div
        className="sr-only"
        role="status"
        aria-live="polite"
        aria-atomic="true"
        data-terminal-live="notifications"
      >
        {liveAnnouncement}
      </div>
    </NotificationContext.Provider>
  );
}

export function useNotifications(): NotificationContextValue {
  const value = useContext(NotificationContext);
  if (!value) {
    throw new Error("useNotifications must be used inside NotificationProvider");
  }
  return value;
}

export type { NotificationAccount, NotificationScope };
