//! Hands a change of Modesty's own harness or engine to `modesty-evolve`.
//!
//! That program is installed outside of every build (`scripts/evolve/install.sh`) and makes the
//! switch in a unit of its own: it waits until nothing runs, checks the new build and goes back by
//! itself when it fails. The gateway cannot do that, because it ends in the middle.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};

/// Both calls only read or schedule. The switch itself runs elsewhere.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

fn program() -> PathBuf {
    std::env::var_os("MODESTY_EVOLVE_BIN")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/bin/modesty-evolve")))
        .unwrap_or_else(|| PathBuf::from("modesty-evolve"))
}

fn check_name(change: &str) -> Result<()> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    let named = change.starts_with(|c: char| c.is_ascii_lowercase());
    if !named || change.len() > 60 || !change.chars().all(plain) {
        return Err(anyhow!(
            "name a checked change (`change`) or what to take back (`rollback`: harness or \
             engine). `modesty-evolve status` lists the changes; the skill `self-evolve` says how \
             to make one"
        ));
    }
    Ok(())
}

async fn call(command: &mut tokio::process::Command) -> Result<String> {
    let program = program();
    command
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(ANSWER_TIMEOUT, command.output())
        .await
        .map_err(|_| {
            anyhow!(
                "modesty-evolve gave no answer in {} s",
                ANSWER_TIMEOUT.as_secs()
            )
        })?
        .with_context(|| {
            format!(
                "{} cannot run; install it with scripts/evolve/install.sh",
                program.display()
            )
        })?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    if output.status.success() {
        Ok(text(&output.stdout))
    } else {
        Err(anyhow!("{}", text(&output.stderr)))
    }
}

/// What the owner reads before deciding. An error means that the change cannot go live.
pub async fn describe(change: &str) -> Result<String> {
    check_name(change)?;
    call(tokio::process::Command::new(program()).args(["card", change])).await
}

/// Schedule the switch. `card` is the text that was approved: `modesty-evolve` refuses when the
/// change is no longer the one it describes.
pub(crate) async fn start(
    session_id: &str,
    change: &str,
    rollback: bool,
    card: &str,
) -> Result<String> {
    check_name(change)?;
    let verb = if rollback { "rollback" } else { "switch" };
    call(
        tokio::process::Command::new(program())
            .args([verb, change, "--session", session_id])
            .env("MODESTY_EVOLVE_APPROVED", change)
            .env("MODESTY_EVOLVE_CARD", card),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::check_name;

    #[test]
    fn only_plain_names_reach_the_command_line() {
        for good in ["harness", "engine-kv-pages", "harness-fix-2"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", "--session", "../x", "a b", "A", "x;y", &"a".repeat(61)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }
}
