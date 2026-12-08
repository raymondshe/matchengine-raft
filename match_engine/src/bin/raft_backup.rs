//! Portable Raft data-directory backup, verification and restore.
//!
//! Works for the engine, spot ledger and perp ledger because all three use the
//! same `log/` + `snapshot/` layout. The logical state digest is supplied by the
//! service (`/read state_hash`, `ledger-cli state-digest` or
//! `perp-cli state-digest`) and is recorded in the manifest for the drill.

use std::path::PathBuf;

use clap::Parser;
use clap::Subcommand;
use matchengine_raft::store::backup::StateDigest;
use matchengine_raft::store::backup::create_data_backup;
use matchengine_raft::store::backup::restore_data_backup;
use matchengine_raft::store::backup::verify_data_backup;

#[derive(Parser, Debug)]
#[command(about = "Backup, verify and restore a Raft node data directory")]
struct Opt {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Capture `log/` and `snapshot/` from a stopped node data directory.
    Create {
        /// `engine`, `ledger` or `perp-ledger`.
        #[arg(long)]
        service: String,
        /// Node data directory containing `log/` and `snapshot/`.
        #[arg(long)]
        source: PathBuf,
        /// New bundle directory (must not exist).
        #[arg(long)]
        out: PathBuf,
        /// Logical state digest JSON, or `@path` to read it from a file.
        #[arg(long)]
        state_digest: Option<String>,
    },
    /// Verify the manifest and every file checksum, optionally comparing the
    /// restored service's logical state digest.
    Verify {
        #[arg(long)]
        input: PathBuf,
        /// Restored state digest JSON, or `@path` to read it from a file.
        #[arg(long)]
        state_digest: Option<String>,
    },
    /// Verify and copy the bundle into a fresh scratch data directory.
    Restore {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        target: PathBuf,
    },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    match Opt::parse().command {
        Command::Create {
            service,
            source,
            out,
            state_digest,
        } => {
            let state = state_digest
                .as_deref()
                .map(parse_state_digest)
                .transpose()?;
            let manifest = create_data_backup(&service, &source, &out, state)?;
            println!(
                "created {} backup {} ({} files)",
                manifest.service,
                out.display(),
                manifest.files.len()
            );
            if let Some(state) = &manifest.state {
                println!("state hash {} seq {}", state.hash, state.seq);
            }
        }
        Command::Verify {
            input,
            state_digest,
        } => {
            let manifest = verify_data_backup(&input)?;
            if let Some(value) = state_digest.as_deref() {
                let restored = parse_state_digest(value)?;
                let recorded = manifest.state.as_ref().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "bundle has no recorded state digest",
                    )
                })?;
                if recorded != &restored {
                    return Err(format!(
                        "state digest mismatch: bundle hash {} seq {}, restored hash {} seq {}",
                        recorded.hash, recorded.seq, restored.hash, restored.seq
                    )
                    .into());
                }
                println!("state digest matches {}", restored.hash);
            }
            println!(
                "verified {} backup {} ({} files)",
                manifest.service,
                input.display(),
                manifest.files.len()
            );
            if let Some(state) = &manifest.state {
                println!("state hash {} seq {}", state.hash, state.seq);
            }
        }
        Command::Restore { input, target } => {
            let manifest = restore_data_backup(&input, &target)?;
            println!(
                "restored {} backup {} -> {}",
                manifest.service,
                input.display(),
                target.display()
            );
        }
    }
    Ok(())
}

fn parse_state_digest(value: &str) -> Result<StateDigest, Box<dyn std::error::Error>> {
    let text = if let Some(path) = value.strip_prefix('@') {
        std::fs::read_to_string(path)?
    } else {
        value.to_string()
    };
    Ok(serde_json::from_str(&text)?)
}
