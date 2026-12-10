import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { MarketFeedProvider } from "./hooks/useMarketFeed";
import { watchForNewBuild } from "./lib/build";
import "./styles.css";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <MarketFeedProvider>
      <App />
    </MarketFeedProvider>
  </StrictMode>,
);

// A tab opened before a redeploy keeps the old bundle. Reload once when the
// hashed entry asset changes so client fixes reach already-open pages.
watchForNewBuild();
