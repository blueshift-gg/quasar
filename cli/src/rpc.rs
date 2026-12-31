//! Lightweight synchronous Solana JSON-RPC client and Solana CLI config resolution.

use {
    crate::{
        build::poll_delay,
        error::CliError,
        pmp::{extract_tx_signature, parse_address},
    },
    base64::Engine as _,
    serde_json::{Value, json},
    solana_address::Address,
    std::{
        fs,
        path::{Path, PathBuf},
        time::{Duration, Instant},
    },
    ureq::Agent,
};

const MAINNET_RPC_URL: &str = "https://api.mainnet-beta.solana.com";
const DEVNET_RPC_URL: &str = "https://api.devnet.solana.com";
const TESTNET_RPC_URL: &str = "https://api.testnet.solana.com";
const LOCALHOST_RPC_URL: &str = "http://127.0.0.1:8899";

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(90);
const CONFIRM_POLL_INTERVAL: Duration = Duration::from_millis(400);

/// 20 MiB RPC body cap: covers a full 10 MiB Solana account after base64 + JSON framing (~13.4 MiB).
const RPC_MAX_BODY_BYTES: u64 = 20 * 1024 * 1024;

/// Account snapshot returned by `getAccountInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountInfo {
    pub lamports: u64,
    pub owner: Address,
    pub executable: bool,
    pub data: Vec<u8>,
}

/// Latest confirmed blockhash and its expiry block height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatestBlockhash {
    pub blockhash: [u8; 32],
    pub last_valid_block_height: u64,
}

/// Minimal parsed subset of `~/.config/solana/cli/config.yml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SolanaCliConfig {
    pub json_rpc_url: Option<String>,
    pub keypair_path: Option<PathBuf>,
}

impl SolanaCliConfig {
    /// Load Solana CLI config from `~/.config/solana/cli/config.yml`
    /// (matching Agave's default config location). Missing files yield defaults.
    pub fn load() -> Self {
        let Some(path) = solana_config_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(contents) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&contents)
    }

    /// Parse simple `key: value` lines from Solana's YAML config file.
    pub fn parse(yaml: &str) -> Self {
        let mut config = Self::default();
        for raw_line in yaml.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, val)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let val = strip_yaml_quotes(val.trim());
            if val.is_empty() {
                continue;
            }
            match key {
                "json_rpc_url" => config.json_rpc_url = Some(val.to_string()),
                "keypair_path" => config.keypair_path = Some(expand_tilde(val)),
                _ => {}
            }
        }
        config
    }
}

fn strip_yaml_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::home_dir()
}

/// Expand leading `~/` against the user's home directory.
pub fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    if path == "~"
        && let Some(home) = home_dir()
    {
        return home;
    }
    PathBuf::from(path)
}

fn solana_config_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".config/solana/cli/config.yml"))
}

/// Resolve an explicit cluster moniker/URL or fall back to Solana CLI config / Agave default.
pub fn resolve_rpc_url(explicit: Option<&str>) -> Result<String, CliError> {
    let raw = match explicit {
        Some(url) => url.trim().to_string(),
        None => SolanaCliConfig::load().json_rpc_url.unwrap_or_else(|| MAINNET_RPC_URL.to_string()),
    };
    normalize_cluster_url(&raw)
}

/// Map Solana CLI cluster monikers (`m`, `d`, `t`, `l`, etc.) to their RPC URLs.
pub fn normalize_cluster_url(raw: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    match trimmed {
        "m" | "mainnet" | "mainnet-beta" => Ok(MAINNET_RPC_URL.to_string()),
        "d" | "devnet" => Ok(DEVNET_RPC_URL.to_string()),
        "t" | "testnet" => Ok(TESTNET_RPC_URL.to_string()),
        "l" | "localhost" | "localnet" => Ok(LOCALHOST_RPC_URL.to_string()),
        url if url.starts_with("http://") || url.starts_with("https://") => Ok(url.to_string()),
        other => Err(CliError::message(format!(
            "invalid cluster URL \"{other}\": expected http(s)://... or a cluster moniker \
             (mainnet-beta, devnet, testnet, localhost)"
        ))),
    }
}

/// Resolve an explicit keypair path or fall back to Solana CLI config / `~/.config/solana/id.json`.
pub fn resolve_keypair_path(explicit: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(path) = explicit {
        return Ok(expand_tilde(&path.to_string_lossy()));
    }
    if let Some(configured) = SolanaCliConfig::load().keypair_path {
        return Ok(configured);
    }
    home_dir().map(|h| h.join(".config/solana/id.json")).ok_or_else(|| {
        CliError::message(
            "could not determine default Solana keypair path; pass --keypair explicitly",
        )
    })
}

/// Synchronous JSON-RPC client for Solana clusters.
pub struct RpcClient {
    url: String,
    agent: Agent,
}

impl RpcClient {
    pub fn new(url: impl Into<String>) -> Self {
        // Use ring rather than rustls's default aws-lc-rs provider to avoid requiring cmake.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = Agent::config_builder()
            .timeout_global(Some(RPC_TIMEOUT))
            .http_status_as_error(false)
            .build();
        Self { url: url.into(), agent: config.into() }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    fn call(&self, method: &'static str, params: Value) -> Result<Value, CliError> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let payload = serde_json::to_string(&body)
            .map_err(|e| CliError::json_serialize("JSON-RPC request", e))?;

        let mut response = self
            .agent
            .post(&self.url)
            .header("Content-Type", "application/json")
            .send(payload.as_str())
            .map_err(|e| {
                CliError::message(format!("RPC request {method} to {} failed: {e}", self.url))
            })?;

        let status = response.status().as_u16();
        let text =
            response.body_mut().with_config().limit(RPC_MAX_BODY_BYTES).read_to_string().map_err(
                |e| CliError::message(format!("failed to read RPC response for {method}: {e}")),
            )?;

        if !(200..300).contains(&status) {
            return Err(CliError::message(format!(
                "RPC {method} returned HTTP {status}: {}",
                text.trim()
            )));
        }

        let parsed: Value = serde_json::from_str(&text)
            .map_err(|e| CliError::json_parse(format!("RPC response for {method}"), e))?;

        if let Some(err) = parsed.get("error")
            && !err.is_null()
        {
            return Err(CliError::rpc_rejected(method, format_rpc_error(err)));
        }

        parsed
            .get("result")
            .cloned()
            .ok_or_else(|| CliError::message(format!("RPC {method} response missing `result`")))
    }

    /// Fetch an account's lamports, owner, executable flag, and raw bytes.
    pub fn get_account_info(&self, address: &Address) -> Result<Option<AccountInfo>, CliError> {
        let result = self.call(
            "getAccountInfo",
            json!([
                address.to_string(),
                { "encoding": "base64", "commitment": "confirmed" }
            ]),
        )?;

        let value = match result.get("value") {
            Some(v) if !v.is_null() => v,
            _ => return Ok(None),
        };

        let lamports = value
            .get("lamports")
            .and_then(Value::as_u64)
            .ok_or_else(|| CliError::message("getAccountInfo response missing `lamports`"))?;
        let owner_str = value
            .get("owner")
            .and_then(Value::as_str)
            .ok_or_else(|| CliError::message("getAccountInfo response missing `owner`"))?;
        let owner = parse_address(owner_str)?;
        let executable = value.get("executable").and_then(Value::as_bool).unwrap_or(false);

        let data_b64 = value
            .get("data")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .ok_or_else(|| CliError::message("getAccountInfo response missing base64 `data`"))?;
        let data = base64::engine::general_purpose::STANDARD
            .decode(data_b64)
            .map_err(|e| CliError::message(format!("invalid base64 account data from RPC: {e}")))?;

        Ok(Some(AccountInfo { lamports, owner, executable, data }))
    }

    /// Query the minimum rent-exempt balance in lamports for an account of `data_len` bytes.
    pub fn get_minimum_balance_for_rent_exemption(&self, data_len: usize) -> Result<u64, CliError> {
        let result = self.call(
            "getMinimumBalanceForRentExemption",
            json!([data_len, { "commitment": "confirmed" }]),
        )?;
        result.as_u64().ok_or_else(|| CliError::message("invalid rent exemption response from RPC"))
    }

    /// Fetch the latest confirmed blockhash and its `lastValidBlockHeight`.
    pub fn get_latest_blockhash(&self) -> Result<LatestBlockhash, CliError> {
        let result = self.call("getLatestBlockhash", json!([{ "commitment": "confirmed" }]))?;
        let val = result
            .get("value")
            .ok_or_else(|| CliError::message("getLatestBlockhash response missing `value`"))?;
        let blockhash_str = val
            .get("blockhash")
            .and_then(Value::as_str)
            .ok_or_else(|| CliError::message("getLatestBlockhash response missing `blockhash`"))?;
        let last_valid_block_height =
            val.get("lastValidBlockHeight").and_then(Value::as_u64).unwrap_or(u64::MAX);
        let bytes = bs58::decode(blockhash_str)
            .into_vec()
            .map_err(|e| CliError::message(format!("invalid blockhash from RPC: {e}")))?;
        let blockhash: [u8; 32] =
            bytes.try_into().map_err(|_| CliError::message("RPC blockhash was not 32 bytes"))?;
        Ok(LatestBlockhash { blockhash, last_valid_block_height })
    }

    /// Query the current confirmed block height.
    pub fn get_block_height(&self) -> Result<u64, CliError> {
        let result = self.call("getBlockHeight", json!([{ "commitment": "confirmed" }]))?;
        result.as_u64().ok_or_else(|| CliError::message("invalid getBlockHeight response from RPC"))
    }

    /// Submit a signed wire transaction and wait until it confirms or its blockhash expires.
    pub fn send_and_confirm_transaction(
        &self,
        tx_bytes: &[u8],
        last_valid_block_height: u64,
    ) -> Result<String, CliError> {
        let local_sig = extract_tx_signature(tx_bytes)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(tx_bytes);

        let send_res = self.call(
            "sendTransaction",
            json!([
                encoded,
                {
                    "encoding": "base64",
                    "preflightCommitment": "confirmed",
                    "maxRetries": 5
                }
            ]),
        );

        let signature = match send_res {
            Ok(result) => result.as_str().map(str::to_owned).unwrap_or(local_sig),
            Err(send_err) => {
                // Propagate JSON-RPC simulation/preflight rejections immediately; if the HTTP
                // response dropped after landing, poll until confirmation or blockhash expiry.
                if matches!(send_err, CliError::RpcRejected { .. }) {
                    return Err(send_err);
                }
                if self.confirm_signature(&local_sig, last_valid_block_height).is_ok() {
                    return Ok(local_sig);
                }
                return Err(send_err);
            }
        };

        self.confirm_signature(&signature, last_valid_block_height)?;
        Ok(signature)
    }

    /// Single-shot status check: returns `Ok(Some(()))` if confirmed/finalized,
    /// `Err(CliError::TransactionFailed)` if failed on-chain, or `Ok(None)` if pending.
    fn check_signature_status(&self, signature: &str) -> Result<Option<()>, CliError> {
        let result = self.call(
            "getSignatureStatuses",
            json!([[signature], { "searchTransactionHistory": true }]),
        )?;
        let status = result.get("value").and_then(Value::as_array).and_then(|a| a.first());

        if let Some(status) = status
            && !status.is_null()
        {
            if let Some(err) = status.get("err")
                && !err.is_null()
            {
                return Err(CliError::transaction_failed(signature, err.to_string()));
            }
            let conf = status.get("confirmationStatus").and_then(Value::as_str);
            if matches!(conf, Some("confirmed" | "finalized")) {
                return Ok(Some(()));
            }
        }
        Ok(None)
    }

    fn confirm_signature(
        &self,
        signature: &str,
        last_valid_block_height: u64,
    ) -> Result<(), CliError> {
        let deadline = Instant::now() + CONFIRM_TIMEOUT;

        loop {
            let last_poll_err = match self.check_signature_status(signature) {
                Ok(Some(())) => return Ok(()),
                Ok(None) => None,
                Err(err @ CliError::TransactionFailed { .. }) => return Err(err),
                Err(err) => Some(err),
            };

            if last_valid_block_height < u64::MAX
                && let Ok(height) = self.get_block_height()
                && height > last_valid_block_height
            {
                if let Ok(Some(())) = self.check_signature_status(signature) {
                    return Ok(());
                }
                return Err(CliError::message(format!(
                    "transaction {signature} expired (block height {height} exceeded \
                     lastValidBlockHeight {last_valid_block_height})"
                )));
            }

            if Instant::now() >= deadline {
                let detail =
                    last_poll_err.map(|e| format!(" (last RPC error: {e})")).unwrap_or_default();
                return Err(CliError::message(format!(
                    "timed out waiting for transaction {signature} to confirm{detail}"
                )));
            }
            poll_delay(CONFIRM_POLL_INTERVAL);
        }
    }
}

fn format_rpc_error(err: &Value) -> String {
    let message = err.get("message").and_then(Value::as_str).unwrap_or("unknown RPC error");
    let logs = err
        .get("data")
        .and_then(|d| d.get("logs"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n    "))
        .filter(|s| !s.is_empty());

    match logs {
        Some(logs) => format!("{message}\n  Program logs:\n    {logs}"),
        None => message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_cluster_monikers_and_urls() {
        assert_eq!(normalize_cluster_url("m").unwrap(), MAINNET_RPC_URL);
        assert_eq!(normalize_cluster_url("mainnet-beta").unwrap(), MAINNET_RPC_URL);
        assert_eq!(normalize_cluster_url("d").unwrap(), DEVNET_RPC_URL);
        assert_eq!(normalize_cluster_url("devnet").unwrap(), DEVNET_RPC_URL);
        assert_eq!(normalize_cluster_url("t").unwrap(), TESTNET_RPC_URL);
        assert_eq!(normalize_cluster_url("l").unwrap(), LOCALHOST_RPC_URL);
        assert_eq!(normalize_cluster_url("localnet").unwrap(), LOCALHOST_RPC_URL);
        assert_eq!(
            normalize_cluster_url("https://rpc.example.com").unwrap(),
            "https://rpc.example.com"
        );
        assert!(normalize_cluster_url("ftp://example.com").is_err());
    }

    #[test]
    fn parses_solana_cli_yaml_config() {
        let yaml = r#"
---
json_rpc_url: "https://api.devnet.solana.com"
websocket_url: ""
keypair_path: '/tmp/my-wallet.json'
address_labels:
  "11111111111111111111111111111111": System Program
commitment: confirmed
"#;
        let cfg = SolanaCliConfig::parse(yaml);
        assert_eq!(cfg.json_rpc_url.as_deref(), Some("https://api.devnet.solana.com"));
        assert_eq!(cfg.keypair_path.as_deref(), Some(Path::new("/tmp/my-wallet.json")));
    }
}
