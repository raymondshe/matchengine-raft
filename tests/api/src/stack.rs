//! Deterministic fixture profile, run-scoped users, settings and ledger seeding.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::assertions::{Failure, TestResult, poll_until};
use crate::client::{Client, EapiCredentials};

#[derive(Debug, Clone, Deserialize)]
pub struct SeedProfile {
    pub namespace: String,
    pub pod: String,
    #[serde(default)]
    pub container: String,
    pub ledger_addr: String,
    pub user_block_size: usize,
    pub users_per_run: usize,
    pub asset_order: Vec<String>,
    pub balances: BTreeMap<String, String>,
}

fn default_ledger_target() -> u64 {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClosedSpotProfile {
    pub symbol: String,
    pub target: String,
    pub target_id: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub fee_asset_policy: String,
    pub price_tick: String,
    pub price_decimals: u8,
    pub quantity_step: String,
    pub quantity_decimals: u8,
    pub quote_decimals: u8,
    pub trading_status: String,
    pub exchange_status: String,
    pub market_hours: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpotProfile {
    pub symbol: String,
    pub target: String,
    pub target_id: String,
    #[serde(default = "default_ledger_target")]
    pub ledger_target: u64,
    pub base_asset: String,
    pub quote_asset: String,
    pub base_class: String,
    pub quote_class: String,
    pub fee_asset_policy: String,
    pub price_tick: String,
    pub price_decimals: u8,
    pub quantity_step: String,
    pub quantity_decimals: u8,
    pub quote_decimals: u8,
    pub maker_fee_rate: String,
    pub taker_fee_rate: String,
    pub order_types: Vec<String>,
    pub iceberg_allowed: bool,
    pub quote_order_qty_market_allowed: bool,
    pub cancel_replace_allowed: bool,
    pub closed_symbol: ClosedSpotProfile,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PerpProfile {
    pub symbol: String,
    pub target: String,
    pub target_id: String,
    pub pair: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub margin_asset: String,
    pub price_tick: String,
    pub price_decimals: u8,
    pub quantity_step: String,
    pub quantity_decimals: u8,
    pub quote_decimals: u8,
    pub max_leverage: u32,
    pub default_test_leverage: u32,
    pub maker_fee_rate: String,
    pub taker_fee_rate: String,
    pub time_in_force: Vec<String>,
    pub advertised_order_types: Vec<String>,
    pub accepted_compat_order_types: Vec<String>,
    pub price_band_bps: u64,
    pub mark_max_age_ms: u64,
    pub secondary_symbol: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeliveryProfile {
    pub symbol: String,
    pub target: String,
    pub target_id: String,
    pub contract: u64,
    pub contract_type: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub fee_asset_policy: String,
    pub price_tick: String,
    pub price_decimals: u8,
    pub quantity_step: String,
    pub quantity_decimals: u8,
    pub quote_decimals: u8,
    pub multiplier: String,
    pub max_leverage: u32,
    pub maker_fee_rate: String,
    pub taker_fee_rate: String,
    pub settlement_fee_rate: String,
    pub price_band_bps: u64,
    pub mark_max_age_ms: u64,
    pub expired_symbol: String,
    pub expired_target: String,
    pub expired_contract: u64,
    pub expired_status: String,
    pub secondary_symbol: String,
    pub secondary_expired_symbol: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OptionsProfile {
    pub symbol: String,
    pub target: String,
    pub target_id: String,
    pub underlying: String,
    pub underlying_code: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub settlement_asset: String,
    pub right: String,
    pub side: String,
    pub strike: String,
    pub multiplier: String,
    pub price_tick: String,
    pub price_decimals: u8,
    pub quantity_step: String,
    pub quantity_decimals: u8,
    pub quote_decimals: u8,
    pub maker_fee_rate: String,
    pub taker_fee_rate: String,
    pub max_leverage: u32,
    pub contract_id: u64,
    pub expiry_ts: u64,
    pub settlement_ts: u64,
    pub cutoff_ts: u64,
    pub chain_revision: u64,
    pub depth_limits: Vec<u64>,
    pub put_symbol: String,
    pub other_strike_symbol: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SymbolsProfile {
    pub spot: SpotProfile,
    pub perp: PerpProfile,
    pub delivery: DeliveryProfile,
    pub options: OptionsProfile,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RateLimitsProfile {
    pub weight_limit_1m: u64,
    pub order_limit_10s: u64,
    pub order_limit_1m: u64,
    pub weight_probe_symbol: String,
    pub weight_probe_endpoint: String,
    pub weight_probe_weight: u64,
    pub order_probe_endpoint: String,
    pub order_probe_weight: u64,
    pub retry_after_seconds: String,
    pub retry_after_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OptionsAuthProfile {
    pub api_key_env: String,
    pub api_secret_env: String,
    pub allow_user_id_fallback: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TimingProfile {
    pub order_timeout_seconds: f64,
    pub transfer_timeout_seconds: f64,
    pub poll_interval_seconds: f64,
    pub terminal_timeout_seconds: f64,
}

impl TimingProfile {
    pub fn order_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.order_timeout_seconds.max(0.0))
    }
    pub fn transfer_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.transfer_timeout_seconds.max(0.0))
    }
    pub fn terminal_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.terminal_timeout_seconds.max(0.0))
    }
    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs_f64(self.poll_interval_seconds.max(0.0))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct KnownGapsProfile {
    pub extractor_errors_plain_text: bool,
    pub unknown_route_empty_404: bool,
    pub unknown_query_parameters_ignored: bool,
    pub oversized_client_id_accepted: bool,
    pub kline_history_requires_market_data: bool,
    pub perp_advertises_unaccepted_order_types: bool,
    pub options_index_requires_api_underlying: bool,
    pub options_depth_limit_subset: bool,
    pub options_private_auth_unconfigured_on_quickstart: bool,
    pub options_native_stp_field_absent: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Profile {
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default_base_url: String,
    #[serde(default)]
    pub fixed_user: Option<u64>,
    pub seed: SeedProfile,
    pub user_slots: BTreeMap<String, usize>,
    pub symbols: SymbolsProfile,
    pub rate_limits: RateLimitsProfile,
    pub options_auth: OptionsAuthProfile,
    pub timing: TimingProfile,
    pub known_gaps: KnownGapsProfile,
    #[serde(default)]
    pub internal_leak_patterns: Vec<String>,
}

pub fn default_repo_root() -> PathBuf {
    crate::routes::default_repo_root()
}

pub fn load_profile(path: &Path) -> TestResult<Profile> {
    let text = fs::read_to_string(path)
        .map_err(|error| Failure::new(format!("read profile {}: {error}", path.display())))?;
    let profile: Profile = serde_json::from_str(&text)
        .map_err(|error| Failure::new(format!("parse profile {}: {error}", path.display())))?;
    if profile.schema_version != 1 {
        return Err(Failure::new(format!(
            "unsupported profile schema_version {}",
            profile.schema_version
        )));
    }
    for key in ["name", "seed", "symbols", "user_slots", "rate_limits"] {
        let present = match key {
            "name" => !profile.name.is_empty(),
            "seed" => profile.seed.users_per_run > 0 && profile.seed.user_block_size > 0,
            "symbols" => !profile.symbols.spot.symbol.is_empty(),
            "user_slots" => !profile.user_slots.is_empty(),
            "rate_limits" => profile.rate_limits.weight_limit_1m > 0,
            _ => false,
        };
        if !present {
            return Err(Failure::new(format!("profile missing or invalid {key}")));
        }
    }
    Ok(profile)
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub base_url: String,
    pub repo_root: PathBuf,
    pub profile_path: PathBuf,
    pub manifest_path: PathBuf,
    pub namespace: String,
    pub ledger_pod: String,
    pub ledger_container: String,
    pub ledger_addr: String,
    pub seed_mode: String,
    pub run_id: String,
    pub user_base: u64,
    pub fixed_user: Option<u64>,
    pub timeout: Duration,
    pub require_seed: bool,
}

pub fn parse_bool_env(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub fn generate_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{}", nanos, std::process::id())
}

pub fn compute_user_base(run_id: &str, block_size: usize) -> TestResult<u64> {
    if block_size == 0 {
        return Err(Failure::new("block_size must be positive"));
    }
    let digest = Sha256::digest(run_id.as_bytes());
    let slot = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) as u64 % 20_000_000;
    Ok(1_000_000 + slot * block_size as u64)
}

pub fn sanitize_client_id(value: &str, limit: usize) -> String {
    if limit < 14 {
        return value
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-') {
                    ch
                } else {
                    '-'
                }
            })
            .take(limit)
            .collect();
    }
    let safe: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if safe.len() <= limit {
        return safe;
    }
    let digest = hex::encode(Sha256::digest(value.as_bytes()));
    format!("{}-{}", &safe[..limit - 13], &digest[..12])
}

pub fn resolve_settings_with(
    get_env: &dyn Fn(&str) -> Option<String>,
    repo_root: Option<&Path>,
) -> TestResult<Settings> {
    let root = repo_root
        .map(Path::to_path_buf)
        .unwrap_or_else(default_repo_root);
    let profile_path = get_env("API_TEST_PROFILE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            root.join("tests")
                .join("api")
                .join("manifests")
                .join("profiles.json")
        });
    let manifest_path = get_env("API_TEST_MANIFEST")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            root.join("tests")
                .join("api")
                .join("manifests")
                .join("routes.json")
        });
    let profile = load_profile(&profile_path)?;
    let run_id = get_env("API_TEST_RUN_ID")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(generate_run_id);
    let user_base = match get_env("API_TEST_USER_BASE").filter(|value| !value.is_empty()) {
        Some(text) => text
            .parse::<u64>()
            .map_err(|_| Failure::new(format!("invalid API_TEST_USER_BASE {text:?}")))?,
        None => compute_user_base(&run_id, profile.seed.user_block_size)?,
    };
    let unique_users =
        parse_bool_env(&get_env("API_TEST_UNIQUE_USERS").unwrap_or_else(|| "0".to_string()));
    let fixed_user = if unique_users {
        None
    } else if let Some(text) = get_env("API_TEST_USER_ID")
        .filter(|value| !value.is_empty())
        .or_else(|| get_env("API_TEST_FIXED_USER").filter(|value| !value.is_empty()))
    {
        Some(
            text.parse::<u64>()
                .map_err(|_| Failure::new(format!("invalid API_TEST_USER_ID {text:?}")))?,
        )
    } else {
        profile.fixed_user
    };
    let seed_mode = get_env("API_TEST_SEED_MODE")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "auto".to_string())
        .trim()
        .to_ascii_lowercase();
    if !matches!(seed_mode.as_str(), "auto" | "kubectl" | "skip") {
        return Err(Failure::new(format!(
            "API_TEST_SEED_MODE must be auto|kubectl|skip, got {seed_mode:?}"
        )));
    }
    let timeout_seconds = match get_env("API_TEST_TIMEOUT").filter(|value| !value.is_empty()) {
        Some(text) => text
            .parse::<f64>()
            .map_err(|_| Failure::new(format!("invalid API_TEST_TIMEOUT {text:?}")))?,
        None => profile.timing.order_timeout_seconds,
    };
    if !(timeout_seconds.is_finite() && timeout_seconds > 0.0) {
        return Err(Failure::new(format!(
            "timeout must be a positive finite number, got {timeout_seconds}"
        )));
    }
    Ok(Settings {
        base_url: get_env("API_TEST_BASE_URL")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| profile.default_base_url.clone())
            .trim_end_matches('/')
            .to_string(),
        repo_root: root,
        profile_path,
        manifest_path,
        namespace: get_env("API_TEST_NAMESPACE")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| profile.seed.namespace.clone()),
        ledger_pod: get_env("API_TEST_LEDGER_POD")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| profile.seed.pod.clone()),
        ledger_container: get_env("API_TEST_LEDGER_CONTAINER")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| profile.seed.container.clone()),
        ledger_addr: get_env("API_TEST_LEDGER_ADDR")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| profile.seed.ledger_addr.clone()),
        seed_mode,
        run_id,
        user_base,
        fixed_user,
        timeout: Duration::from_secs_f64(timeout_seconds),
        require_seed: parse_bool_env(
            &get_env("API_TEST_REQUIRE_SEED").unwrap_or_else(|| "0".to_string()),
        ),
    })
}

pub fn resolve_settings() -> TestResult<Settings> {
    resolve_settings_with(&|key| std::env::var(key).ok(), None)
}

pub struct TestContext {
    pub settings: Settings,
    pub profile: Profile,
    pub manifest: crate::routes::Manifest,
    pub client: Client,
    pub seeded: bool,
    pub seed_result: Option<Value>,
    pub notes: Vec<String>,
}

impl TestContext {
    pub fn run_id(&self) -> &str {
        &self.settings.run_id
    }

    pub fn user_base(&self) -> u64 {
        self.settings.user_base
    }

    pub fn users_per_run(&self) -> usize {
        self.profile.seed.users_per_run
    }

    pub fn timing(&self) -> &TimingProfile {
        &self.profile.timing
    }

    pub fn user(&self, slot: &str) -> TestResult<u64> {
        let offset = self
            .profile
            .user_slots
            .get(slot)
            .ok_or_else(|| Failure::new(format!("unknown profile user slot {slot:?}")))?;
        if *offset >= self.profile.seed.users_per_run {
            return Err(Failure::new(format!(
                "user slot {slot:?} offset {offset} outside users_per_run={}",
                self.profile.seed.users_per_run
            )));
        }
        if let Some(user) = self.settings.fixed_user {
            return Ok(user);
        }
        Ok(self.settings.user_base + *offset as u64)
    }

    pub fn client_id(&self, label: &str) -> String {
        sanitize_client_id(&format!("{}-{}", self.settings.run_id, label), 96)
    }

    pub fn eapi_credentials_with(
        &self,
        get_env: &dyn Fn(&str) -> Option<String>,
    ) -> Option<EapiCredentials> {
        let key = get_env(&self.profile.options_auth.api_key_env)?;
        let secret = get_env(&self.profile.options_auth.api_secret_env)?;
        if key.is_empty() || secret.is_empty() {
            return None;
        }
        Some(EapiCredentials {
            api_key: key,
            api_secret: secret,
        })
    }

    pub fn eapi_credentials(&self) -> Option<EapiCredentials> {
        self.eapi_credentials_with(&|key| std::env::var(key).ok())
    }
}

pub fn build_seed_command(
    settings: &Settings,
    profile: &Profile,
    start_user: u64,
    end_user: u64,
) -> TestResult<Vec<String>> {
    let mut command = vec![
        "kubectl".to_string(),
        "-n".to_string(),
        settings.namespace.clone(),
        "exec".to_string(),
        settings.ledger_pod.clone(),
    ];
    if !settings.ledger_container.is_empty() {
        command.push("-c".to_string());
        command.push(settings.ledger_container.clone());
    }
    command.extend(
        [
            "--",
            "/usr/local/bin/ledger-cli",
            "--addr",
            &settings.ledger_addr,
            "seed",
            "--users",
        ]
        .iter()
        .map(|value| value.to_string()),
    );
    command.push(format!("{start_user}-{end_user}"));
    for asset in &profile.seed.asset_order {
        let balance = profile.seed.balances.get(asset).ok_or_else(|| {
            Failure::new(format!("seed asset {asset:?} missing from seed.balances"))
        })?;
        command.push("--fund".to_string());
        command.push(format!("{asset}={balance}"));
    }
    Ok(command)
}

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

pub fn seed_stack_with<W, R>(ctx: &mut TestContext, which: &W, runner: &mut R) -> TestResult<Value>
where
    W: Fn(&str) -> bool,
    R: FnMut(&[String]) -> Result<CommandOutput, String>,
{
    if ctx.seeded
        && let Some(result) = &ctx.seed_result
    {
        return Ok(result.clone());
    }
    let start = ctx.settings.user_base;
    let end = start + ctx.profile.seed.users_per_run as u64 - 1;
    let users = format!("{start}-{end}");
    if let Some(user) = ctx.settings.fixed_user {
        let result = serde_json::json!({
            "mode": "fixed-user",
            "seeded": false,
            "user": user,
            "users": users,
            "reason": format!("using fixed user {user}"),
        });
        ctx.seed_result = Some(result.clone());
        return Ok(result);
    }
    if ctx.settings.seed_mode == "skip" {
        let result = serde_json::json!({
            "mode": "skip",
            "seeded": false,
            "users": users,
            "reason": "API_TEST_SEED_MODE=skip",
        });
        ctx.seed_result = Some(result.clone());
        return Ok(result);
    }
    if ctx.settings.seed_mode == "auto" && !which("kubectl") {
        let message = "kubectl not found; relying on pre-seeded users";
        if ctx.settings.require_seed {
            return Err(Failure::new(message));
        }
        ctx.notes.push(message.to_string());
        let result = serde_json::json!({
            "mode": "auto",
            "seeded": false,
            "users": users,
            "reason": message,
        });
        ctx.seed_result = Some(result.clone());
        return Ok(result);
    }
    let command = build_seed_command(&ctx.settings, &ctx.profile, start, end)?;
    let output = match runner(&command) {
        Ok(output) => output,
        Err(error) => {
            let message = format!("seed command failed to run: {error}");
            if ctx.settings.seed_mode == "kubectl" || ctx.settings.require_seed {
                return Err(Failure::new(message));
            }
            ctx.notes.push(message.clone());
            let result = serde_json::json!({
                "mode": ctx.settings.seed_mode,
                "seeded": false,
                "users": users,
                "reason": message,
            });
            ctx.seed_result = Some(result.clone());
            return Ok(result);
        }
    };
    if output.status != 0 {
        let detail = if output.stderr.trim().is_empty() {
            output.stdout.trim().to_string()
        } else {
            output.stderr.trim().to_string()
        };
        let message = format!("seed command exited {}: {detail}", output.status);
        if ctx.settings.seed_mode == "kubectl" || ctx.settings.require_seed {
            return Err(Failure::new(message));
        }
        ctx.notes.push(message.clone());
        let result = serde_json::json!({
            "mode": ctx.settings.seed_mode,
            "seeded": false,
            "users": users,
            "reason": message,
        });
        ctx.seed_result = Some(result.clone());
        return Ok(result);
    }
    let result = serde_json::json!({
        "mode": ctx.settings.seed_mode,
        "seeded": true,
        "users": users,
        "stdout": output.stdout.trim(),
    });
    ctx.seeded = true;
    ctx.seed_result = Some(result.clone());
    Ok(result)
}

pub fn seed_stack(ctx: &mut TestContext) -> TestResult<Value> {
    let which = |name: &str| {
        Command::new("which")
            .arg(name)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    };
    let mut runner = |command: &[String]| -> Result<CommandOutput, String> {
        let output = Command::new(&command[0])
            .args(&command[1..])
            .output()
            .map_err(|error| error.to_string())?;
        Ok(CommandOutput {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
    };
    seed_stack_with(ctx, &which, &mut runner)
}

pub fn check_stack_ready(client: &mut Client, timeout: Duration) -> TestResult<()> {
    poll_until(
        "BFF /health and /ready",
        timeout,
        Duration::from_millis(200),
        || {
            let health = client.get("/health", &[])?;
            let ready = client.get("/ready", &[])?;
            if health.status == 200 && ready.status == 200 {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )
}

pub fn wait_user_balances(
    ctx: &mut TestContext,
    user: u64,
    assets: Option<&[String]>,
    timeout: Duration,
) -> TestResult<Value> {
    let wanted: Vec<String> = assets
        .map(|values| values.to_vec())
        .unwrap_or_else(|| ctx.profile.seed.asset_order.clone());
    let target = ctx.profile.symbols.spot.target.clone();
    poll_until(
        &format!("user {user} assets {wanted:?}"),
        timeout,
        Duration::from_millis(100),
        || {
            let response = ctx.client.get(
                "/api/v1/assets",
                &[("target", target.clone()), ("user_id", user.to_string())],
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let Some(rows) = response.body.get("balances").and_then(Value::as_array) else {
                return Ok(None);
            };
            let present: Vec<&str> = rows
                .iter()
                .filter_map(|row| row.get("asset").and_then(Value::as_str))
                .collect();
            if wanted.iter().all(|asset| present.contains(&asset.as_str())) {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )
}

pub fn create_context(settings: Settings) -> TestResult<TestContext> {
    let profile = load_profile(&settings.profile_path)?;
    let manifest = crate::routes::load_manifest(&settings.manifest_path)?;
    let client = Client::new(&settings.base_url, settings.timeout)?;
    let ctx = TestContext {
        settings,
        profile,
        manifest,
        client,
        seeded: false,
        seed_result: None,
        notes: Vec::new(),
    };
    for (slot, offset) in &ctx.profile.user_slots {
        if *offset >= ctx.profile.seed.users_per_run {
            return Err(Failure::new(format!(
                "user slot {slot:?} offset {offset} outside users_per_run={}",
                ctx.profile.seed.users_per_run
            )));
        }
    }
    Ok(ctx)
}

pub fn bootstrap_context(settings: Settings) -> TestResult<TestContext> {
    let mut ctx = create_context(settings)?;
    let timeout = ctx.settings.timeout.min(Duration::from_secs(20));
    check_stack_ready(&mut ctx.client, timeout)?;
    seed_stack(&mut ctx)?;
    let validation = ctx.user("validation")?;
    let order_timeout = ctx.profile.timing.order_timeout();
    wait_user_balances(&mut ctx, validation, None, order_timeout)?;
    Ok(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    fn profile_path() -> PathBuf {
        default_repo_root()
            .join("tests")
            .join("api")
            .join("manifests")
            .join("profiles.json")
    }

    fn env_map(entries: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |key: &str| map.get(key).cloned()
    }

    fn unique_env() -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = [
            ("API_TEST_UNIQUE_USERS".to_string(), "1".to_string()),
            ("API_TEST_RUN_ID".to_string(), "test-run".to_string()),
        ]
        .into_iter()
        .collect();
        move |key: &str| map.get(key).cloned()
    }

    fn test_context() -> TestContext {
        let settings = resolve_settings_with(&env_map(&[]), None).unwrap();
        create_context(settings).unwrap()
    }

    fn unique_test_context() -> TestContext {
        let settings = resolve_settings_with(&unique_env(), None).unwrap();
        create_context(settings).unwrap()
    }

    #[test]
    fn profile_loads_checked_in_shape_and_rejects_bad_files() {
        let profile = load_profile(&profile_path()).unwrap();
        assert_eq!(profile.schema_version, 1);
        assert_eq!(profile.name, "quickstart-deterministic-v1");
        assert_eq!(profile.seed.users_per_run, 32);
        assert_eq!(profile.symbols.spot.symbol, "GBPUSD");
        assert_eq!(profile.symbols.perp.symbol, "BTCUSDT-PERP");
        assert_eq!(profile.symbols.delivery.symbol, "BTCUSD-270326");
        assert_eq!(profile.symbols.options.symbol, "QQQ-270212-650-C");
        assert!(profile.known_gaps.extractor_errors_plain_text);
        assert!(profile.timing.order_timeout().as_secs() > 0);
        assert!(profile.timing.transfer_timeout().as_secs() > 0);
        assert!(profile.timing.terminal_timeout().as_secs() > 0);
        assert!(profile.timing.poll_interval().as_millis() > 0);

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp =
            std::env::temp_dir().join(format!("api-profile-{}-{stamp}.json", std::process::id()));
        fs::write(&temp, "not json").unwrap();
        assert!(load_profile(&temp).is_err());
        let text = fs::read_to_string(profile_path())
            .unwrap()
            .replace("\"schema_version\": 1", "\"schema_version\": 2");
        fs::write(&temp, text).unwrap();
        assert!(load_profile(&temp).is_err());
        fs::remove_file(&temp).unwrap();
    }

    #[test]
    fn user_base_and_client_id_are_deterministic_and_bounded() {
        let base = compute_user_base("run-one", 64).unwrap();
        assert_eq!(base, compute_user_base("run-one", 64).unwrap());
        assert_ne!(base, compute_user_base("run-two", 64).unwrap());
        assert!(base >= 1_000_000);
        assert!(compute_user_base("run-one", 0).is_err());
        assert_eq!(sanitize_client_id("abc_def-1.2:3", 96), "abc_def-1.2:3");
        assert_eq!(sanitize_client_id("a b/c", 96), "a-b-c");
        let long = "x".repeat(200);
        let truncated = sanitize_client_id(&long, 96);
        assert_eq!(truncated.len(), 96);
        assert_eq!(truncated, sanitize_client_id(&long, 96));
        assert_eq!(truncated.chars().filter(|ch| *ch == '-').count(), 1);
        assert!(sanitize_client_id("abc", 14).len() <= 14);
        assert!(
            sanitize_client_id("a b c", 3)
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        );
    }

    #[test]
    fn settings_resolution_reads_defaults_and_env_overrides() {
        let settings = resolve_settings_with(&env_map(&[]), Some(&default_repo_root())).unwrap();
        assert_eq!(settings.base_url, "http://127.0.0.1:8080");
        assert_eq!(settings.fixed_user, Some(1000));
        assert_eq!(settings.seed_mode, "auto");
        assert_eq!(settings.namespace, "match-quickstart");
        assert_eq!(settings.ledger_pod, "quick-spot-ledger-1-0");
        assert_eq!(settings.ledger_addr, "127.0.0.1:7110");
        assert!(!settings.require_seed);
        assert!(settings.timeout.as_secs() > 0);

        let overridden = resolve_settings_with(
            &env_map(&[
                ("API_TEST_BASE_URL", "http://127.0.0.1:9999/"),
                ("API_TEST_RUN_ID", "fixed-run"),
                ("API_TEST_USER_BASE", "4242"),
                ("API_TEST_SEED_MODE", "skip"),
                ("API_TEST_TIMEOUT", "3.5"),
                ("API_TEST_REQUIRE_SEED", "true"),
                ("API_TEST_NAMESPACE", "ns"),
                ("API_TEST_LEDGER_POD", "pod"),
                ("API_TEST_LEDGER_CONTAINER", "container"),
                ("API_TEST_LEDGER_ADDR", "addr"),
            ]),
            Some(&default_repo_root()),
        )
        .unwrap();
        assert_eq!(overridden.base_url, "http://127.0.0.1:9999");
        assert_eq!(overridden.run_id, "fixed-run");
        assert_eq!(overridden.user_base, 4242);
        assert_eq!(overridden.seed_mode, "skip");
        assert_eq!(overridden.timeout, Duration::from_secs_f64(3.5));
        assert!(overridden.require_seed);
        assert_eq!(overridden.namespace, "ns");
        assert_eq!(overridden.ledger_pod, "pod");
        assert_eq!(overridden.ledger_container, "container");
        assert_eq!(overridden.ledger_addr, "addr");

        for entries in [
            vec![("API_TEST_USER_BASE", "not-a-number")],
            vec![("API_TEST_SEED_MODE", "bogus")],
            vec![("API_TEST_TIMEOUT", "NaN")],
            vec![("API_TEST_TIMEOUT", "-1")],
        ] {
            assert!(resolve_settings_with(&env_map(&entries), Some(&default_repo_root())).is_err());
        }
        assert!(!parse_bool_env("0"));
        assert!(parse_bool_env("YES"));
        assert!(!generate_run_id().is_empty());
    }

    #[test]
    fn context_user_slots_and_credentials() {
        let fixed_ctx = test_context();
        assert_eq!(fixed_ctx.user("validation").unwrap(), 1000);
        assert_eq!(fixed_ctx.user("smoke_perp").unwrap(), 1000);
        assert!(fixed_ctx.user("nope").is_err());

        let ctx = unique_test_context();
        let user = ctx.user("validation").unwrap();
        assert_eq!(user, ctx.user_base() + 5);
        assert!(ctx.user("nope").is_err());
        assert_eq!(ctx.run_id(), ctx.settings.run_id);
        assert_eq!(ctx.users_per_run(), 32);
        assert_eq!(ctx.timing().poll_interval().as_millis(), 50);
        assert!(ctx.client_id("case-1").starts_with(ctx.run_id()));
        assert!(ctx.eapi_credentials_with(&env_map(&[])).is_none());
        assert!(
            ctx.eapi_credentials_with(&env_map(&[
                (&ctx.profile.options_auth.api_key_env, "key"),
                (&ctx.profile.options_auth.api_secret_env, "secret"),
            ]))
            .is_some()
        );
        assert!(
            ctx.eapi_credentials_with(&env_map(&[
                (&ctx.profile.options_auth.api_key_env, "key"),
                (&ctx.profile.options_auth.api_secret_env, ""),
            ]))
            .is_none()
        );
    }

    #[test]
    fn fixed_user_can_be_overridden_or_disabled() {
        let overridden = resolve_settings_with(
            &env_map(&[("API_TEST_USER_ID", "1007")]),
            Some(&default_repo_root()),
        )
        .unwrap();
        assert_eq!(overridden.fixed_user, Some(1007));
        let unique = resolve_settings_with(
            &env_map(&[("API_TEST_UNIQUE_USERS", "1")]),
            Some(&default_repo_root()),
        )
        .unwrap();
        assert_eq!(unique.fixed_user, None);
        assert!(
            resolve_settings_with(
                &env_map(&[("API_TEST_USER_ID", "bad")]),
                Some(&default_repo_root()),
            )
            .is_err()
        );
    }

    #[test]
    fn seed_command_includes_namespace_pod_container_and_funds() {
        let ctx = unique_test_context();
        let command = build_seed_command(&ctx.settings, &ctx.profile, 100, 131).unwrap();
        assert_eq!(command[0], "kubectl");
        assert_eq!(
            &command[..5],
            &[
                "kubectl",
                "-n",
                "match-quickstart",
                "exec",
                "quick-spot-ledger-1-0"
            ]
        );
        assert!(command.contains(&"--users".to_string()));
        assert!(command.contains(&"100-131".to_string()));
        assert!(command.contains(&"USD=1000000".to_string()));
        assert!(command.contains(&"BTC=100".to_string()));
        assert!(!command.contains(&"-c".to_string()));

        let mut custom = ctx.settings.clone();
        custom.ledger_container = "ledger".to_string();
        let with_container = build_seed_command(&custom, &ctx.profile, 1, 2).unwrap();
        assert!(
            with_container
                .windows(2)
                .any(|pair| pair == ["-c", "ledger"])
        );

        let mut broken = ctx.profile.clone();
        broken.seed.balances.remove("USD");
        assert!(build_seed_command(&ctx.settings, &broken, 1, 2).is_err());
    }

    #[test]
    fn seed_stack_handles_skip_auto_failure_and_success() {
        let mut ctx = unique_test_context();
        ctx.settings.seed_mode = "skip".to_string();
        let result = seed_stack_with(&mut ctx, &|_| true, &mut |_| {
            panic!("runner should not be called for skip")
        })
        .unwrap();
        assert_eq!(result["seeded"], false);
        assert!(!ctx.seeded);

        let mut ctx = unique_test_context();
        let result = seed_stack_with(&mut ctx, &|_| false, &mut |_| {
            panic!("runner should not be called without kubectl")
        })
        .unwrap();
        assert_eq!(result["mode"], "auto");
        assert!(!ctx.seeded);
        assert_eq!(ctx.notes.len(), 1);

        let mut ctx = unique_test_context();
        ctx.settings.require_seed = true;
        assert!(seed_stack_with(&mut ctx, &|_| false, &mut |_| panic!()).is_err());

        let mut ctx = unique_test_context();
        let result =
            seed_stack_with(&mut ctx, &|_| true, &mut |_| Err("no cluster".to_string())).unwrap();
        assert_eq!(result["seeded"], false);
        assert!(!ctx.notes.is_empty());

        let mut ctx = unique_test_context();
        ctx.settings.seed_mode = "kubectl".to_string();
        assert!(seed_stack_with(&mut ctx, &|_| true, &mut |_| Err("down".to_string())).is_err());

        let mut ctx = unique_test_context();
        ctx.settings.seed_mode = "kubectl".to_string();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let expected_users = format!("{}-{}", ctx.settings.user_base, ctx.settings.user_base + 31);
        let result = seed_stack_with(&mut ctx, &|_| true, &mut |command| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            assert!(
                command
                    .windows(2)
                    .any(|pair| pair[0] == "--users" && pair[1] == expected_users)
            );
            Ok(CommandOutput {
                status: 0,
                stdout: "seeded deposits=4 already_funded=0".into(),
                stderr: String::new(),
            })
        })
        .unwrap();
        assert_eq!(result["seeded"], true);
        assert!(ctx.seeded);
        let again =
            seed_stack_with(&mut ctx, &|_| true, &mut |_| panic!("should reuse cached")).unwrap();
        assert_eq!(again, result);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn seed_stack_skips_seeding_for_fixed_user() {
        let mut ctx = test_context();
        let result = seed_stack_with(
            &mut ctx,
            &|_| panic!("which should not be called"),
            &mut |_| panic!("runner should not be called"),
        )
        .unwrap();
        assert_eq!(result["mode"], "fixed-user");
        assert_eq!(result["seeded"], false);
        assert_eq!(result["user"], 1000);
    }

    #[test]
    fn seed_stack_reports_nonzero_and_prefers_stderr() {
        let mut ctx = unique_test_context();
        ctx.settings.seed_mode = "kubectl".to_string();
        let error = seed_stack_with(&mut ctx, &|_| true, &mut |_| {
            Ok(CommandOutput {
                status: 2,
                stdout: "out".into(),
                stderr: "err".into(),
            })
        })
        .unwrap_err();
        assert!(error.to_string().contains("exited 2: err"));

        let mut ctx = unique_test_context();
        ctx.settings.seed_mode = "auto".to_string();
        let result = seed_stack_with(&mut ctx, &|_| true, &mut |_| {
            Ok(CommandOutput {
                status: 1,
                stdout: "stdout detail".into(),
                stderr: "  ".into(),
            })
        })
        .unwrap();
        assert!(result["reason"].as_str().unwrap().contains("stdout detail"));
    }

    fn serve_sequence(responses: Vec<String>) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://{address}"), handle)
    }

    fn http_json(status: u16, body: &str) -> String {
        format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    }

    #[test]
    fn stack_ready_and_balance_polling_work_against_public_reads() {
        let (base, handle) = serve_sequence(vec![
            http_json(200, "{\"status\":\"ok\"}"),
            http_json(200, "{\"status\":\"ok\"}"),
        ]);
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        check_stack_ready(&mut client, Duration::from_secs(2)).unwrap();
        handle.join().unwrap();

        let (base, handle) = serve_sequence(vec![
            http_json(
                200,
                "{\"balances\":[{\"asset\":\"USD\",\"free\":\"1\",\"locked\":\"0\"}]}",
            ),
            http_json(
                200,
                "{\"balances\":[{\"asset\":\"USD\",\"free\":\"1\",\"locked\":\"0\"},{\"asset\":\"GBP\",\"free\":\"2\",\"locked\":\"0\"}]}",
            ),
        ]);
        let mut ctx = test_context();
        ctx.client = Client::new(&base, Duration::from_secs(2)).unwrap();
        let body = wait_user_balances(
            &mut ctx,
            7,
            Some(&["USD".to_string(), "GBP".to_string()]),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(body["balances"].as_array().unwrap().len(), 2);
        handle.join().unwrap();
    }
}
