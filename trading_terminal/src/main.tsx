import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { MarketFeedProvider } from "./hooks/useMarketFeed";
import { LiveTabProvider } from "./hooks/useLiveTab";
import { NotificationProvider } from "./hooks/useNotifications";
import { watchForNewBuild } from "./lib/build";
import "./styles.css";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <LiveTabProvider>
      <MarketFeedProvider>
        <NotificationProvider>
          <App />
        </NotificationProvider>
      </MarketFeedProvider>
    </LiveTabProvider>
  </StrictMode>,
);

// A tab opened before a redeploy keeps the old bundle. Reload once when the
// hashed entry asset changes so client fixes reach already-open pages.
watchForNewBuild();
