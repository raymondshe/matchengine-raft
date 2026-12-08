//! Small administrative CLI for the Raft ledger.
//!
//! The order BFF creates intents and the ingestor settles engine events; this
//! binary only performs boundary operations the demo stack needs: seeding
//! deposits, reading one account and inspecting the replicated cursor. It
//! talks to the same internal gRPC API as the other services.

use std::path::PathBuf;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use clap::Subcommand;
use matchengine_ledger::archive::ArchiveReader;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::reconcile;
use matchengine_ledger::reconcile::ReconcileReport;
use matchengine_ledger::types::LedgerCommand;
use matchengine_ledger::types::asset_id;
use matchengine_raft::match_result::EventId;
use matchengine_raft::network::grpc::pb::ReadCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use tonic::transport::Endpoint;

#[derive(Parser, Debug)]
#[command(about = "Administrative CLI for the Raft-replicated asset ledger")]
struct Opt {
    /// Ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7000", global = true)]
    addr: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Credit one user from the external boundary.
    Deposit {
        #[arg(long)]
        user: u64,
        /// Asset code (for example `BTC`) or a numeric asset id.
        #[arg(long)]
        asset: String,
        #[arg(long)]
        amount: String,
        /// Optional numeric external reference. Omit for a unique value.
        #[arg(long)]
        external_ref: Option<u128>,
    },
    /// Top up a range of users to a target balance for each asset.
    Seed {
        /// Inclusive range, for example `0-999` or a single id.
        #[arg(long)]
        users: String,
        /// Repeatable `ASSET=amount`, for example `--fund BTC=10`.
        #[arg(long = "fund", value_parser = parse_fund)]
        funds: Vec<(String, Fixed)>,
    },
    /// Print one account as JSON.
    Account {
        #[arg(long)]
        user: u64,
        /// Asset code (for example `BTC`) or a numeric asset id.
        #[arg(long)]
        asset: String,
        /// Optional read-your-writes barrier (ledger sequence).
        #[arg(long, default_value_t = 0)]
        min_seq: u64,
    },
    /// Print the replicated engine cursor for one target as JSON.
    Cursor {
        #[arg(long)]
        target: u64,
        #[arg(long, default_value_t = 0)]
        engine_id: u64,
    },
    /// Print the canonical state hash and durable counts as JSON.
    StateDigest,
    /// Compare one engine target's live orders/stops with the ledger's
    /// non-terminal intents and holds. Prints a deterministic JSON report and
    /// exits non-zero when the book is not clean.
    Reconcile {
        #[arg(long)]
        target: u64,
        /// Engine HTTP API address (`host:port` or an `http://` URI). The
        /// read uses the engine gRPC port (HTTP port + 1000).
        #[arg(long)]
        engine: String,
        #[arg(long, default_value_t = 1)]
        engine_id: u64,
        /// Optional read-your-writes barrier.
        #[arg(long, default_value_t = 0)]
        min_seq: u64,
    },
    /// Replay the events_bridge JSONL archive into the ledger from its current
    /// cursor (or an explicit `--after`). Stops on the first rejected page.
    Resync {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        target: u64,
        #[arg(long, default_value_t = 0)]
        engine_id: u64,
        /// Start after this `log_index:ordinal` instead of the ledger cursor.
        #[arg(long)]
        after: Option<String>,
        /// Events per ledger command, 1..=1024.
        #[arg(long, default_value_t = 1000)]
        batch: usize,
        /// Validate and count without submitting.
        #[arg(long)]
        dry_run: bool,
    },
    /// Initialize a fresh cluster from explicit `id=raft_addr` members.
    Init {
        #[arg(long = "member", value_parser = parse_member)]
        members: Vec<(u64, String)>,
    },
    /// Add a node as a non-voting learner.
    AddLearner {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        addr: String,
        #[arg(long, default_value_t = true)]
        blocking: bool,
    },
    /// Change the voter set. Learners must already exist with their addresses.
    ChangeMembership {
        #[arg(long = "voter")]
        voters: Vec<u64>,
    },
    /// Ask the current leader to transfer leadership to `id`.
    TransferLeader {
        #[arg(long)]
        id: u64,
    },
    /// Put one engine target into close-only mode: new places and amends are
    /// rejected, cancels remain available. Use after a cursor/event-window
    /// incident and before reconciliation.
    CloseTarget {
        #[arg(long)]
        target: u64,
        #[arg(long, default_value = "operator close-only")]
        reason: String,
    },
    /// Reopen a target after its cursor and book have been reconciled.
    OpenTarget {
        #[arg(long)]
        target: u64,
    },
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let opt = Opt::parse();
    let mut client = LedgerClient::connect_uri(&opt.addr)
        .await
        .with_context(|| format!("connect ledger at {}", opt.addr))?;

    match opt.command {
        Command::Deposit {
            user,
            asset,
            amount,
            external_ref,
        } => {
            let asset = parse_asset(&asset);
            let amount = parse_amount(&amount)?;
            let external_ref = external_ref.unwrap_or_else(|| unique_ref("deposit"));
            let response = client
                .submit(&LedgerCommand::Deposit {
                    user,
                    asset,
                    amount,
                    external_ref,
                })
                .await?;
            anyhow::ensure!(response.is_ok(), "deposit rejected: {:?}", response.outcome);
            println!(
                "deposited user={user} asset={asset} amount={amount} seq={}",
                response.seq
            );
        }
        Command::Seed { users, funds } => {
            anyhow::ensure!(!funds.is_empty(), "at least one --fund is required");
            let users = parse_users(&users)?;
            let funds: Vec<(u32, Fixed)> = funds
                .into_iter()
                .map(|(asset, amount)| (parse_asset(&asset), amount))
                .collect();
            let mut created = 0u32;
            let mut skipped = 0u32;
            for user in users {
                for &(asset, target) in &funds {
                    let account = client.account(user, asset).await?;
                    let current = account.available + account.held;
                    if current >= target {
                        skipped = skipped.saturating_add(1);
                        continue;
                    }
                    let amount = target - current;
                    let external_ref = seed_ref(user, asset, target, current);
                    let response = client
                        .submit(&LedgerCommand::Deposit {
                            user,
                            asset,
                            amount,
                            external_ref,
                        })
                        .await?;
                    anyhow::ensure!(
                        response.is_ok(),
                        "seed deposit rejected for user={user} asset={asset}: {:?}",
                        response.outcome
                    );
                    created = created.saturating_add(1);
                }
            }
            println!("seeded deposits={created} already_funded={skipped}");
        }
        Command::Account {
            user,
            asset,
            min_seq,
        } => {
            let asset = parse_asset(&asset);
            let account = if min_seq > 0 {
                client.account_with_min_seq(user, asset, min_seq).await?
            } else {
                client.account(user, asset).await?
            };
            println!(
                "{{\"user\":{user},\"asset\":{asset},\"available\":\"{}\",\"held\":\"{}\",\"seq\":{}}}",
                account.available, account.held, account.seq
            );
        }
        Command::Init { members } => {
            anyhow::ensure!(!members.is_empty(), "at least one --member is required");
            client.admin_init(&members).await?;
            println!("initialized with {} voters", members.len());
        }
        Command::AddLearner { id, addr, blocking } => {
            client.admin_add_learner(id, &addr, blocking).await?;
            println!("added learner id={id} addr={addr}");
        }
        Command::ChangeMembership { voters } => {
            anyhow::ensure!(!voters.is_empty(), "at least one --voter is required");
            client.admin_change_membership(&voters).await?;
            println!("changed membership voters={voters:?}");
        }
        Command::TransferLeader { id } => {
            client.admin_transfer_leader(id).await?;
            println!("requested leadership transfer to id={id}");
        }
        Command::CloseTarget { target, reason } => {
            let response = client
                .submit(&LedgerCommand::SetTargetStatus {
                    target,
                    close_only: true,
                    reason,
                })
                .await?;
            anyhow::ensure!(
                response.is_ok(),
                "close target rejected: {:?}",
                response.outcome
            );
            println!("target {target} is close-only at seq={}", response.seq);
        }
        Command::OpenTarget { target } => {
            let response = client
                .submit(&LedgerCommand::SetTargetStatus {
                    target,
                    close_only: false,
                    reason: String::new(),
                })
                .await?;
            anyhow::ensure!(
                response.is_ok(),
                "open target rejected: {:?}",
                response.outcome
            );
            println!("target {target} is open at seq={}", response.seq);
        }
        Command::StateDigest => {
            let digest = client.state_digest().await?;
            println!("{}", serde_json::to_string_pretty(&digest)?);
        }
        Command::Cursor { target, engine_id } => {
            let cursor = client.cursor(target, engine_id).await?;
            match cursor {
                Some(cursor) => println!(
                    "{{\"target\":{target},\"engine_id\":{engine_id},\"log_index\":{},\"ordinal\":{}}}",
                    cursor.log_index, cursor.ordinal
                ),
                None => println!(
                    "{{\"target\":{target},\"engine_id\":{engine_id},\"log_index\":null,\"ordinal\":null}}"
                ),
            }
        }
        Command::Reconcile {
            target,
            engine,
            engine_id: _,
            min_seq,
        } => {
            let (ledger_orders, ledger_seq) = client
                .list_orders(target, false, 0, min_seq)
                .await
                .context("read ledger orders")?;
            let orders: Vec<Order> = serde_json::from_str(
                &engine_read(&engine, "orderbook_orders")
                    .await
                    .context("read engine orders")?,
            )
            .context("decode engine orders")?;
            let stops: Vec<Order> = serde_json::from_str(
                &engine_read(&engine, "orderbook_stops")
                    .await
                    .context("read engine stops")?,
            )
            .context("decode engine stops")?;
            let report: ReconcileReport =
                reconcile::reconcile(target, ledger_seq, &orders, &stops, &ledger_orders);
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.clean {
                std::process::exit(1);
            }
        }
        Command::Resync {
            archive,
            target,
            engine_id,
            after,
            batch,
            dry_run,
        } => {
            anyhow::ensure!((1..=1024).contains(&batch), "--batch must be 1..=1024");
            let cursor = client.cursor(target, engine_id).await?;
            let start = match after {
                Some(value) => Some(parse_event_id(&value)?),
                None => cursor,
            };
            let mut reader = ArchiveReader::open(&archive, start)
                .with_context(|| format!("open event archive {}", archive.display()))?;
            let mut total = 0u64;
            loop {
                let events = reader.next_batch(batch)?;
                if events.is_empty() {
                    break;
                }
                total = total.saturating_add(events.len() as u64);
                if dry_run {
                    continue;
                }
                let response = client
                    .submit(&LedgerCommand::ApplyEngineEvents {
                        target,
                        engine_id,
                        events,
                    })
                    .await?;
                anyhow::ensure!(
                    response.is_ok(),
                    "resync page rejected at target {target}: {:?}",
                    response.outcome
                );
            }
            let last = reader.last_event_id().or(start);
            match (dry_run, last) {
                (true, Some(last)) => println!(
                    "resync dry-run: events={total} next={}:{} (nothing submitted)",
                    last.log_index, last.ordinal
                ),
                (true, None) => println!("resync dry-run: no events found"),
                (false, Some(last)) => println!(
                    "resynced events={total} cursor={}:{}; target remains close-only until `open-target`",
                    last.log_index, last.ordinal
                ),
                (false, None) => println!("resync: no events found"),
            }
        }
    }
    Ok(())
}

/// Reads one engine key over the trusted gRPC API. The CLI may run inside a
/// ledger pod whose NetworkPolicy admits engine gRPC but not the engine HTTP
/// port; deriving the gRPC port keeps the reconciliation tool usable there.
async fn engine_read(engine_http: &str, key: &str) -> anyhow::Result<String> {
    let grpc = matchengine_raft::network::raft_addr_from_http(engine_http)
        .map_err(|error| anyhow::anyhow!(error))?;
    let endpoint = Endpoint::from_shared(format!("http://{grpc}"))
        .context("engine gRPC endpoint")?
        .timeout(std::time::Duration::from_secs(5))
        .connect_timeout(std::time::Duration::from_secs(5));
    let mut client = MatchEngineApiClient::connect(endpoint)
        .await
        .context("connect engine gRPC")?;
    let reply = client
        .read(ReadCommand {
            key: key.to_string(),
            min_applied_index: None,
        })
        .await
        .context("engine read")?;
    Ok(reply.into_inner().value)
}

fn parse_event_id(value: &str) -> anyhow::Result<EventId> {
    let (log_index, ordinal) = value
        .split_once(':')
        .with_context(|| format!("invalid event cursor {value:?}; expected log_index:ordinal"))?;
    Ok(EventId {
        log_index: log_index
            .parse()
            .with_context(|| format!("invalid log_index in {value:?}"))?,
        ordinal: ordinal
            .parse()
            .with_context(|| format!("invalid ordinal in {value:?}"))?,
    })
}

fn parse_asset(value: &str) -> u32 {
    if !value.is_empty() && value.chars().all(|character| character.is_ascii_digit()) {
        value.parse().unwrap_or_else(|_| asset_id(value))
    } else {
        asset_id(value)
    }
}

fn parse_amount(value: &str) -> anyhow::Result<Fixed> {
    let amount = value
        .parse::<Fixed>()
        .with_context(|| format!("invalid amount {value:?}"))?;
    anyhow::ensure!(amount > Fixed::ZERO, "amount must be positive");
    Ok(amount)
}

fn parse_member(value: &str) -> Result<(u64, String), String> {
    let (id, addr) = value
        .split_once('=')
        .ok_or_else(|| format!("invalid --member {value:?}; expected id=raft_addr"))?;
    let id = id
        .parse::<u64>()
        .map_err(|error| format!("invalid member id in {value:?}: {error}"))?;
    if addr.is_empty() {
        return Err(format!("invalid --member {value:?}; address is empty"));
    }
    Ok((id, addr.to_string()))
}

fn parse_fund(value: &str) -> Result<(String, Fixed), String> {
    let (asset, amount) = value
        .split_once('=')
        .ok_or_else(|| format!("invalid --fund {value:?}; expected ASSET=amount"))?;
    if asset.trim().is_empty() {
        return Err(format!("invalid --fund {value:?}; asset is empty"));
    }
    let amount = amount
        .parse::<Fixed>()
        .map_err(|_| format!("invalid amount in --fund {value:?}"))?;
    if amount <= Fixed::ZERO {
        return Err(format!("--fund {value:?} must be positive"));
    }
    Ok((asset.trim().to_string(), amount))
}

fn parse_users(value: &str) -> anyhow::Result<Vec<u64>> {
    let (start, end) = if let Some((start, end)) = value.split_once('-') {
        (start.parse()?, end.parse()?)
    } else {
        let user = value.parse()?;
        (user, user)
    };
    anyhow::ensure!(start <= end, "user range start must not exceed end");
    anyhow::ensure!(
        end - start < 100_000,
        "user range is too large; seed at most 100,000 users"
    );
    Ok((start..=end).collect())
}

fn seed_ref(user: u64, asset: u32, target: Fixed, current: Fixed) -> u128 {
    let hash =
        blake3::hash(format!("seed:{user}:{asset}:{}:{}", target.raw(), current.raw()).as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash.as_bytes()[..16]);
    u128::from_le_bytes(bytes).max(1)
}

fn unique_ref(prefix: &str) -> u128 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let hash = blake3::hash(format!("{prefix}:{nanos}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash.as_bytes()[..16]);
    u128::from_le_bytes(bytes).max(1)
}
