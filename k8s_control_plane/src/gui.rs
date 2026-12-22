//! Embedded manager GUI. One HTML file, no build step, no external assets.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use axum::http::HeaderMap;
use axum::http::HeaderName;
use axum::http::HeaderValue;
use axum::http::header;
use axum::response::{Html, IntoResponse};
use sha2::{Digest, Sha256};

const INDEX: &str = include_str!("../static/index.html");
const CSP_NONCE: &str = "__CSP_NONCE__";

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

fn nonce() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let counter = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(now.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(counter.to_le_bytes());
    let digest = hasher.finalize();
    digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Renders the GUI with a fresh script nonce and the enforced CSP.
pub(crate) fn render_index() -> (HeaderMap, String) {
    let nonce = nonce();
    let body = INDEX.replace(CSP_NONCE, &nonce);
    let csp = format!(
        "default-src 'self'; script-src 'self' 'nonce-{nonce}';          style-src 'self' 'unsafe-inline'; img-src 'self' data:;          connect-src 'self'; font-src 'self'; base-uri 'none';          form-action 'self'; frame-ancestors 'none'; object-src 'none'"
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_str(&csp).expect("CSP header"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("geolocation=(), microphone=(), camera=()"),
    );
    (headers, body)
}

pub async fn index() -> impl IntoResponse {
    let (headers, body) = render_index();
    (headers, Html(body))
}

#[cfg(test)]
mod tests {
    use super::INDEX;

    #[test]
    fn trading_terminal_view_has_a_direct_open_link() {
        assert!(INDEX.contains("id=\"tradingTerminalOpen\""));
        assert!(INDEX.contains("function syncTradingTerminalOpen()"));
        assert!(INDEX.contains("function tradingTerminalFallbackUrl()"));
        assert!(INDEX.contains("terminal.${host.slice(\"console.\".length)}"));
        assert!(INDEX.contains("host === \"127.0.0.1\""));
        assert!(INDEX.contains("${location.protocol}//${host}:8080/"));
        assert!(INDEX.contains("open terminal ↗"));
    }

    #[test]
    fn index_has_a_nonce_csp_and_no_inline_handlers() {
        let (headers, body) = super::render_index();
        let csp = headers
            .get("content-security-policy")
            .and_then(|value| value.to_str().ok())
            .expect("CSP header");
        assert!(csp.contains("script-src 'self' 'nonce-"));
        assert!(csp.contains("frame-ancestors 'none'"));
        assert!(!body.contains("__CSP_NONCE__"));
        assert!(body.contains("nonce=\""));
        assert!(!body.contains("onclick="));
        assert!(body.contains("data-action=\"open-symbol\""));
    }

    #[test]
    fn lifecycle_guards_use_the_api_error_code() {
        assert!(INDEX.contains("error.code = body.error ||"));
        assert_eq!(
            INDEX.matches("error.code === \"restart_required\"").count(),
            2,
            "both stop and start must branch on the API error code"
        );
        assert!(
            !INDEX.contains("String(error.message).includes(\"restart_required\")"),
            "the human-readable message never contains the restart_required code"
        );
    }

    #[test]
    fn rollout_progress_is_visible_and_actions_are_blocked() {
        assert!(INDEX.contains("id=\"rolloutBanner\""));
        assert!(INDEX.contains("Operator rollout in progress"));
        assert!(INDEX.contains("stopping…"));
        assert!(INDEX.contains("Operator rollout in progress; wait for the shard to settle"));
        assert!(INDEX.contains("class=\"rollout-progress\""));
        assert!(INDEX.contains("pods updated"));
        assert!(INDEX.contains("progress.percent"));
        assert!(INDEX.contains("id=\"tab-plan\""));
        assert!(INDEX.contains(">preview plan</button>"));
        assert!(INDEX.contains("The default plan uses the live observation"));
        assert!(INDEX.contains("advanced-note"));
        assert!(INDEX.contains("Apply simulated status"));
        assert!(INDEX.contains("does not change desired state"));
        assert!(INDEX.contains("id=\"releaseBanner\""));
        assert!(INDEX.contains("Release rollout blocked"));
        assert!(INDEX.contains("No pods were deleted"));
        assert!(INDEX.contains("supervisor image or resource change"));
        assert!(INDEX.contains("id=\"capacityBanner\""));
        assert!(INDEX.contains("Capacity preflight blocked"));
        assert!(INDEX.contains("Free the requested capacity"));
        assert!(INDEX.contains("id=\"upgradeBtn\""));
        assert!(INDEX.contains("Upgrade"));
        assert!(INDEX.contains("Write the target image and release"));
        assert!(INDEX.contains("upgradeShard"));
        assert!(INDEX.contains("function syncUpgradeTargets"));
        assert!(INDEX.contains("field.value === field.dataset.autoValue"));
        assert!(!INDEX.contains("$(\"targetImage\").value = detail.shard.spec.image;"));
    }

    #[test]
    fn plan_views_default_to_live_observations_with_secondary_scenarios() {
        assert!(INDEX.contains("id=\"scenario\""));
        assert!(INDEX.contains("<option value=\"live\" selected>live observation"));
        assert!(INDEX.contains("<optgroup label=\"Secondary — synthetic simulator\">"));
        assert!(INDEX.contains("id=\"planObservation\""));
        assert!(INDEX.contains("id=\"mdPlanScenario\""));
        assert!(INDEX.contains("<option value=\"live\" selected>live observation"));
        assert!(INDEX.contains("id=\"mdPlanObservation\""));
        assert!(INDEX.contains("function observationSourceBadge"));
        assert!(INDEX.contains("cluster pods + probes"));
        assert!(INDEX.contains("function shardObservationHtml"));
        assert!(INDEX.contains("function marketDataObservationHtml"));
        assert!(INDEX.contains("function epochLabel"));
        assert!(INDEX.contains("function renderDryRunInto"));
        assert!(INDEX.contains("id=\"planDiffBtn\""));
        assert!(INDEX.contains("id=\"planDiffCard\""));
        assert!(INDEX.contains("id=\"mdPlanTargetImage\""));
        assert!(INDEX.contains("id=\"mdPlanDiffBtn\""));
        assert!(INDEX.contains("id=\"mdPlanDiffCard\""));
        assert!(INDEX.contains("function runShardDryRun"));
        assert!(INDEX.contains("function runMarketDataDryRun"));
        assert!(INDEX.contains("/api/v1/dry-run"));
        assert!(INDEX.contains("if (scenario !== \"live\") params.set(\"scenario\", scenario);"));
        assert!(INDEX.contains("scenario !== \"live\""));
        assert!(INDEX.contains("Dry-run only — no CRD or Kubernetes object was modified"));
        assert!(INDEX.contains("symbols <b>${ready}/${symbols.length}</b>"));
    }

    #[test]
    fn market_data_live_view_renders_quarantines_counters_and_filtering() {
        assert!(INDEX.contains("id=\"mdLivePartialErrors\""));
        assert!(INDEX.contains("id=\"mdLiveCounters\""));
        assert!(INDEX.contains("id=\"mdLiveQuarantineList\""));
        assert!(INDEX.contains("id=\"mdLiveSearch\""));
        assert!(INDEX.contains("id=\"mdLiveFilter\""));
        assert!(INDEX.contains("id=\"mdLivePageSize\""));
        assert!(INDEX.contains("id=\"mdLivePageInfo\""));
        assert!(INDEX.contains("id=\"mdLivePrev\""));
        assert!(INDEX.contains("id=\"mdLiveNext\""));
        assert!(INDEX.contains("function formatAgeMs"));
        assert!(INDEX.contains("function quarantineAgeMs"));
        assert!(INDEX.contains("partialErrors"));
        assert!(INDEX.contains("tradable feed-ready"));
        assert!(INDEX.contains("pseudo/synthetic excluded"));
        assert!(INDEX.contains("parse errors"));
        assert!(INDEX.contains("Synthetic stream owner; excluded from tradable-symbol counts"));
        assert!(INDEX.contains("Quarantined registrations"));
        assert!(INDEX.contains("discovery?.quarantined"));
    }

    #[test]
    fn reserved_shard_drop_explains_no_workload_or_pvcs() {
        assert!(INDEX.contains(
            "Reserved shard: no workload or PVCs exist; dropping removes only the catalog record."
        ));
        assert!(INDEX.contains("\"no workloads or PVCs\""));
        assert!(INDEX.contains("reserved shard: no StatefulSet until a symbol is bound"));
    }

    #[test]
    fn leader_table_distinguishes_live_status_from_simulated_scenarios() {
        assert!(INDEX.contains("id=\"leaderHeading\""));
        assert!(INDEX.contains("observationSource"));
        assert!(INDEX.contains("live CR status"));
        assert!(INDEX.contains("simulated ·"));
        assert!(INDEX.contains("storeMode !== \"crd\""));
        assert!(INDEX.contains("entry?.leaderAddr"));
        assert!(INDEX.contains("entry?.podName"));
        assert!(!INDEX.contains("/api/v1/shards/${encodeURIComponent(selected)}?scenario="));
    }

    #[test]
    fn rollout_banner_requires_an_incomplete_rollout() {
        assert!(
            INDEX.contains("const incomplete = !progress || progress.complete !== true;"),
            "a missing rollout.complete must count as incomplete so the banner still shows"
        );
        assert!(INDEX.contains(
            "const rollout = progressing && ((packing === \"containers\" && incomplete) || (packing === \"supervisor\" && progress && !progress.complete));"
        ));
        assert!(
            !INDEX.contains("(packing === \"containers\" ||"),
            "a stale Progressing=True with complete=true must not show the banner"
        );
    }

    #[test]
    fn upgrade_targets_survive_live_refresh() {
        assert!(INDEX.contains(
            "const shardChanged = $(\"targetImage\").dataset.shard !== detail.shard.name;"
        ));
        assert!(INDEX.contains("[\"targetImage\", image]"));
        assert!(INDEX.contains("[\"wireVersion\", wire]"));
        assert!(INDEX.contains("[\"snapshotVersion\", snapshot]"));
        assert!(INDEX.contains("[\"mixedSafe\", mixed]"));
    }

    #[test]
    fn upgrade_image_picker_lists_cluster_images_and_marks_running() {
        assert!(INDEX.contains("id=\"targetImageSelect\""));
        assert!(INDEX.contains("id=\"imageHint\""));
        assert!(INDEX.contains("/api/v1/images?shard="));
        assert!(INDEX.contains("const IMAGE_REFRESH_MS = 15000;"));
        assert!(INDEX.contains("function renderImageOptions"));
        assert!(INDEX.contains("function syncImageSelect"));
        assert!(INDEX.contains("image.runningHere"));
        assert!(INDEX.contains("parts.push(\"running here\")"));
        assert!(INDEX.contains("◆ configured"));
        assert!(INDEX.contains("not cached"));
        assert!(INDEX.contains("custom reference"));
        assert!(INDEX.contains("cluster inventory:"));
        assert!(!INDEX.contains("$(\"targetImage\").dataset.autoValue = value;"));
    }

    #[test]
    fn upgrade_and_preview_plans_are_separate_tabs() {
        assert!(INDEX.contains("data-tab=\"upgrade\" title="));
        assert!(INDEX.contains(">upgrade</button>"));
        assert!(INDEX.contains("data-tab=\"plan\" title="));
        assert!(INDEX.contains(">preview plan</button>"));
        assert!(INDEX.contains("id=\"tab-upgrade\""));
        assert!(INDEX.contains("id=\"tab-plan\""));
        assert!(INDEX.contains("if (tab.dataset.tab === \"plan\") loadPlan();"));
        assert!(!INDEX.contains(">reconcile plan</button>"));
        assert!(!INDEX.contains("id=\"planDetails\""));
    }

    #[test]
    fn upgrade_tab_keeps_one_primary_action_and_collapses_the_custom_field() {
        assert!(INDEX.contains("class=\"card upgrade-card\""));
        assert!(INDEX.contains("class=\"upgrade-form\""));
        assert!(INDEX.contains("<details class=\"advanced plain\" id=\"customImageDetails\">"));
        assert!(INDEX.contains(">Custom image reference</summary>"));
        assert!(INDEX.contains("Preview the operator's reconcile steps"));
        assert!(!INDEX.contains("Preview: the plan uses"));
        assert!(INDEX.contains("function planVisible()"));
        assert!(INDEX.contains("if (planVisible()) await loadPlan();"));
        assert!(INDEX.contains("$(\"customImageDetails\").open = true;"));
    }

    #[test]
    fn backup_tab_shows_published_status_and_signed_drill() {
        assert!(INDEX.contains("data-tab=\"backup\""));
        assert!(INDEX.contains("id=\"tab-backup\""));
        assert!(INDEX.contains("id=\"backupCards\""));
        assert!(INDEX.contains("id=\"backupRefresh\""));
        assert!(INDEX.contains("/api/v1/backup-status?shard="));
        assert!(INDEX.contains("function renderBackupStatus"));
        assert!(INDEX.contains("not-configured"));
        assert!(INDEX.contains("status.status === \"not-configured\" ? \"\" : \"bad\""));
        assert!(INDEX.contains("Newest signed drill"));
        assert!(INDEX.contains("deploy/backup.yaml"));
        assert!(INDEX.contains("backupTabVisible"));
    }

    #[test]
    fn market_data_is_top_level_with_terminal_and_fast_subtabs() {
        assert!(INDEX.contains("data-view=\"engine\""));
        assert!(INDEX.contains("data-view=\"marketdata\""));
        assert!(!INDEX.contains("data-view=\"marketdata-terminal\""));
        assert!(!INDEX.contains("data-view=\"marketdata-fast\""));
        assert!(INDEX.contains(">market data</button>"));
        assert!(INDEX.contains("data-md-tab=\"terminal\""));
        assert!(INDEX.contains("data-md-tab=\"fast\""));
        assert!(INDEX.contains(">terminal market data</button>"));
        assert!(INDEX.contains(">fast market data</button>"));
        assert!(INDEX.contains("id=\"engineView\""));
        assert!(INDEX.contains("id=\"marketDataView\""));
        assert!(INDEX.contains("id=\"marketDataTerminalPanel\""));
        assert!(INDEX.contains("id=\"marketDataFastPanel\""));
        assert!(INDEX.contains("id=\"marketDataLivePanel\""));
        assert!(INDEX.contains("data-md-tab=\"live\""));
        assert!(INDEX.contains("mdLiveService"));
        assert!(INDEX.contains("mdEditDiscovery"));
        assert!(INDEX.contains("id=\"terminalMarketDataCards\""));
        assert!(INDEX.contains("id=\"fastMarketDataCards\""));
        assert!(INDEX.contains("id=\"terminalMarketDataRows\""));
        assert!(INDEX.contains("id=\"fastMarketDataRows\""));
        assert!(INDEX.contains("id=\"marketDataRefresh\""));
        assert!(!INDEX.contains("id=\"terminalMarketDataView\""));
        assert!(!INDEX.contains("id=\"fastMarketDataView\""));
        assert!(!INDEX.contains("data-tab=\"marketdata\""));
        assert!(INDEX.contains("function setView"));
        assert!(INDEX.contains("function setMarketDataTab"));
        assert!(INDEX.contains("function marketDataTabFromView"));
        assert!(INDEX.contains("function loadMarketData"));
        assert!(INDEX.contains("function renderMarketData"));
        assert!(INDEX.contains("function renderMarketDataTable"));
        assert!(INDEX.contains("function renderMarketDataCards"));
        assert!(INDEX.contains("/api/v1/market-data-services"));
        assert!(INDEX.contains("/manifests"));
        assert!(INDEX.contains("lastFrameAgeMs"));
        assert!(INDEX.contains("subscribers"));
        assert!(INDEX.contains("wsPaths"));
        assert!(INDEX.contains("/stream?streams=..."));
        assert!(INDEX.contains("sourceShards"));
        assert!(INDEX.contains("spec.autoscaling?.minReplicas"));
        assert!(INDEX.contains("isMarketDataView"));
        assert!(INDEX.contains("currentView === \"marketdata\""));
        assert!(INDEX.contains("marketdata-terminal"));
        assert!(INDEX.contains("marketdata-fast"));
    }

    #[test]
    fn market_data_create_edit_scale_plan_and_rollback_controls_exist() {
        // Create/edit and scale entry points.
        assert!(INDEX.contains("id=\"newMarketDataBtn\""));
        assert!(INDEX.contains("id=\"marketDataEditModal\""));
        assert!(INDEX.contains("id=\"marketDataEditForm\""));
        assert!(INDEX.contains("id=\"mdEditName\""));
        assert!(INDEX.contains("id=\"mdEditCell\""));
        assert!(INDEX.contains("id=\"mdEditJson\""));
        assert!(INDEX.contains("function openMarketDataEdit"));
        assert!(INDEX.contains("function submitMarketDataEdit"));
        assert!(INDEX.contains("id=\"marketDataScaleModal\""));
        assert!(INDEX.contains("id=\"mdScaleReplicas\""));
        assert!(INDEX.contains("function submitMarketDataScale"));
        assert!(INDEX.contains("data-md-edit="));
        assert!(INDEX.contains("data-md-scale="));
        assert!(INDEX.contains("previousImage"));
        assert!(INDEX.contains("function rollbackMarketData"));
        assert!(INDEX.contains("/rollback"));

        // Read-only preview plan.
        assert!(INDEX.contains("data-md-tab=\"plan\""));
        assert!(INDEX.contains("id=\"marketDataPlanPanel\""));
        assert!(INDEX.contains("id=\"mdPlanService\""));
        assert!(INDEX.contains("id=\"mdPlanScenario\""));
        assert!(INDEX.contains("id=\"mdPlanSteps\""));
        assert!(INDEX.contains("function loadMarketDataPlan"));
        assert!(INDEX.contains("function renderMarketDataPlan"));
        assert!(
            INDEX
                .contains("/api/v1/market-data-services/${encodeURIComponent(name)}/plan${suffix}")
        );
        assert!(INDEX.contains("if (scenario !== \"live\") params.set(\"scenario\", scenario);"));
        assert!(INDEX.contains("marketdata-plan"));
    }

    #[test]
    fn order_system_view_lists_user_shards_and_targets() {
        assert!(INDEX.contains("data-view=\"ordersystem\""));
        assert!(INDEX.contains(">order systems</button>"));
        assert!(INDEX.contains("id=\"orderSystemView\""));
        assert!(INDEX.contains("id=\"orderSystemCards\""));
        assert!(INDEX.contains("id=\"orderSystemRows\""));
        assert!(INDEX.contains("id=\"orderSystemRefresh\""));
        assert!(INDEX.contains("function loadOrderSystems"));
        assert!(INDEX.contains("function renderOrderSystems"));
        assert!(INDEX.contains("/api/v1/order-systems"));
        assert!(INDEX.contains("User-ID shards"));
        assert!(INDEX.contains("Engine targets"));
        assert!(INDEX.contains("currentView === \"ordersystem\""));
        assert!(!INDEX.contains("orderTicketForm"));
        assert!(!INDEX.contains("submitOrderTicket"));
        assert!(!INDEX.contains("/shards/${encodeURIComponent(selection.shard.name)}/orders"));
        assert!(INDEX.contains("function orderSystemWebuiUrl"));
        assert!(INDEX.contains("/demo/"));
        assert!(INDEX.contains("<th>Order desk</th>"));
        assert!(INDEX.contains("Demo order desk"));
        assert!(INDEX.contains("market-table order-system-table"));
        assert!(INDEX.contains(".order-system-table th:nth-child(3)"));
        assert!(INDEX.contains(".service-image"));
        assert!(INDEX.contains("order-target-list"));
        assert!(INDEX.contains("more of ${systemTargets.length}"));
        assert!(INDEX.contains("the manager does not proxy"));
        assert!(INDEX.contains("data-order-upgrade="));
        assert!(INDEX.contains("function upgradeOrderSystem"));
        assert!(INDEX.contains("id=\"orderSystemUpgradeModal\""));
        assert!(INDEX.contains("id=\"osUpgradeImageSelect\""));
        assert!(INDEX.contains("/api/v1/images?orderSystem="));
        assert!(INDEX.contains("/upgrade`"));
        assert!(INDEX.contains("hpa ${esc(minReplicas)}"));
        assert!(INDEX.contains("hpa now ${esc(status.hpa.currentReplicas"));
        assert!(INDEX.contains("pdb ${status.pdb.maxUnavailable"));
        assert!(INDEX.contains("ScalingLimited"));
        assert!(INDEX.contains("DisruptionAllowed"));
        assert!(INDEX.contains("hpa: ${esc(hpaWarnings.join"));
        assert!(INDEX.contains("pdb: ${esc(pdbWarnings.join"));
        assert!(INDEX.contains("function renderOrderSystemOptions"));
        assert!(INDEX.contains("resolvedOptions"));
        assert!(INDEX.contains("optionsDiscovery"));
        assert!(INDEX.contains("options contracts"));
        assert!(INDEX.contains("optionsListenKeyBucket"));
        assert!(INDEX.contains("optionExpiryCode"));
        assert!(INDEX.contains("order-options-block"));
    }

    #[test]
    fn perp_view_lists_markets_workers_and_bridge() {
        assert!(INDEX.contains("data-view=\"perp\""));
        assert!(INDEX.contains("id=\"perpView\""));
        assert!(INDEX.contains("function loadPerpLedgerServices"));
        assert!(INDEX.contains("function renderPerpLedgerServices"));
        assert!(INDEX.contains("/api/v1/perp-ledger-services"));
        assert!(INDEX.contains("function upgradePerpLedgerService"));
        assert!(INDEX.contains("spotLedger"));
        assert!(INDEX.contains("bridges"));
        assert!(
            INDEX.contains(
                "/api/v1/perp-ledger-services/${encodeURIComponent(service.name)}/console/"
            )
        );
        assert!(INDEX.contains(">web ui</a>"));
        // The market list needs the wide per-table column layout.
        assert!(INDEX.contains("perp-ledger-table"));
        assert!(INDEX.contains("ledger-market-row"));
    }

    #[test]
    fn options_view_lists_contracts_workers_and_actions() {
        assert!(INDEX.contains("data-view=\"options\""));
        assert!(INDEX.contains("id=\"optionsView\""));
        assert!(INDEX.contains("function loadOptionLedgerServices"));
        assert!(INDEX.contains("function renderOptionLedgerServices"));
        assert!(INDEX.contains("/api/v1/option-ledger-services"));
        assert!(INDEX.contains("function upgradeOptionLedgerService"));
        assert!(INDEX.contains("function scaleOptionLedgerService"));
        assert!(INDEX.contains("function rollbackOptionLedgerService"));
        assert!(INDEX.contains("expiry"));
        assert!(INDEX.contains("risk"));
        assert!(INDEX.contains(
            "/api/v1/option-ledger-services/${encodeURIComponent(service.name)}/console/"
        ));
        assert!(INDEX.contains(">web ui</a>"));
        // The section router must select the options view and its hash. A
        // missing branch silently falls back to the matching-engine view.
        assert!(INDEX.contains("view === \"options\""));
        assert!(INDEX.contains("currentView === \"options\""));
        assert!(INDEX.contains("#options"));
        // The options contract list needs its own wide column.
        assert!(INDEX.contains("option-ledger-table"));
        assert!(INDEX.contains("option-contract-row"));
    }

    #[test]
    fn option_symbols_use_the_public_label_convention() {
        assert!(INDEX.contains("function symbolLabel(symbol)"));
        assert!(INDEX.contains("catalog?.symbolLabels?.[symbol]"));
        assert!(INDEX.contains("esc(symbolLabel(deployment.spec.symbolRef))"));
        assert!(INDEX.contains("esc(symbolLabel(row.symbol))"));
        assert!(INDEX.contains("esc(symbolLabel(target.symbol))"));
        assert!(INDEX.contains("String(contract.series || \"\").toUpperCase()"));
        assert!(INDEX.contains("symbols.map(symbolLabel)"));
        assert!(INDEX.contains(".symbol-cell { white-space: nowrap; }"));
        assert!(INDEX.contains("symbolLabel(symbol.symbol)"));
        assert!(INDEX.contains("symbolLabel(market.symbol)"));
    }

    #[test]
    fn ledger_view_lists_voters_targets_and_actions() {
        assert!(INDEX.contains("data-view=\"ledger\""));
        // The view id stays `ledger` for `#ledger` links; the label names the
        // spot ledger because the perp and options ledgers have their own tabs.
        assert!(INDEX.contains(">spots</button>"));
        assert!(INDEX.contains("Spot ledger services"));
        assert!(INDEX.contains("id=\"ledgerView\""));
        assert!(INDEX.contains("id=\"ledgerRefresh\""));
        assert!(INDEX.contains("id=\"ledgerRows\""));
        assert!(INDEX.contains("loadLedgerServices"));
        assert!(!INDEX.contains("scaleLedgerService"));
        assert!(INDEX.contains("upgradeLedgerService"));
        assert!(INDEX.contains("/api/v1/ledger-services/"));
        assert!(
            INDEX.contains("/api/v1/ledger-services/${encodeURIComponent(service.name)}/console/")
        );
        assert!(INDEX.contains(">web ui</a>"));
        // Engine targets get a wide, block-per-target cell.
        assert!(INDEX.contains("ledger-table"));
        assert!(INDEX.contains("ledger-target-row"));
    }

    #[test]
    fn trading_terminal_view_links_to_the_webui_without_an_order_ticket() {
        // Fourth top-level view and its panel.
        assert!(INDEX.contains("data-view=\"tradingterminal\""));
        assert!(INDEX.contains(">trading terminal</button>"));
        assert!(INDEX.contains("id=\"tradingTerminalView\""));
        assert!(INDEX.contains("id=\"tradingTerminalCards\""));
        assert!(INDEX.contains("id=\"tradingTerminalRows\""));
        assert!(INDEX.contains("id=\"tradingTerminalRefresh\""));
        // State, loaders and the table renderer.
        assert!(INDEX.contains("let tradingTerminalItems = [];"));
        assert!(INDEX.contains("function loadTradingTerminals"));
        assert!(INDEX.contains("function renderTradingTerminals"));
        assert!(INDEX.contains("function tradingTerminalWebuiUrl"));
        assert!(INDEX.contains("/api/v1/trading-terminals"));
        assert!(INDEX.contains("data-terminal-upgrade="));
        assert!(INDEX.contains("/manifests"));
        assert!(INDEX.contains("Proxied upstreams"));
        assert!(INDEX.contains("Trading terminal</a>"));
        assert!(INDEX.contains("Shared terminal"));
        assert!(INDEX.contains("Open trading terminal ↗"));
        assert!(INDEX.contains("/md/*"));
        assert!(INDEX.contains("/demo/api/*"));
        // View switching, hash boot mapping and live refresh.
        assert!(INDEX.contains("currentView === \"tradingterminal\""));
        assert!(INDEX.contains("view === \"tradingterminal\""));
        assert!(INDEX.contains("location.hash === \"#tradingterminal\""));
        assert!(INDEX.contains("requestedView === \"tradingterminal\""));
        assert!(INDEX.contains("if (currentView === \"tradingterminal\" && liveTicks % 3 === 0) await loadTradingTerminals();"));
        // Stateless image roll via the scoped image inventory.
        assert!(INDEX.contains("id=\"tradingTerminalUpgradeModal\""));
        assert!(INDEX.contains("id=\"ttUpgradeImageSelect\""));
        assert!(INDEX.contains("function upgradeTradingTerminal"));
        assert!(INDEX.contains("function submitTradingTerminalUpgrade"));
        assert!(INDEX.contains("/api/v1/images?tradingTerminal="));
        assert!(INDEX.contains("maxUnavailable: 0"));
        // The GUI only links to the terminal WebUI; order entry stays in the terminal/BFF.
        assert!(!INDEX.contains("/write"));
        assert!(!INDEX.contains("orderTicketForm"));
        assert!(!INDEX.contains("submitOrderTicket"));
        assert!(!INDEX.contains("fetch(\"/api/v1/shards/"));
    }

    #[test]
    fn market_data_upgrade_uses_the_stateless_rolling_action() {
        assert!(INDEX.contains("id=\"marketDataUpgradeModal\""));
        assert!(INDEX.contains("id=\"marketDataUpgradeForm\""));
        assert!(INDEX.contains("id=\"mdUpgradeImageSelect\""));
        assert!(INDEX.contains("id=\"mdUpgradeWire\""));
        assert!(INDEX.contains("id=\"mdUpgradeSnapshot\""));
        assert!(INDEX.contains("data-md-upgrade="));
        assert!(INDEX.contains("function openMarketDataUpgrade"));
        assert!(INDEX.contains("function submitMarketDataUpgrade"));
        assert!(INDEX.contains("/api/v1/images?marketDataService="));
        assert!(INDEX.contains("encodeURIComponent(name)}/upgrade`"));
        assert!(INDEX.contains("marketDataUpgradeName"));
        assert!(INDEX.contains("operator rolling"));
        assert!(INDEX.contains("sourceShards?.length"));
        assert!(INDEX.contains("maxUnavailable: 0"));
    }

    #[test]
    fn live_refresh_updates_the_catalog_and_pauses_for_modals() {
        assert!(INDEX.contains("id=\"liveState\""));
        assert!(INDEX.contains("const LIVE_REFRESH_MS = 2000;"));
        assert!(INDEX.contains("setInterval(refreshLive, LIVE_REFRESH_MS)"));
        assert!(INDEX.contains("document.querySelector(\".modal.open\")"));
        assert!(INDEX.contains("document.visibilityState !== \"visible\""));
    }

    #[test]
    fn audit_view_has_filters_pagination_export_and_diff_details() {
        assert!(INDEX.contains("data-view=\"audit\""));
        assert!(INDEX.contains("id=\"auditView\""));
        assert!(INDEX.contains("id=\"auditAllBtn\""));
        assert!(INDEX.contains("id=\"auditFilterForm\""));
        for id in [
            "auditActor",
            "auditAction",
            "auditTarget",
            "auditRequest",
            "auditOperation",
            "auditApproval",
            "auditQ",
            "auditFrom",
            "auditTo",
            "auditLimit",
            "auditPrev",
            "auditNext",
            "auditPageInfo",
            "auditSummary",
            "auditRows",
            "auditExportCsv",
            "auditExportJsonl",
            "auditExportJson",
        ] {
            assert!(INDEX.contains(&format!("id=\"{id}\"")), "missing {id}");
        }
        assert!(INDEX.contains("function loadAuditPage()"));
        assert!(INDEX.contains("function applyAuditFilters()"));
        assert!(INDEX.contains("function resetAuditFilters()"));
        assert!(INDEX.contains("function updateAuditExportLinks()"));
        assert!(INDEX.contains("/api/v1/audit/export?"));
        assert!(INDEX.contains("JSON.stringify({ before: entry.before"));
        assert!(INDEX.contains("requestId"));
        assert!(INDEX.contains("operationId"));
        assert!(INDEX.contains("approvalId"));
        assert!(INDEX.contains("view === \"audit\""));
        assert!(INDEX.contains("location.hash === \"#audit\""));
        assert!(INDEX.contains("currentView === \"audit\""));
        assert!(INDEX.contains("durable JSONL log"));
    }

    #[test]
    fn guarded_action_modal_replaces_native_dialogs_and_covers_ledgers() {
        assert!(INDEX.contains("id=\"guardModal\""));
        for id in [
            "guardForm",
            "guardTitle",
            "guardIntro",
            "guardTarget",
            "guardAction",
            "guardImpact",
            "guardDiff",
            "guardWarning",
            "guardFields",
            "guardReason",
            "guardApproval",
            "guardConfirmName",
            "guardConfirmInput",
            "guardStatus",
            "guardSubmit",
            "adoptDisabled",
        ] {
            assert!(INDEX.contains(&format!("id=\"{id}\"")), "missing {id}");
        }
        assert!(INDEX.contains("function openGuardedAction("));
        assert!(INDEX.contains("function submitGuardedAction("));
        assert!(INDEX.contains("function guardedAuditHeaders("));
        assert!(INDEX.contains("function updateGuardSubmit("));
        assert!(!INDEX.contains("window.prompt("));
        assert!(!INDEX.contains("window.confirm("));
        assert!(!INDEX.contains("= confirm("));
        assert!(INDEX.contains("x-audit-reason"));
        assert!(INDEX.contains("x-approval-id"));
        assert!(INDEX.contains("function syncSimulateAvailability()"));
        assert!(INDEX.contains("simulate_live_mode"));
        assert!(INDEX.contains("function openLedgerUpgrade("));
        assert!(INDEX.contains("function openLedgerRollback("));
        assert!(INDEX.contains("function openOptionLedgerDelete("));
        assert!(INDEX.contains("function toggleOptionLedgerPaused("));
        assert!(INDEX.contains("function rollbackTradingTerminal("));
        assert!(INDEX.contains("guardImageSelect"));
        assert!(INDEX.contains("guardReleaseWire"));
        assert!(INDEX.contains("guardAckBackup"));
        assert!(INDEX.contains("acknowledgeBackup"));
        assert!(INDEX.contains("data-ledger-rollback"));
        assert!(INDEX.contains("data-perp-rollback"));
        assert!(INDEX.contains("data-option-pause"));
        assert!(INDEX.contains("data-option-delete"));
        assert!(INDEX.contains("data-terminal-rollback"));
        assert!(INDEX.contains("/rollback"));
        assert!(INDEX.contains("Pause order system"));
        assert!(INDEX.contains("scale stateless order shards to zero"));
        assert!(INDEX.contains("rollbackTradingTerminal"));
        assert!(INDEX.contains("/rollback"));
        assert!(INDEX.contains("rollbackLedgerService"));
        assert!(INDEX.contains("rollbackPerpLedgerService"));
    }

    #[test]
    fn ledger_backup_visibility_and_quickstart_warning() {
        assert!(INDEX.contains("id=\"backupModal\""));
        for id in [
            "backupModalTitle",
            "backupModalSummary",
            "backupModalCards",
            "backupModalDetails",
        ] {
            assert!(INDEX.contains(&format!("id=\"{id}\"")), "missing {id}");
        }
        assert!(INDEX.contains("/api/v1/backup-status?kind="));
        assert!(INDEX.contains("function ensureBackupStatuses("));
        assert!(INDEX.contains("function backupCellHtml("));
        assert!(INDEX.contains("function backupRunbookHtml("));
        assert!(INDEX.contains("function openBackupStatus("));
        assert!(INDEX.contains("data-backup-kind"));
        assert!(INDEX.matches("<th>Backup</th>").count() >= 3);
        assert!(INDEX.contains("ensureBackupStatuses(\"ledger\""));
        assert!(INDEX.contains("ensureBackupStatuses(\"perp-ledger\""));
        assert!(INDEX.contains("ensureBackupStatuses(\"option-ledger\""));
        assert!(INDEX.contains("No verified backup or restore drill is published for this target"));
        assert!(INDEX.contains("The quickstart overlay ships without scheduled backup Jobs"));
        assert!(INDEX.contains("/api/v1/backup/runbook"));
        assert!(INDEX.contains("/api/v1/backup/runbook?doc=recovery"));
        assert!(INDEX.contains("k8s-control-plane backup"));
        assert!(INDEX.contains("backup-verify --input"));
        assert!(INDEX.contains("restore --input"));
        assert!(INDEX.contains("backup-status --bundle-dir"));
        assert!(INDEX.contains("BACKUP_KIND"));
    }

    #[test]
    fn control_plane_p2_observability_scaling_and_lifecycle_ui() {
        // #61j field-level expandable issues.
        assert!(INDEX.contains("details class=\"issue"));
        assert!(INDEX.contains("issue.field"));
        assert!(INDEX.contains("function issueHtml("));
        // #61k options live refresh and quickstart order-desk front door hint.
        assert!(INDEX.contains("currentView === \"options\" && liveTicks % 3 === 0"));
        assert!(INDEX.contains("function orderDeskFallbackUrl("));
        assert!(INDEX.contains("quickstart front door"));
        assert!(INDEX.contains("18081/demo/"));
        // #61l server-side contract explorer, conditions/chain, cache, search palette.
        assert!(INDEX.contains("optionContractsView"));
        assert!(INDEX.contains("/contracts?"));
        assert!(INDEX.contains("function renderOptionChain("));
        assert!(INDEX.contains("function renderConditions("));
        assert!(INDEX.contains("function setHtmlIfChanged("));
        assert!(INDEX.contains("function openSearchPalette("));
        assert!(INDEX.contains("/api/v1/search?q="));
        assert!(INDEX.contains("searchPaletteModal"));
        assert!(!INDEX.contains("discovery ${status.discoveryReady"));
        // #61m health/readiness, validation drawer, conditions and log views.
        assert!(INDEX.contains("id=\"healthBadge\""));
        assert!(INDEX.contains("function openHealthModal("));
        assert!(INDEX.contains("function openValidationModal("));
        assert!(INDEX.contains("function openPodLogs("));
        assert!(INDEX.contains("statusConditions"));
        assert!(INDEX.contains("observedGeneration"));
        assert!(INDEX.contains("/api/v1/logs?"));
        // #61o guarded CR JSON editor and delete actions for every service family.
        assert!(INDEX.contains("id=\"crEditorModal\""));
        assert!(INDEX.contains("const CR_FAMILIES = {"));
        assert!(INDEX.contains("function openCrEditor("));
        assert!(INDEX.contains("function previewCrEditorDiff("));
        assert!(INDEX.contains("function openResourceDelete("));
        assert!(INDEX.contains("newOrderSystemBtn"));
        assert!(INDEX.contains("newLedgerBtn"));
        assert!(INDEX.contains("newPerpBtn"));
        assert!(INDEX.contains("newOptionLedgerBtn"));
        assert!(INDEX.contains("newTradingTerminalBtn"));
        assert!(INDEX.contains("editShardBtn"));
        assert!(INDEX.contains("data-md-delete"));
        assert!(INDEX.contains("data-order-delete"));
        assert!(INDEX.contains("data-ledger-delete"));
        assert!(INDEX.contains("data-perp-delete"));
        assert!(INDEX.contains("data-terminal-delete"));
        assert!(INDEX.contains("data-option-cr"));
    }

    #[test]
    fn delivery_view_lists_cells_contracts_workers_and_actions() {
        assert!(INDEX.contains("data-view=\"delivery\""));
        assert!(INDEX.contains(">delivery</button>"));
        assert!(INDEX.contains("id=\"deliveryView\""));
        assert!(INDEX.contains("id=\"deliveryCards\""));
        assert!(INDEX.contains("id=\"deliveryRows\""));
        assert!(INDEX.contains("id=\"deliveryRefresh\""));
        assert!(INDEX.contains("id=\"newDeliveryLedgerBtn\""));
        assert!(INDEX.contains("let deliveryItems = [];"));
        assert!(INDEX.contains("function loadDeliveryLedgerServices"));
        assert!(INDEX.contains("function renderDeliveryLedgerServices"));
        assert!(INDEX.contains("function deliveryContractRows"));
        assert!(INDEX.contains("function deliveryWorkersSummary"));
        assert!(INDEX.contains("/api/v1/delivery-ledger-services"));
        assert!(INDEX.contains("function upgradeDeliveryLedgerService"));
        assert!(INDEX.contains("function rollbackDeliveryLedgerService"));
        assert!(INDEX.contains("function toggleDeliveryLedgerPaused"));
        assert!(INDEX.contains("function openDeliveryLedgerDelete"));
        assert!(INDEX.contains("data-delivery-upgrade="));
        assert!(INDEX.contains("data-delivery-rollback="));
        assert!(INDEX.contains("data-delivery-pause="));
        assert!(INDEX.contains("data-delivery-cr="));
        assert!(INDEX.contains("data-delivery-delete="));
        assert!(INDEX.contains(
            "/api/v1/delivery-ledger-services/${encodeURIComponent(service.name)}/manifests"
        ));
        assert!(INDEX.contains(
            "/api/v1/delivery-ledger-services/${encodeURIComponent(service.name)}/console/"
        ));
        assert!(INDEX.contains("deliveryLedger: {"));
        assert!(INDEX.contains("deliveryLedgerService"));
        assert!(INDEX.contains("currentView === \"delivery\""));
        assert!(INDEX.contains("view === \"delivery\""));
        assert!(INDEX.contains("location.hash === \"#delivery\""));
        assert!(INDEX.contains("requestedView === \"delivery\""));
        assert!(INDEX.contains(
            "if (currentView === \"delivery\" && liveTicks % 3 === 0) await loadDeliveryLedgerServices();"
        ));
        assert!(INDEX.contains("delivery-ledger-table"));
        assert!(INDEX.contains("backup kind pending"));
        assert!(INDEX.contains("target.deliveryDisplayAlias"));
        assert!(INDEX.contains("target.deliveryExpiryTs"));
        assert!(INDEX.contains("target.deliveryLedgerAddr"));
        assert!(INDEX.contains("target.deliveryMarkAddr"));
        assert!(INDEX.contains("esc(symbolLabel(target.symbol))"));
    }
}
