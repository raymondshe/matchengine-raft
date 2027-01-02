use anyhow::Context;
use clap::Parser;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::projector;
use matchengine_ledger::projector::ProjectorConfig;
use tokio::sync::watch;

#[derive(Parser, Debug)]
#[command(about = "Async PostgreSQL projector for the spot ledger")]
struct Opt {
    /// Ledger API address (host:port or http:// URI).
    #[arg(long, env = "LEDGER_ADDR", default_value = "127.0.0.1:7000")]
    ledger_addr: String,
    /// PostgreSQL connection URL (credentials belong in a Kubernetes Secret).
    #[arg(long, env = "PROJECTOR_DATABASE_URL")]
    database_url: String,
    /// Stable stream key stored with every projection row and checkpoint.
    #[arg(long, env = "PROJECTOR_STREAM", default_value = "spot-ledger")]
    stream: String,
    /// Maximum committed entries requested per feed page (1..=4096).
    #[arg(long, default_value_t = 512)]
    batch_size: u32,
    /// Idle poll interval in milliseconds.
    #[arg(long, default_value_t = 200)]
    poll_ms: u64,
    /// Maximum feed entries buffered into one PostgreSQL transaction.
    #[arg(long, default_value_t = 1024)]
    commit_max_entries: usize,
    /// Approximate buffered bytes that force one PostgreSQL transaction.
    #[arg(long, default_value_t = 4 * 1024 * 1024)]
    commit_max_bytes: usize,
    /// Maximum age of buffered entries before one PostgreSQL transaction.
    #[arg(long, default_value_t = 1000)]
    commit_max_age_ms: u64,
    /// Apply migrations and print the checkpoint, then exit.
    #[arg(long)]
    migrate_only: bool,
    /// Fetch and project one feed page, print the result, then exit.
    #[arg(long)]
    once: bool,
}

fn main() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(
        (1..=4096).contains(&opt.batch_size),
        "--batch-size must be 1..=4096"
    );
    anyhow::ensure!(opt.poll_ms > 0, "--poll-ms must be positive");
    anyhow::ensure!(
        opt.commit_max_entries > 0,
        "--commit-max-entries must be positive"
    );
    anyhow::ensure!(
        opt.commit_max_bytes > 0,
        "--commit-max-bytes must be positive"
    );

    if opt.migrate_only {
        let mut client = projector::connect(&opt.database_url)
            .await
            .context("connect projection database")?;
        projector::migrate(&mut client)
            .await
            .context("apply projection migrations")?;
        let checkpoint = projector::checkpoint(&client, &opt.stream)
            .await
            .context("read projection checkpoint")?;
        println!(
            "{}",
            serde_json::json!({
                "stream": opt.stream,
                "checkpoint": checkpoint,
            })
        );
        return Ok(());
    }

    // Use a lazy channel: a fresh quickstart can start the projector before
    // the ledger Service has endpoints, and the run loop retries the feed on
    // the next poll instead of crash-looping during bootstrap.
    let ledger = LedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .context("configure ledger API endpoint")?;
    if opt.once {
        let mut client = projector::connect(&opt.database_url)
            .await
            .context("connect projection database")?;
        projector::migrate(&mut client)
            .await
            .context("apply projection migrations")?;
        let checkpoint = projector::checkpoint(&client, &opt.stream)
            .await?
            .unwrap_or(0);
        let page = ledger
            .projection_feed(checkpoint, opt.batch_size)
            .await
            .context("fetch projection feed")?;
        let progress = projector::apply_page(&mut client, &opt.stream, &page).await?;
        println!(
            "{}",
            serde_json::json!({
                "stream": opt.stream,
                "after_seq": checkpoint,
                "head_seq": page.head_seq,
                "checkpoint": progress.checkpoint,
                "applied_entries": progress.applied_entries,
                "replaced": progress.replaced,
            })
        );
        return Ok(());
    }

    let config = ProjectorConfig {
        stream: opt.stream.clone(),
        batch_size: opt.batch_size,
        poll_ms: opt.poll_ms,
        commit_max_entries: opt.commit_max_entries,
        commit_max_bytes: opt.commit_max_bytes,
        commit_max_age_ms: opt.commit_max_age_ms,
    };
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task = tokio::spawn(projector::run(
        ledger,
        opt.database_url.clone(),
        config,
        shutdown_rx,
    ));
    matchengine_service::shutdown_signal().await;
    let _ = shutdown_tx.send(true);
    task.await.context("join projector task")??;
    Ok(())
}
