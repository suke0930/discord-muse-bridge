mod connection;
mod ensure;
mod monitor;

use anyhow::{Context, Result, anyhow, bail, ensure};
use muse_bridge_client::ipc;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Read},
    path::Path,
    process::ExitCode,
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    endpoint: String,
    wait_timeout_secs: Option<i64>,
}

fn load_config(path: &Path) -> Result<Config> {
    let config: Config =
        toml::from_str(&fs::read_to_string(path)?).map_err(|_| anyhow!("invalid client config"))?;
    ipc::wait_timeout(config.wait_timeout_secs)?;
    Ok(config)
}

fn settings(path: &Path, override_key: Option<String>) -> Result<(String, String)> {
    let config = load_config(path)?;
    let key = match override_key {
        Some(value) => value,
        None => secret(path.parent().context("invalid config path")?)?,
    };
    ensure!(
        key.len() >= 32 && key.bytes().all(|b| b.is_ascii_graphic()),
        "invalid BRIDGE_SECRET"
    );
    let endpoint = config.endpoint;
    ensure!(
        endpoint.starts_with("ws://") || endpoint.starts_with("wss://"),
        "expected ws:// or wss:// endpoint"
    );
    Ok((endpoint, key))
}

fn secret(dir: &Path) -> Result<String> {
    let path = dir.join(".env");
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(&path)?;
    ensure!(
        meta.is_file()
            && meta.uid() == rustix::process::geteuid().as_raw()
            && meta.mode() & 0o077 == 0,
        ".env must be private (0600) and owned by the client user"
    );
    let invalid = |_| anyhow!("invalid .env");
    for entry in dotenvy::from_path_iter(path).map_err(invalid)? {
        let (key, value) = entry.map_err(invalid)?;
        if key == "BRIDGE_SECRET" {
            return Ok(value);
        }
    }
    bail!("missing BRIDGE_SECRET")
}

fn replies(cmd: &str, data: Value) -> Result<(Vec<u64>, Value)> {
    let mut entries = match data {
        Value::Array(values) => values,
        entry => vec![entry],
    };
    ensure!((1..=100).contains(&entries.len()), "invalid batch size");
    let mut ids = Vec::new();
    for entry in &mut entries {
        let item = entry["item"].as_u64().context("invalid item")?;
        ensure!(!ids.contains(&item), "duplicate item");
        ids.push(item);
        if cmd == "silent" {
            entry["silent"] = json!(true);
        }
    }
    Ok((ids, Value::Array(entries)))
}

fn reaction_result(results: &[Value], item: u64, emoji: &str) -> Option<Value> {
    let [row] = results else { return None };
    if row["item"] != item {
        return None;
    }
    // A lost response may leave us with the input spelling rather than the canonical one.
    let key = emoji.replace('\u{fe0f}', "");
    let (name, status) = row["reactions"]
        .as_object()?
        .iter()
        .find(|(name, _)| name.replace('\u{fe0f}', "") == key)?;
    match status.as_str()? {
        "reacted" | "failed" | "unknown" | "blocked" => {
            Some(json!({"item":item,"emoji":name,"status":status}))
        }
        _ => None,
    }
}

async fn submit(dir: &Path, cmd: &str) -> Result<Value> {
    let mut input = Vec::new();
    io::stdin().take(1_048_577).read_to_end(&mut input)?;
    ensure!(input.len() <= 1_048_576, "input too large");
    let data: Value = serde_json::from_slice(&input).map_err(|_| anyhow!("invalid input JSON"))?;
    let mut reaction = None;
    let (ids, payload) = if cmd == "react" {
        let item = data["item"]
            .as_u64()
            .context("expected one reaction object")?;
        reaction = Some(data["emoji"].as_str().context("missing emoji")?.to_owned());
        (vec![item], data)
    } else {
        replies(cmd, data)?
    };
    // A lost submit response is ambiguous. Only read statuses from this point on.
    let sent = ipc::request(dir, cmd, payload).await;
    if let Ok(result) = &sent
        && result.get("error").is_some()
        && (result["error"] != "disconnected" || result["submitted"] == false)
    {
        return sent;
    }
    let mut last = if reaction.is_some() {
        json!({"item":ids[0],"error":"unconfirmed"})
    } else {
        json!({"ack":false,"items":ids,"error":"unconfirmed"})
    };
    for attempt in 0..=4 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(1 << (attempt - 1))).await;
        }
        let Ok(mut state) = ipc::request(dir, "status", json!(ids)).await else {
            continue;
        };
        let Some(results) = state["results"].as_array() else {
            continue;
        };
        if let Some(emoji) = &reaction {
            if let Some(result) = reaction_result(results, ids[0], emoji) {
                return Ok(result);
            }
            continue;
        }
        let done = results.len() == ids.len()
            && results.iter().zip(&ids).all(|(row, id)| {
                row["item"] == *id
                    && matches!(
                        row["status"].as_str(),
                        Some(
                            "replied" | "silent" | "failed" | "unknown" | "blocked" | "loop_capped"
                        )
                    )
            });
        state["ack"] = json!(done);
        if done {
            return Ok(state);
        }
        last = state;
    }
    Ok(last)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<ExitCode> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [flag, path, cmd, extra @ ..] = args.as_slice() else {
        bail!(
            "usage: muse-bridge-client --config PATH run|ensure|wait|check|monitor|observe|read|react|reply|silent|status [ITEM ... | --before ITEM]"
        )
    };
    ensure!(
        flag == "--config" && (cmd == "status" || extra.is_empty()),
        "invalid arguments"
    );
    let path = Path::new(path);
    let dir = path.parent().context("invalid config path")?;
    let response = match cmd.as_str() {
        "run" => {
            let (endpoint, key) = settings(path, env::var("BRIDGE_SECRET").ok())?;
            if endpoint.starts_with("ws://") {
                eprintln!(
                    "warning: ws:// sends credentials and messages in plaintext; use only on a trusted private link"
                );
            }
            let (tx, rx) = tokio::sync::mpsc::channel(16);
            tokio::select! {
                biased;
                result = ipc::serve(dir,tx) => result?,
                result = connection::run(&endpoint,&key,rx) => result?,
            }
            return Ok(ExitCode::SUCCESS);
        }
        "ensure" => ensure::ensure(path).await?,
        "reply" | "silent" | "react" => submit(dir, cmd).await?,
        "status" if !extra.is_empty() => {
            let data = match extra {
                [flag, id] if flag == "--before" => json!(id.parse::<u64>()?),
                ids => json!(
                    ids.iter()
                        .map(|s| s.parse::<u64>())
                        .collect::<Result<Vec<_>, _>>()?
                ),
            };
            ipc::request(dir, cmd, data).await?
        }
        "wait" => ipc::request(dir, cmd, json!(load_config(path)?.wait_timeout_secs)).await?,
        "read" | "check" | "monitor" | "observe" | "status" => {
            ipc::request(dir, cmd, Value::Null).await?
        }
        _ => bail!("unknown command"),
    };
    println!("{response}");
    Ok(if response["timeout"] == true {
        ExitCode::from(2)
    } else if response.get("error").is_some()
        || response["ack"] == false
        || (cmd == "react" && response["status"] != "reacted")
    {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_timeout_from_seat_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let endpoint = "endpoint = 'wss://bridge.example.org'\n";
        for (setting, expected) in [("", 3600), ("wait_timeout_secs = 43200", 43200)] {
            fs::write(&path, format!("{endpoint}{setting}")).unwrap();
            let config = load_config(&path).unwrap();
            assert_eq!(
                ipc::wait_timeout(config.wait_timeout_secs)
                    .unwrap()
                    .as_secs(),
                expected
            );
        }
        for value in ["59", "86401", "60.5", "'3600'"] {
            fs::write(&path, format!("{endpoint}wait_timeout_secs = {value}")).unwrap();
            assert!(load_config(&path).is_err());
        }
    }
}
