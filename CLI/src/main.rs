use anyhow::Result;
use clap::{Parser, Subcommand};
use ncut_core::{CheckResult, Engine, LoginBackoff, Status};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

#[derive(Parser)]
#[command(version, about = "NCUT network auto login (no Python required)")]
struct Args {
    #[arg(long, env = "NCUT_PORTAL_URL", global = true, default_value = "")]
    portal_url: String,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Check,
    Login(Credentials),
    Run {
        #[command(flatten)]
        credentials: Credentials,
        #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(5..=3600))]
        interval: u64,
    },
}
#[derive(clap::Args)]
struct Credentials {
    #[arg(long, env = "NCUT_USERNAME")]
    username: String,
}

fn portal_cache_path() -> Option<PathBuf> {
    let directory = std::env::var_os("STATE_DIRECTORY")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            dirs::state_dir()
                .or_else(dirs::data_local_dir)
                .map(|path| path.join("ncut-autologin"))
        })?;
    Some(directory.join("portal-url"))
}

fn save_portal(path: &Path, portal: &str) -> io::Result<()> {
    let directory = path.parent().expect("portal cache has a parent");
    fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(portal.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

fn apply_discovery(path: Option<&Path>, learned: &mut String, result: CheckResult) -> Status {
    if let Some(portal) = result.discovered_portal_url {
        if !path.is_some_and(|path| save_portal(path, &portal).is_ok()) {
            eprintln!("Found the NCUT portal but could not save it.");
        }
        *learned = portal;
    }
    result.status
}

async fn run() -> Result<bool> {
    let args = Args::parse();
    let cache_path = portal_cache_path();
    let cache_path = cache_path.as_deref();
    let mut learned = cache_path
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    match args.command {
        Command::Check => {
            let engine = Engine::with_portal(&args.portal_url, &learned)?;
            let status = apply_discovery(cache_path, &mut learned, engine.check().await);
            println!("{}", serde_json::to_string(&status)?);
            Ok(status == Status::Online)
        }
        Command::Login(credentials) => {
            let password = std::env::var("NCUT_PASSWORD").unwrap_or_default();
            if credentials.username.trim().is_empty() || password.is_empty() {
                println!("{}", serde_json::to_string(&Status::MissingCredentials)?);
                return Ok(false);
            }
            let engine = Engine::with_portal(&args.portal_url, &learned)?;
            let result = engine
                .reconnect(|| Some((credentials.username, password)))
                .await;
            let status = apply_discovery(cache_path, &mut learned, result);
            println!("{}", serde_json::to_string(&status)?);
            Ok(status == Status::Online)
        }
        Command::Run {
            credentials,
            interval,
        } => {
            let password = std::env::var("NCUT_PASSWORD").unwrap_or_default();
            anyhow::ensure!(!password.is_empty(), "Set NCUT_PASSWORD before running");
            let mut engine = Engine::with_portal(&args.portal_url, &learned)?;
            let monitor = async {
                let mut previous = None;
                let mut backoff = LoginBackoff::default();
                loop {
                    let result = engine
                        .monitor(&mut backoff, || {
                            Some((credentials.username.clone(), password.clone()))
                        })
                        .await;
                    let updated = result.discovered_portal_url.is_some();
                    let status = apply_discovery(cache_path, &mut learned, result);
                    if updated {
                        match Engine::with_portal(&args.portal_url, &learned) {
                            Ok(updated) => engine = updated,
                            Err(error) => break Err::<(), _>(error),
                        }
                    }
                    if previous != Some(status) {
                        println!(
                            "{}",
                            serde_json::to_string(&status).expect("Status serializes")
                        );
                        previous = Some(status);
                    }
                    tokio::time::sleep(Duration::from_secs(interval)).await;
                }
            };
            tokio::select! { result = monitor => { result?; }, result = shutdown() => { result?; } }
            Ok(true)
        }
    }
}
async fn shutdown() -> Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! { result = tokio::signal::ctrl_c() => { result?; }, _ = terminate.recv() => {} }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}
#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(_) => {
            eprintln!("NCUT operation failed; check configuration and network.");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_and_replaces_the_learned_portal() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state").join("portal-url");
        let mut learned = String::new();
        for address in ["http://192.0.2.1:1000/", "http://192.0.2.2:1000/"] {
            let status = apply_discovery(
                Some(&path),
                &mut learned,
                CheckResult {
                    status: Status::NeedsLogin,
                    discovered_portal_url: Some(address.to_owned()),
                },
            );
            assert_eq!(status, Status::NeedsLogin);
            assert_eq!(learned, address);
            assert_eq!(fs::read_to_string(&path).unwrap(), address);
        }
    }
}
