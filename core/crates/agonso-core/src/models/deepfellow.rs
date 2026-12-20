//! DeepFellow Infra: the base inference server Agonso looks for first.
//!
//! DeepFellow Infra runs models on the machine's GPUs (vLLM, SGLang, Ollama,
//! MLX, …) behind one OpenAI-compatible API on port 8086, and wants its API
//! key (`infra_api_key`) on every request.
//!
//! * [`identify`] recognizes it without a key: `GET /health` answers `"OK"`
//!   and its OpenAPI document lists its own endpoints.
//! * [`find_install`] reads where the `deepfellow` CLI installed it
//!   (`~/.deepfellow/infra`): its port, and the API key, from the Infra's
//!   `storage/config.json` (newer versions) or the installation's `.env`.
//!   The key is used on this machine only: requests from the circle reach the
//!   server through this machine, which adds it (like Local MLX's key).
//! * A key the user gave (`agonso models key deepfellow <key>`) wins over the
//!   installation's.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

/// Provider id, also the service name when shared.
pub const ID: &str = "deepfellow";
pub const NAME: &str = "DeepFellow Infra";
/// The port the Infra listens on unless its installation says otherwise.
pub const DEFAULT_PORT: u16 = 8086;

/// What the `deepfellow` CLI's installation of the Infra on this machine says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    /// Port on this machine (`DF_INFRA_PORT`).
    pub port: u16,
    /// The Infra's API key, if it can be read.
    pub api_key: Option<String>,
    /// Where it was found (for messages).
    pub dir: PathBuf,
}

/// The installation in `<home>/.deepfellow/infra`, if there is one.
pub fn find_install(home: &Path) -> Option<Install> {
    let dir = home.join(".deepfellow").join("infra");
    let env = std::fs::read_to_string(dir.join(".env")).ok()?;
    let env = parse_env(&env);
    let port = env
        .get("DF_INFRA_PORT")
        .and_then(|p| p.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    // Newer Infras keep the key in their dynamic configuration, which wins.
    let storage = env
        .get("DF_INFRA_STORAGE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("storage"));
    let api_key = key_from_storage(&storage)
        .or_else(|| env.get("DF_INFRA_API_KEY").cloned())
        .filter(|k| !k.trim().is_empty());
    Some(Install { port, api_key, dir })
}

/// The installation in the user's home folder.
pub fn find_user_install() -> Option<Install> {
    std::env::var_os("HOME").and_then(|home| find_install(Path::new(&home)))
}

fn key_from_storage(storage: &Path) -> Option<String> {
    let text = std::fs::read_to_string(storage.join("config.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    // `{"config": {"infra_api_key": …}}`, or the fields at the top level.
    let config = value.get("config").unwrap_or(&value);
    config
        .get("infra_api_key")
        .and_then(|k| k.as_str())
        .map(str::to_string)
        .filter(|k| !k.is_empty())
}

/// `KEY=value` lines of a dotenv file (comments and blank lines skipped,
/// surrounding quotes removed).
fn parse_env(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let l = l.strip_prefix("export ").unwrap_or(l);
            let (key, value) = l.split_once('=')?;
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            Some((key.trim().to_string(), value.to_string()))
        })
        .collect()
}

/// Whether DeepFellow Infra answers on `127.0.0.1:<port>` (no key needed).
pub async fn identify(port: u16) -> bool {
    crate::util::install_crypto_provider();
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .build()
    else {
        return false;
    };
    let base = format!("http://127.0.0.1:{port}");
    let health = async {
        let response = client.get(format!("{base}/health")).send().await.ok()?;
        let body: serde_json::Value = response.json().await.ok()?;
        Some(body.as_str() == Some("OK"))
    };
    let openapi = async {
        let response = client
            .get(format!("{base}/openapi.json"))
            .send()
            .await
            .ok()?;
        let body: serde_json::Value = response.json().await.ok()?;
        Some(looks_like_infra(&body))
    };
    let (health, openapi) = tokio::join!(health, openapi);
    health == Some(true) && openapi == Some(true)
}

/// The Infra's OpenAPI document: OpenAI endpoints next to its own.
fn looks_like_infra(openapi: &serde_json::Value) -> bool {
    let Some(paths) = openapi.get("paths").and_then(|p| p.as_object()) else {
        return false;
    };
    ["/v1/models", "/health", "/info", "/custom", "/mcp"]
        .iter()
        .all(|p| paths.contains_key(*p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_cli_installation() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".deepfellow/infra");
        std::fs::create_dir_all(dir.join("storage")).unwrap();
        std::fs::write(
            dir.join(".env"),
            "# Docker Compose Environment Variables\nDF_INFRA_PORT=8087\nDF_INFRA_API_KEY=\"from-env\"\n",
        )
        .unwrap();
        let install = find_install(home.path()).unwrap();
        assert_eq!(install.port, 8087);
        assert_eq!(install.api_key.as_deref(), Some("from-env"));

        // A newer Infra keeps it in its own configuration, which wins.
        std::fs::write(
            dir.join("storage/config.json"),
            r#"{"schema_version":1,"config":{"infra_api_key":"from-storage"}}"#,
        )
        .unwrap();
        assert_eq!(
            find_install(home.path()).unwrap().api_key.as_deref(),
            Some("from-storage")
        );

        // Storage elsewhere (DF_INFRA_STORAGE_DIR), port by default.
        let elsewhere = home.path().join("df-storage");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(
            elsewhere.join("config.json"),
            r#"{"infra_api_key":"elsewhere"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".env"),
            format!("DF_INFRA_STORAGE_DIR={}\n", elsewhere.display()),
        )
        .unwrap();
        let install = find_install(home.path()).unwrap();
        assert_eq!(install.port, DEFAULT_PORT);
        assert_eq!(install.api_key.as_deref(), Some("elsewhere"));
    }

    #[test]
    fn no_installation_no_key() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(find_install(home.path()), None);
        let dir = home.path().join(".deepfellow/infra");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".env"), "DF_INFRA_API_KEY=\n").unwrap();
        assert_eq!(find_install(home.path()).unwrap().api_key, None);
    }

    #[test]
    fn recognizes_its_openapi_document() {
        let infra = serde_json::json!({"paths": {"/v1/models": {}, "/health": {}, "/info": {}, "/custom": {}, "/mcp": {}, "/v1/chat/completions": {}}});
        assert!(looks_like_infra(&infra));
        let other = serde_json::json!({"paths": {"/v1/models": {}, "/health": {}}});
        assert!(!looks_like_infra(&other));
    }
}
