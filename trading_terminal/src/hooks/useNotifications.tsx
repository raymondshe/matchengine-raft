// Header notification centre store: order lifecycle, transfers and system
// alerts. Optional sound is a short WebAudio tone; no external assets.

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
  appendNotification,
  notificationFromOrderReport,
  notificationFromTransfer,
  notificationFromTransferResult,
  type NotificationDraft,
  type TerminalNotification,
} from "../lib/notifications";
import type {
  DeskOrderReport,
  DeskWalletTransfer,
  DeskTransferAccount,
} from "../lib/types";

const SOUND_KEY = "matchengine-terminal-notification-sound";

interface NotificationContextValue {
  notifications: TerminalNotification[];
  unread: number;
  soundEnabled: boolean;
  toggleSound: () => void;
  markAllRead: () => void;
  clear: () => void;
  notify: (draft: NotificationDraft, symbolLabel?: string) => void;
  notifyOrderReport: (report: DeskOrderReport, symbolLabel?: string) => void;
  notifyTransfer: (entry: Pick<DeskWalletTransfer, "transfer_id" | "direction" | "state" | "amount" | "reason" | "account" | "from" | "to">, asset?: string) => void;
  notifyTransferResult: (
    result: {
      transfer_id: string;
      state: string;
      amount?: string;
      message?: string;
      route?: DeskTransferAccount[];
    },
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
  const [notifications, setNotifications] = useState<TerminalNotification[]>([]);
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

  const push = useCallback((draft: NotificationDraft) => {
    counter.current += 1;
    const id = `n-${Date.now()}-${counter.current}`;
    setNotifications((current) => appendNotification(current, draft, id));
    if (draft.kind !== "system") beep(soundRef.current);
  }, []);

  const notify = useCallback((draft: NotificationDraft) => push(draft), [push]);
  const notifyOrderReport = useCallback(
    (report: DeskOrderReport, symbolLabel?: string) => {
      const draft = notificationFromOrderReport(report, symbolLabel);
      if (draft) push(draft);
    },
    [push],
  );
  const notifyTransfer = useCallback(
    (entry: Parameters<typeof notificationFromTransfer>[0], asset?: string) =>
      push(notificationFromTransfer(entry, asset)),
    [push],
  );
  const notifyTransferResult = useCallback(
    (result: Parameters<typeof notificationFromTransferResult>[0], asset?: string) =>
      push(notificationFromTransferResult(result, asset)),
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
  const markAllRead = useCallback(() => {
    setNotifications((current) =>
      current.some((item) => !item.read)
        ? current.map((item) => ({ ...item, read: true }))
        : current,
    );
  }, []);
  const clear = useCallback(() => setNotifications([]), []);

  const value = useMemo<NotificationContextValue>(() => {
    return {
      notifications,
      unread: notifications.reduce((sum, item) => sum + (item.read ? 0 : 1), 0),
      soundEnabled,
      toggleSound,
      markAllRead,
      clear,
      notify,
      notifyOrderReport,
      notifyTransfer,
      notifyTransferResult,
    };
  }, [
    notifications,
    soundEnabled,
    toggleSound,
    markAllRead,
    clear,
    notify,
    notifyOrderReport,
    notifyTransfer,
    notifyTransferResult,
  ]);

  return (
    <NotificationContext.Provider value={value}>
      {children}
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
