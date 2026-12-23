use crate::db;
use crate::models::{Agent, Config, DiscoveredModel, Model, Provider, ProviderType, UsageConfig};
use crate::pi_io;
use crate::services::{self, UsageKind, UsageResult};
use indexmap::IndexMap;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

fn fmt_anyhow(err: anyhow::Error) -> String {
    err.chain()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join(": ")
}

#[tauri::command]
pub fn debug_log(message: String) {
    eprintln!("[frontend] {}", message);
}

/// SQLite settings key for a provider's billing/usage query kinds
/// (JSON array of kind strings, e.g. `["balance:deepseek"]`).
fn usage_kinds_key(provider_name: &str) -> String {
    format!("usage_kinds:{provider_name}")
}

fn usage_config_key(provider_name: &str) -> String {
    format!("usage_config:{provider_name}")
}

/// Merge per-provider `usage_kinds` into a loaded config: explicit SQLite
/// settings first, host-based detection as fallback so existing installs get
/// billing support automatically. The field never enters config.toml.
fn merge_usage_kinds(config: &mut Config) {
    for p in config.providers.values_mut() {
        let from_settings = db::get_setting_pub(&usage_kinds_key(&p.name))
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .filter(|v| !v.is_empty());
        p.usage_kinds = from_settings.or_else(|| {
            let kinds = services::detect_provider(&resolve_base_url(p));
            if kinds.is_empty() {
                None
            } else {
                Some(kinds.iter().map(|k| k.as_str().to_string()).collect())
            }
        });
        // Same pattern for the panel-edited usage config.
        p.usage_config = db::get_setting_pub(&usage_config_key(&p.name))
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<UsageConfig>(&s).ok());
    }
}

fn load_pi_native_config() -> Result<Config, String> {
    let file = pi_io::load_pi_models().map_err(fmt_anyhow)?;
    let mut config = pi_io::pi_file_to_config(&file);
    if config.default_model.is_none() {
        if let Ok(settings) = pi_io::load_pi_settings() {
            if let (Some(provider), Some(model_id)) =
                (settings.default_provider, settings.default_model)
            {
                if let Some(alias) = config
                    .models
                    .values()
                    .find(|m| m.provider == provider && m.model == model_id)
                {
                    config.default_model = Some(alias.alias.clone());
                }
            }
        }
    }
    Ok(config)
}

/// Cached `load_agent_config_command` results, keyed by agent. The full load
/// parses config.toml, reads all of SQLite and runs `merge_usage_kinds` (two
/// settings reads per provider); a usage-card wall triggers one load per
/// provider card, so caching turns N loads into one. Entries are validated
/// against the db generation counter (bumped by every write path in db.rs)
/// plus the config.toml file stamp (catches edits made outside the app, e.g.
/// the CLI's /provider command).
static CONFIG_CACHE: Mutex<Option<HashMap<String, (u64, Option<(u64, u64)>, Config)>>> =
    Mutex::new(None);

/// (mtime_ms, len) of the authoritative on-disk config file for the agent, or
/// None when the file is absent / the agent has no authoritative file (Pi is
/// SQLite-first, so the db generation alone covers it).
fn config_file_stamp(agent: &Agent) -> Option<(u64, u64)> {
    match agent {
        Agent::KimiCode => {
            let md = std::fs::metadata(crate::kimi_code_io::kimi_code_config_path()).ok()?;
            let mtime_ms = md
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis() as u64;
            Some((mtime_ms, md.len()))
        }
        Agent::Pi => None,
    }
}

#[tauri::command]
pub fn load_agent_config_command(agent: Agent) -> Result<Config, String> {
    let stamp = config_file_stamp(&agent);
    let gen = db::generation();
    let key = agent.as_str().to_string();

    {
        let guard = CONFIG_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = guard.as_ref() {
            if let Some((cached_gen, cached_stamp, config)) = map.get(&key) {
                if *cached_gen == gen && *cached_stamp == stamp {
                    return Ok(config.clone());
                }
            }
        }
    }

    let config = load_agent_config_uncached(agent)?;
    let mut guard = CONFIG_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .insert(key, (gen, stamp, config.clone()));
    Ok(config)
}

fn load_agent_config_uncached(agent: Agent) -> Result<Config, String> {
    // Load Kimi Switch's own SQLite database (metadata + migration fallback).
    let db_config = db::load_config(&agent).ok();

    let mut config = match agent {
        Agent::KimiCode => {
            // config.toml is the authoritative source for provider/model data
            // because the user can add or edit providers at any time via the
            // CLI's /provider command. SQLite only enriches with Kimi
            // Switch-private metadata (note, official_url, icons) and fills
            // gaps when config.toml is incomplete.
            let mut config = crate::kimi_code_io::load_kimi_code_config_as_config()
                .map_err(fmt_anyhow)?;

            if let Some(db) = &db_config {
                // Enrich config.toml providers with SQLite metadata.
                for (name, p) in config.providers.iter_mut() {
                    if let Some(db_p) = db.providers.get(name) {
                        p.note = db_p.note.clone();
                        p.official_url = db_p.official_url.clone();
                        // Restore Kimi Switch metadata that does not live in
                        // the agent's config.toml.
                        p.icon = db_p.icon.clone();
                        p.icon_color = db_p.icon_color.clone();
                        // The per-provider `default_model` is an official Kimi
                        // Code field carried in raw_other, so config.toml wins
                        // whenever it defines one. SQLite only backfills it for
                        // rows saved while it was still stored as
                        // Kimi-Switch-private data.
                        if p.raw_other.get("default_model").is_none() {
                            if let Some(dm) = db_p.raw_other.get("default_model") {
                                match &mut p.raw_other {
                                    serde_json::Value::Object(obj) => {
                                        obj.insert("default_model".to_string(), dm.clone());
                                    }
                                    _ => {
                                        let mut obj = serde_json::Map::new();
                                        obj.insert("default_model".to_string(), dm.clone());
                                        p.raw_other = serde_json::Value::Object(obj);
                                    }
                                }
                            }
                        }
                    }
                }
                // Migration safety: include providers/models that exist in
                // SQLite but not in config.toml (e.g. after upgrading from the
                // old single-provider-write behaviour). Models whose provider
                // no longer exists anywhere are skipped — they can never be
                // shown or selected in the UI, and merging them back would
                // resurrect zombie `[models."old-name/..."]` entries into
                // config.toml on the next save.
                for (name, p) in &db.providers {
                    config.providers.entry(name.clone()).or_insert_with(|| p.clone());
                }
                for (alias, m) in &db.models {
                    // A model's provider reference is provider_id-first with
                    // the legacy `provider` as fallback (same resolution as
                    // kimi_code_io's active-provider logic). A v2-only model
                    // carries an empty legacy `provider`, so checking only
                    // `m.provider` would wrongly skip it and drop a
                    // providerId-only model from SQLite fallback recovery.
                    let provider_ref = m
                        .provider_id
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(m.provider.as_str());
                    if !config.providers.contains_key(provider_ref) {
                        continue;
                    }
                    config.models.entry(alias.clone()).or_insert_with(|| m.clone());
                }
            }

            config
        }
        Agent::Pi => {
            // Pi: SQLite first, fall back to native config on first use.
            match db_config {
                Some(config) if !config.providers.is_empty() => config,
                _ => load_pi_native_config()?,
            }
        }
    };

    merge_usage_kinds(&mut config);
    Ok(config)
}

#[tauri::command]
pub fn save_agent_config_command(agent: Agent, config: Config) -> Result<(), String> {
    // Save the full Kimi Switch configuration to local SQLite.
    db::save_config(&agent, &config).map_err(fmt_anyhow)?;
    // For Kimi Code, config.toml is the authoritative provider store, so
    // persist changes there immediately — not only on activation. This
    // ensures edits (Ctrl+S) survive a restart even without switching.
    if matches!(agent, Agent::KimiCode) {
        crate::kimi_code_io::save_config_as_kimi_code(&config).map_err(fmt_anyhow)?;
    }
    // Persist usage_kinds to the SQLite settings table (never config.toml;
    // the field is skip_serializing and the TOML export is hand-built).
    // None / empty array → delete the key.
    for provider in config.providers.values() {
        let key = usage_kinds_key(&provider.name);
        match &provider.usage_kinds {
            Some(kinds) if !kinds.is_empty() => {
                let json = serde_json::to_string(kinds).map_err(|e| e.to_string())?;
                db::set_setting_pub(&key, &json).map_err(fmt_anyhow)?;
            }
            _ => db::delete_setting_pub(&key).map_err(fmt_anyhow)?,
        }
        let cfg_key = usage_config_key(&provider.name);
        match &provider.usage_config {
            Some(cfg) => {
                let json = serde_json::to_string(cfg).map_err(|e| e.to_string())?;
                db::set_setting_pub(&cfg_key, &json).map_err(fmt_anyhow)?;
            }
            None => db::delete_setting_pub(&cfg_key).map_err(fmt_anyhow)?,
        }
    }
    // Prune usage settings of providers that no longer exist (deleted in the
    // UI). The keys are agent-agnostic, so the live set includes the other
    // agent's providers too. If the other agent's config cannot be read we
    // skip this round entirely — pruning against an incomplete live set
    // could delete the other agent's still-live settings.
    {
        let other_agent = match agent {
            Agent::KimiCode => Agent::Pi,
            Agent::Pi => Agent::KimiCode,
        };
        let other_cfg = match db::load_config(&other_agent) {
            Ok(cfg) => cfg,
            Err(_) => return Ok(()),
        };
        let mut live: std::collections::HashSet<String> =
            config.providers.keys().cloned().collect();
        live.extend(other_cfg.providers.keys().cloned());
        db::prune_orphan_usage_settings(&live).map_err(fmt_anyhow)?;
    }
    Ok(())
}

#[tauri::command]
pub fn activate_agent_config_command(agent: Agent) -> Result<(), String> {
    match agent {
        Agent::KimiCode => {
            // No-op: save_agent_config_command already writes config.toml for
            // Kimi Code. Avoiding a second write here prevents a redundant disk
            // write + backup on every switch.
            Ok(())
        }
        Agent::Pi => {
            // Load the full config from SQLite and write only the active
            // provider to Pi's native config files.
            let config = db::load_config(&agent).map_err(fmt_anyhow)?;
            let active_config = build_active_config(&config);
            let file = pi_io::config_to_pi_file(&active_config);
            pi_io::save_pi_models(&file).map_err(fmt_anyhow)?;

            // Keep Pi's own default provider / model in sync so the switch is
            // actually picked up on the next `pi` run.
            let mut settings = pi_io::load_pi_settings().map_err(fmt_anyhow)?;
            if let Some((provider_name, model_id)) = active_provider_and_model(&active_config) {
                settings.default_provider = Some(provider_name);
                settings.default_model = Some(model_id);
            }
            pi_io::save_pi_settings(&settings).map_err(fmt_anyhow)
        }
    }
}

fn active_provider_and_model(config: &Config) -> Option<(String, String)> {
    let alias = config.default_model.as_ref()?;
    let model = config.models.get(alias)?;
    Some((model.provider.clone(), model.model.clone()))
}

fn build_active_config(config: &Config) -> Config {
    // Used only by Pi: writes only the provider explicitly marked as active
    // to Pi's native config so Pi follows Kimi Switch's selection instead of
    // falling back to another provider. Kimi Code does not use this — it
    // writes all providers and selects via default_model.
    let providers: IndexMap<String, Provider> = config
        .providers
        .iter()
        .filter(|(_, p)| p.active)
        .map(|(k, p)| (k.clone(), p.clone()))
        .collect();

    let active_provider_names: std::collections::HashSet<&str> = providers
        .values()
        .map(|p| p.name.as_str())
        .collect();

    let models: IndexMap<String, Model> = config
        .models
        .iter()
        .filter(|(_, m)| active_provider_names.contains(m.provider.as_str()))
        .map(|(k, m)| (k.clone(), m.clone()))
        .collect();

    Config {
        default_model: config.default_model.clone(),
        providers,
        models,
        raw_other: config.raw_other.clone(),
        imported_section_keys: config.imported_section_keys.clone(),
        // This narrowed config is Pi-only and never exported to a Kimi Code
        // config.toml, so no provider/model baseline applies to it.
        imported_provider_names: Vec::new(),
        imported_model_aliases: Vec::new(),
    }
}

#[tauri::command]
pub fn open_agent_config_dir(app: tauri::AppHandle, agent: Agent) -> Result<(), String> {
    let path = agent.config_dir();
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    let path_str = path.to_string_lossy().to_string();
    app.opener()
        .open_path(&path_str, None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Fetch available models from a provider's API.
#[tauri::command]
pub async fn list_provider_models(provider: Provider) -> Result<Vec<DiscoveredModel>, String> {
    let api_key = resolve_api_key(&provider)?
        .ok_or_else(|| format!("Provider '{}' has no API key configured", provider.name))?;

    let base = resolve_base_url(&provider);

    match provider.provider_type {
        ProviderType::Kimi | ProviderType::Openai | ProviderType::OpenaiResponses => {
            fetch_openai_models(&base, &api_key).await
        }
        ProviderType::Anthropic => fetch_anthropic_models(&base, &api_key).await,
        ProviderType::GoogleGenai => fetch_google_genai_models(&base, &api_key).await,
        ProviderType::Vertexai => Err("Vertex AI model discovery requires GCP project/location configuration and is not yet supported".to_string()),
        // Bedrock endpoints (AWS) have no OpenAI-compatible /v1/models route;
        // no AWS-specific discovery is attempted.
        ProviderType::Bedrock => Err("Bedrock model discovery is not supported".to_string()),
        ProviderType::Unknown(s) => Err(format!(
            "unsupported provider type for model discovery: {s}"
        )),
    }
}

/// Test reachability of a provider's base URL (cc-switch semantics):
/// any HTTP response counts as reachable; only network-layer errors fail.
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub status_code: Option<u16>,
    pub error: Option<String>,
}

#[tauri::command]
pub async fn test_connectivity(provider: Provider) -> Result<ConnectivityResult, String> {
    let base = resolve_base_url(&provider);
    if base.trim().is_empty() {
        return Ok(ConnectivityResult {
            ok: false,
            latency_ms: 0,
            status_code: None,
            error: Some("no base URL configured".to_string()),
        });
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;
    let start = std::time::Instant::now();
    match client.get(base.as_str()).send().await {
        Ok(resp) => Ok(ConnectivityResult {
            ok: true,
            latency_ms: start.elapsed().as_millis() as u64,
            status_code: Some(resp.status().as_u16()),
            error: None,
        }),
        Err(e) => Ok(ConnectivityResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            status_code: None,
            error: Some(if e.is_connect() {
                "connection refused / DNS failed".to_string()
            } else if e.is_timeout() {
                "request timed out".to_string()
            } else {
                e.to_string()
            }),
        }),
    }
}

/// `api_key_env` (kimi-code 2.0.0+): resolve the referenced environment
/// variable into the key itself. `Ok(None)` = the provider has no env-var
/// reference configured; `Err` = a reference that this process cannot satisfy.
///
/// The error is deterministic (re-exporting the variable is the only fix) and
/// names the provider plus the variable name — never a key value — so it is
/// safe to surface in the UI as-is.
fn resolve_api_key_env(provider: &Provider) -> Result<Option<String>, String> {
    let Some(env_name) = provider
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    match std::env::var(env_name) {
        Ok(value) if !value.trim().is_empty() => Ok(Some(value)),
        _ => Err(format!(
            "provider '{}' reads its API key from the environment variable \
             {env_name}, which is not set in this process",
            provider.name
        )),
    }
}

/// Static credential for a request: an `api_key_env` reference (resolved from
/// this process's environment) outranks a stored `api_key`, which outranks the
/// provider's `[providers.<name>.env]` entry for its type.
fn resolve_api_key(provider: &Provider) -> Result<Option<String>, String> {
    if provider.managed {
        return Ok(Some("managed".to_string()));
    }
    if let Some(key) = resolve_api_key_env(provider)? {
        return Ok(Some(key));
    }
    if let Some(key) = &provider.api_key {
        if !key.is_empty() {
            return Ok(Some(key.clone()));
        }
    }
    if let Some(env_key) = expected_api_key_key(&provider.provider_type) {
        if let Some(key) = provider.env.get(env_key).filter(|s| !s.is_empty()) {
            return Ok(Some(key.clone()));
        }
    }
    Ok(None)
}

fn resolve_base_url(provider: &Provider) -> String {
    provider
        .base_url
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            provider
                .provider_type
                .default_base_url()
                .unwrap_or("")
                .to_string()
        })
}

/// Well-known env var fallback for the API key per provider type; `None`
/// for unknown types (no well-known variable name to look up).
fn expected_api_key_key(provider_type: &ProviderType) -> Option<&'static str> {
    match provider_type {
        ProviderType::Kimi => Some("KIMI_API_KEY"),
        ProviderType::Anthropic => Some("ANTHROPIC_API_KEY"),
        ProviderType::Openai | ProviderType::OpenaiResponses => Some("OPENAI_API_KEY"),
        ProviderType::GoogleGenai => Some("GOOGLE_API_KEY"),
        ProviderType::Vertexai => Some("VERTEXAI_API_KEY"),
        ProviderType::Bedrock => None,
        ProviderType::Unknown(_) => None,
    }
}

// ── OpenAI-compatible /models endpoint (with pagination) ─────────────

async fn fetch_openai_models(base: &str, api_key: &str) -> Result<Vec<DiscoveredModel>, String> {
    #[derive(serde::Deserialize)]
    struct OaiModel {
        id: String,
    }
    #[derive(serde::Deserialize)]
    struct OaiList {
        data: Vec<OaiModel>,
        #[serde(default)]
        has_more: Option<bool>,
        #[serde(default)]
        last_id: Option<String>,
        #[serde(default)]
        next_page_token: Option<String>,
    }

    let client = reqwest::Client::new();
    let root = base.trim_end_matches('/').to_string();
    let mut url = format!("{}/models", root);
    let mut all: Vec<OaiModel> = Vec::new();
    const MAX_PAGES: usize = 50;

    for _ in 0..MAX_PAGES {
        let resp = client
            .get(&url)
            .bearer_auth(api_key)
            .send()
            .await
            .map_err(|e| format!("HTTP request to {} failed: {e}", url))?;
        if !resp.status().is_success() {
            return Err(format!("{} returned HTTP {}", url, resp.status()));
        }
        let body: OaiList = resp
            .json()
            .await
            .map_err(|e| format!("failed to parse response from {}: {e}", url))?;
        all.extend(body.data);

        // OpenAI cursor pagination: has_more + last_id → ?after=<last_id>
        if body.has_more.unwrap_or(false) {
            if let Some(last_id) = body.last_id.clone() {
                url = format!("{}/models?after={}", root, last_id);
                continue;
            }
        }
        // Token-based pagination: next_page_token → ?page_token=<token>
        if let Some(token) = body.next_page_token.clone() {
            if !token.is_empty() {
                url = format!("{}/models?page_token={}", root, token);
                continue;
            }
        }
        break;
    }

    let mut seen = std::collections::HashSet::new();
    Ok(all
        .into_iter()
        .filter(|m| seen.insert(m.id.clone()))
        .map(|m| DiscoveredModel {
            id: m.id,
            display_name: None,
            max_context_size: None,
        })
        .collect())
}

// ── Anthropic /v1/models endpoint (with pagination) ──────────────────

async fn fetch_anthropic_models(base: &str, api_key: &str) -> Result<Vec<DiscoveredModel>, String> {
    #[derive(serde::Deserialize)]
    struct AntModel {
        id: String,
        display_name: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct AntList {
        data: Vec<AntModel>,
        #[serde(default)]
        has_more: Option<bool>,
        #[serde(default)]
        last_id: Option<String>,
    }

    let client = reqwest::Client::new();
    let root = base.trim_end_matches('/').to_string();
    let mut url = format!("{}/v1/models?limit=1000", root);
    let mut all: Vec<AntModel> = Vec::new();
    const MAX_PAGES: usize = 20;

    for _ in 0..MAX_PAGES {
        let resp = client
            .get(&url)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .send()
            .await
            .map_err(|e| format!("HTTP request to {} failed: {e}", url))?;
        if !resp.status().is_success() {
            return Err(format!("{} returned HTTP {}", url, resp.status()));
        }
        let body: AntList = resp
            .json()
            .await
            .map_err(|e| format!("failed to parse response from {}: {e}", url))?;
        let more = body.has_more.unwrap_or(false);
        let cursor = body.last_id.clone();
        all.extend(body.data);
        if !(more && cursor.is_some()) {
            break;
        }
        url = format!("{}/v1/models?limit=1000&after_id={}", root, cursor.unwrap());
    }

    let mut seen = std::collections::HashSet::new();
    Ok(all
        .into_iter()
        .filter(|m| seen.insert(m.id.clone()))
        .map(|m| DiscoveredModel {
            id: m.id,
            display_name: m.display_name,
            max_context_size: None,
        })
        .collect())
}

// ── Google GenAI /v1beta/models endpoint (with pagination) ───────────

async fn fetch_google_genai_models(
    base: &str,
    api_key: &str,
) -> Result<Vec<DiscoveredModel>, String> {
    #[derive(serde::Deserialize)]
    struct GglModel {
        name: String,
        #[serde(rename = "displayName")]
        display_name: Option<String>,
        #[serde(rename = "outputTokenLimit")]
        output_token_limit: Option<u64>,
    }
    #[derive(serde::Deserialize)]
    struct GglList {
        models: Vec<GglModel>,
        #[serde(rename = "nextPageToken", default)]
        next_page_token: Option<String>,
    }

    let client = reqwest::Client::new();
    let root = base.trim_end_matches('/').to_string();
    let mut url = format!("{}/v1beta/models?key={}&pageSize=1000", root, api_key);
    let mut all: Vec<GglModel> = Vec::new();
    const MAX_PAGES: usize = 50;

    for _ in 0..MAX_PAGES {
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("HTTP request to {} failed: {e}", url))?;
        if !resp.status().is_success() {
            return Err(format!("{} returned HTTP {}", url, resp.status()));
        }
        let body: GglList = resp
            .json()
            .await
            .map_err(|e| format!("failed to parse response from {}: {e}", url))?;
        let cursor = body.next_page_token.clone();
        all.extend(body.models);
        match cursor {
            Some(t) if !t.is_empty() => {
                url = format!(
                    "{}/v1beta/models?key={}&pageSize=1000&pageToken={}",
                    root, api_key, t
                );
            }
            _ => break,
        }
    }

    let mut seen = std::collections::HashSet::new();
    Ok(all
        .into_iter()
        .filter(|m| seen.insert(m.name.clone()))
        .map(|m| {
            let id = m
                .name
                .strip_prefix("models/")
                .unwrap_or(&m.name)
                .to_string();
            DiscoveredModel {
                id,
                display_name: m.display_name,
                max_context_size: m.output_token_limit,
            }
        })
        .collect())
}

// ---------------------------------------------------------------------------
// App settings (generic key/value via SQLite)
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn get_app_setting(key: String) -> Option<String> {
    db::get_setting_pub(&key).ok().flatten()
}

#[tauri::command]
pub fn set_app_setting(key: String, value: String) -> Result<(), String> {
    db::set_setting_pub(&key, &value).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Provider billing / usage query (cc-switch semantics)
// ---------------------------------------------------------------------------

/// 5-minute in-memory cache keyed by (agent, provider_name).
/// Only successful results are cached; failures are always re-queryable.
const USAGE_CACHE_TTL: Duration = Duration::from_secs(300);

type UsageCache = Mutex<HashMap<(String, String), (Instant, UsageResult)>>;

fn usage_cache() -> &'static UsageCache {
    static CACHE: OnceLock<UsageCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve the credential a usage query sends: an `api_key_env` reference
/// (kimi-code 2.0.0+, resolved from this process's environment) > a stored
/// `api_key` > the provider's `[providers.<name>.env]` entry for its type.
///
/// Unlike `resolve_api_key` this does NOT special-case managed (OAuth)
/// providers — the caller falls back to the OAuth session token itself, so a
/// missing static key must stay `None` here rather than become a placeholder.
///
/// `Err(msg)` is a deterministic failure: the provider is configured to read
/// its key from an environment variable this process does not have.
fn resolve_usage_api_key(provider: &Provider) -> Result<Option<String>, String> {
    if let Some(key) = resolve_api_key_env(provider)? {
        return Ok(Some(key));
    }
    Ok(provider
        .api_key
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            expected_api_key_key(&provider.provider_type)
                .and_then(|env_key| provider.env.get(env_key))
                .cloned()
                .filter(|s| !s.is_empty())
        }))
}

/// Query a provider's balance / plan quota. The frontend passes only the
/// provider name — base_url, api_key and usage kinds are all resolved here,
/// so the API key never crosses IPC and the host routing cannot be spoofed.
/// A provider configured with `api_key_env` resolves its key from this
/// process's environment (see `resolve_usage_api_key`).
///
/// Error channel semantics (cc-switch):
/// - `Err(_)` = transient failure (network/timeout/body read) → frontend
///   retries and keeps the last good value.
/// - `Ok(success:false)` = deterministic failure (no key / auth / non-2xx /
///   bad JSON / unsupported provider) → show the error text directly.
#[tauri::command]
pub async fn query_provider_usage(
    agent: Agent,
    provider_name: String,
    force_refresh: Option<bool>,
) -> Result<UsageResult, String> {
    let cache_key = (agent.as_str().to_string(), provider_name.clone());

    if !force_refresh.unwrap_or(false) {
        let cached = usage_cache()
            .lock()
            .unwrap()
            .get(&cache_key)
            .and_then(|(ts, result)| (ts.elapsed() < USAGE_CACHE_TTL).then(|| result.clone()));
        if let Some(result) = cached {
            return Ok(result);
        }
    }

    // Load via the same path as load_agent_config_command so usage_kinds
    // (SQLite merge + host-detect fallback) is already resolved.
    let config = load_agent_config_command(agent)?;
    let Some(provider) = config.providers.get(&provider_name) else {
        return Ok(UsageResult::failure(format!(
            "provider '{provider_name}' not found"
        )));
    };

    // Panel toggle: user disabled usage queries for this provider.
    if let Some(cfg) = &provider.usage_config {
        if !cfg.enabled {
            return Ok(UsageResult::failure(
                "usage query disabled in config panel".to_string(),
            ));
        }
    }

    // The api_key only ever goes into request headers — never into logs,
    // error messages, or the cache key. Managed (OAuth-login) providers have
    // no static key; their credential comes from the Kimi Code OAuth session
    // file (refreshed on demand when the 15-min access token expires).
    let mut api_key = match resolve_usage_api_key(provider) {
        Ok(key) => key,
        // Deterministic: a missing `api_key_env` variable will not appear on
        // retry, so report it instead of letting the frontend keep retrying.
        Err(msg) => return Ok(UsageResult::failure(msg)),
    };
    let mut oauth_err: Option<String> = None;
    if api_key.is_none() && provider.managed {
        // Resolve the credential slot + refresh host from the provider's oauth
        // ref (region-aware); with no ref this falls back to the mainland
        // default, preserving pre-region behavior.
        let oauth_ref = crate::oauth::oauth_ref_from_provider(provider);
        let oauth_base_url = provider.base_url.as_deref().unwrap_or("");
        match crate::oauth::get_valid_access_token(oauth_ref.as_ref(), oauth_base_url).await {
            Ok(token) => api_key = Some(token),
            Err(e) => oauth_err = Some(e),
        }
    }
    let Some(api_key) = api_key else {
        return Ok(UsageResult::failure(if provider.managed {
            oauth_err.unwrap_or_else(|| {
                "no Kimi Code OAuth credentials found; run `kimi login` first".to_string()
            })
        } else {
            "no API key configured".to_string()
        }));
    };

    let base_url = resolve_base_url(provider);

    // NewAPI / Sub2API template: query the gateway's own usage endpoints.
    // NewAPI needs web-console credentials (accessToken + userId); Sub2API
    // reuses the inference API key directly — both bypass usage_kinds.
    if let Some(cfg) = &provider.usage_config {
        let template_kind = match cfg.template_type.as_str() {
            UsageConfig::TEMPLATE_NEWAPI => Some(UsageKind::BalanceNewapi),
            UsageConfig::TEMPLATE_SUB2API => Some(UsageKind::BalanceSub2Api),
            _ => None,
        };
        if let Some(kind) = template_kind {
            // Err = transient (network) → propagate for retry, same semantics
            // as the kinds loop below. Config errors surface as Ok(failure).
            let result =
                services::query_kind(kind, &base_url, &api_key, Some(cfg)).await?;
            if result.success {
                usage_cache()
                    .lock()
                    .unwrap()
                    .insert(cache_key, (Instant::now(), result.clone()));
            }
            return Ok(result);
        }
    }

    let kinds: Vec<UsageKind> = provider
        .usage_kinds
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| {
            v.iter()
                .filter_map(|s| s.parse::<UsageKind>().ok())
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| services::detect_provider(&base_url));
    if kinds.is_empty() {
        return Ok(UsageResult::failure(
            "unsupported provider: no usage query available for this base URL".to_string(),
        ));
    }

    // A failing kind must not take down the others: collect successes,
    // deterministic failures and transient failures separately.
    let mut data: Vec<crate::services::UsageData> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut transient: Vec<String> = Vec::new();
    let mut any_success = false;
    for kind in kinds {
        match services::query_kind(kind, &base_url, &api_key, provider.usage_config.as_ref()).await {
            Ok(result) if result.success => {
                any_success = true;
                if let Some(d) = result.data {
                    data.extend(d);
                }
            }
            Ok(result) => {
                if let Some(e) = result.error {
                    errors.push(format!("{}: {e}", kind.as_str()));
                }
            }
            Err(e) => transient.push(format!("{}: {e}", kind.as_str())),
        }
    }

    if any_success {
        let result = UsageResult {
            success: true,
            data: if data.is_empty() { None } else { Some(data) },
            error: if errors.is_empty() {
                None
            } else {
                Some(errors.join("; "))
            },
        };
        usage_cache()
            .lock()
            .unwrap()
            .insert(cache_key, (Instant::now(), result.clone()));
        Ok(result)
    } else if !transient.is_empty() {
        // All kinds failed transiently → propagate Err so the frontend
        // rejects and retries (keep-last-good).
        Err(transient.join("; "))
    } else {
        Ok(UsageResult::failure(errors.join("; ")))
    }
}

// ---------------------------------------------------------------------------
// 供应商一键体检（探活 + 账单/用量）
// ---------------------------------------------------------------------------

/// 体检并发上限：同时最多 8 个供应商在途，避免瞬间打爆网络 / 触发对端限流。
const HEALTH_CHECK_CONCURRENCY: usize = 8;

/// 整个体检的总超时：超时后返回已完成的部分结果，绝不无限期挂住 UI。
const HEALTH_CHECK_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);

/// 单项检测（探活 / 账单）的三态结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthCheck {
    /// 真实通过。
    Pass,
    /// 真实失败。
    Fail,
    /// 中性：无法得出结论，不计入失败。目前只有探活 404 —— 很多中转 /
    /// 套餐端点只代理 chat/completions，没实现 /v1/models，这不能说明
    /// 供应商不可用。
    Neutral,
}

/// 单项检测的结论 + 原始错误文案。错误只用于 tooltip 展示与鉴权判定，
/// 中性（404）的原因不会进 [`HealthResult::error`] 汇总。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub state: HealthCheck,
    pub error: Option<String>,
}

/// 单个供应商的体检结果（IPC 侧 camelCase）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResult {
    pub provider_name: String,
    /// 总体判定：pass=绿 / fail=红 / neutral=灰（判定规则见
    /// [`overall_verdict`]，Rust 侧是唯一事实来源）。
    pub verdict: HealthCheck,
    /// `verdict == Pass` 的便捷布尔，供「x 正常 / y 失败」汇总计数。
    pub ok: bool,
    /// 失败原因汇总（仅 fail 项，`; ` 分隔）；无失败为 None。
    pub error: Option<String>,
    /// 账单/用量查询结论；该供应商未配置 usageKinds（或已关闭用量查询）时为
    /// None，表示未执行。
    pub usage: Option<CheckResult>,
    /// 推理端点探活结论；探活是必做项，恒为 Some。
    pub probe: Option<CheckResult>,
    /// 探活耗时（毫秒）。
    pub latency_ms: u64,
}

/// 体检目标：启用、且探活方式适用的供应商。探活走 OpenAI 兼容的
/// `GET /v1/models`，anthropic / google-genai / vertexai 类型的端点没有这个
/// 路由，硬探只会得到假阴性，故跳过（前端按「未检测」展示）。
fn is_health_target(provider: &Provider) -> bool {
    provider.enabled && provider.provider_type.is_openai_compatible()
}

/// 是否顺带查账单：配置了 usageKinds，或配了 NewAPI / Sub2API 模板——这两条
/// 模板路径直接查网关自己的用量端点（见 [`query_provider_usage`]），绕过了
/// usageKinds，所以 kinds 为空也要查。前提是用户没有在配置面板关掉用量查询
/// （关掉是明确意图，不该记成失败）。
fn wants_usage_check(provider: &Provider) -> bool {
    let Some(cfg) = provider.usage_config.as_ref() else {
        return provider
            .usage_kinds
            .as_ref()
            .is_some_and(|v| !v.is_empty());
    };
    if !cfg.enabled {
        return false;
    }
    let has_kinds = provider
        .usage_kinds
        .as_ref()
        .is_some_and(|v| !v.is_empty());
    let has_gateway_template = matches!(
        cfg.template_type.as_str(),
        UsageConfig::TEMPLATE_NEWAPI | UsageConfig::TEMPLATE_SUB2API
    );
    has_kinds || has_gateway_template
}

/// 探活 404 的判定前缀，与 services/probe.rs 的 `endpoint not found` 对应。
fn is_not_found_error(error: &str) -> bool {
    error.starts_with("endpoint not found")
}

/// 剥掉账单错误里的 kind 前缀：commands.rs 的 kinds 循环把单条错误包成
/// `balance:deepseek: msg` / `plan:zhipu: msg`（与前端 localizeUsageError
/// 同一套规则），剥掉后才能按前缀匹配。
fn strip_kind_prefix(error: &str) -> &str {
    for kind in ["balance:", "plan:"] {
        if let Some(rest) = error.strip_prefix(kind) {
            if let Some((_, msg)) = rest.split_once(": ") {
                return msg;
            }
        }
    }
    error
}

/// 账单查询的鉴权类失败（401/403）。key 错了必须红，不能被「探活通过」抵消；
/// 多 kind 时任一条鉴权失败即算（错误串用 `; ` 拼接）。
fn is_auth_error(error: &str) -> bool {
    error
        .split("; ")
        .any(|part| strip_kind_prefix(part).starts_with("Authentication failed"))
}

/// 探活结果 → 三态。404（端点未实现模型列表）归中性，其余网络 / 状态码错误
/// 都是真实失败。
fn classify_probe(outcome: Result<(), String>) -> CheckResult {
    match outcome {
        Ok(()) => CheckResult {
            state: HealthCheck::Pass,
            error: None,
        },
        Err(e) if is_not_found_error(&e) => CheckResult {
            state: HealthCheck::Neutral,
            error: Some(e),
        },
        Err(e) => CheckResult {
            state: HealthCheck::Fail,
            error: Some(e),
        },
    }
}

/// 账单查询结果 → 三态。`Err(_)`（瞬时失败）与 `Ok(success:false)`
/// （确定性失败）都是真实失败；账单链路不产生中性结论。
fn classify_usage(outcome: Result<(), String>) -> CheckResult {
    match outcome {
        Ok(()) => CheckResult {
            state: HealthCheck::Pass,
            error: None,
        },
        Err(e) => CheckResult {
            state: HealthCheck::Fail,
            error: Some(e),
        },
    }
}

/// 综合判定，优先级从高到低（纯函数，便于单测）：
/// 1. 账单鉴权失败（401/403）→ fail（key 错了必须红）
/// 2. 任一 check 真实通过 → pass（账单通或端点通都说明供应商可用）
/// 3. 有 check 失败且无一通过 → fail
/// 4. 其余（全部中性 / 未执行）→ neutral
fn overall_verdict(probe: &CheckResult, usage: Option<&CheckResult>) -> HealthCheck {
    if usage.is_some_and(|u| {
        u.state == HealthCheck::Fail && u.error.as_deref().is_some_and(is_auth_error)
    }) {
        return HealthCheck::Fail;
    }
    let any_pass = probe.state == HealthCheck::Pass
        || usage.is_some_and(|u| u.state == HealthCheck::Pass);
    if any_pass {
        return HealthCheck::Pass;
    }
    let any_fail = probe.state == HealthCheck::Fail
        || usage.is_some_and(|u| u.state == HealthCheck::Fail);
    if any_fail {
        return HealthCheck::Fail;
    }
    HealthCheck::Neutral
}

/// 失败原因汇总（只收 fail 项，中性 / 通过的原始文案不进汇总），按
/// 「探活 → 账单」顺序用 `; ` 拼接。纯函数，便于单测。
fn fail_summary(probe: &CheckResult, usage: Option<&CheckResult>) -> Option<String> {
    let mut errors: Vec<String> = Vec::new();
    for check in std::iter::once(probe).chain(usage) {
        if check.state == HealthCheck::Fail {
            if let Some(e) = &check.error {
                errors.push(e.clone());
            }
        }
    }
    if errors.is_empty() {
        None
    } else {
        Some(errors.join("; "))
    }
}

/// 体检用的凭据：复用 query_provider_usage 的解析顺序（api_key_env >
/// 存储的 api_key > 供应商 env 段）；托管（OAuth）供应商没有静态 key，
/// 回退到 OAuth 会话里的 access token（与 query_provider_usage 一致）。
async fn resolve_health_api_key(provider: &Provider) -> Result<String, String> {
    match resolve_usage_api_key(provider)? {
        Some(key) => Ok(key),
        None if provider.managed => {
            let oauth_ref = crate::oauth::oauth_ref_from_provider(provider);
            let base_url = provider.base_url.as_deref().unwrap_or("");
            crate::oauth::get_valid_access_token(oauth_ref.as_ref(), base_url).await
        }
        None => Err("no API key configured".to_string()),
    }
}

/// 单个供应商的体检：①推理端点探活（必做）②账单/用量（配了 usageKinds 时
/// 顺带查一次）。信号量限流在函数内部获取，调用方可一次性把全部目标并发起来。
async fn check_one_provider(
    agent: Agent,
    provider: Provider,
    sem: &tokio::sync::Semaphore,
) -> HealthResult {
    let name = provider.name.clone();
    // 信号量只在本轮体检内使用、永不 close，acquire 不会失败。
    let _permit = sem
        .acquire()
        .await
        .expect("health-check semaphore is never closed");

    let base_url = resolve_base_url(&provider);
    let api_key = match resolve_health_api_key(&provider).await {
        Ok(key) => key,
        // 凭据缺失是确定性失败，探活无法进行（拿不到 key 必然 401）。
        Err(e) => {
            let probe = CheckResult {
                state: HealthCheck::Fail,
                error: Some(e),
            };
            let error = fail_summary(&probe, None);
            return HealthResult {
                provider_name: name,
                verdict: HealthCheck::Fail,
                ok: false,
                error,
                usage: None,
                probe: Some(probe),
                latency_ms: 0,
            };
        }
    };

    let start = Instant::now();
    let probe =
        services::probe::probe_provider(&base_url, &api_key, services::probe::PROBE_TIMEOUT).await;
    let latency_ms = start.elapsed().as_millis() as u64;
    let probe = classify_probe(probe);

    // 复用 query_provider_usage 的全部逻辑（缓存 / usage_config 模板 /
    // OAuth / kinds 路由）；forceRefresh=true 保证拿到实时值。
    // Err(_) = 瞬时失败，Ok(success:false) = 确定性失败，两者都算体检失败。
    let usage = if wants_usage_check(&provider) {
        Some(classify_usage(
            match query_provider_usage(agent, name.clone(), Some(true)).await {
                Ok(result) if result.success => Ok(()),
                Ok(result) => Err(result
                    .error
                    .unwrap_or_else(|| "usage query failed".to_string())),
                Err(e) => Err(e),
            },
        ))
    } else {
        None
    };

    let verdict = overall_verdict(&probe, usage.as_ref());
    HealthResult {
        provider_name: name,
        ok: verdict == HealthCheck::Pass,
        verdict,
        error: fail_summary(&probe, usage.as_ref()),
        usage,
        probe: Some(probe),
        latency_ms,
    }
}

/// 一键体检：并行检测该 agent 下所有启用且探活适用的供应商。
///
/// 每个供应商跑「探活 + 账单查询」，结论汇总成 [`HealthResult`]，前端按
/// provider 名索引结果并渲染状态点。凭据在 Rust 侧解析，key 不过 IPC。
#[tauri::command]
pub async fn health_check_all(agent: Agent) -> Result<Vec<HealthResult>, String> {
    use futures_util::stream::{FuturesUnordered, StreamExt};

    let config = load_agent_config_command(agent)?;
    let targets: Vec<Provider> = config
        .providers
        .values()
        .filter(|p| is_health_target(p))
        .cloned()
        .collect();

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(HEALTH_CHECK_CONCURRENCY));
    let mut pending = FuturesUnordered::new();
    for provider in targets {
        pending.push(check_one_provider(agent, provider, &sem));
    }

    // 总超时兜底：到期返回已完成的部分结果（其余行前端按「未检测」展示），
    // 单个供应商的耗时另有探活 5s + 账单查询自带超时的上界。
    let deadline = tokio::time::Instant::now() + HEALTH_CHECK_TOTAL_TIMEOUT;
    let mut results = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, pending.next()).await {
            Ok(Some(result)) => results.push(result),
            // 全部完成（None），或总超时（Err）——都收工。
            Ok(None) | Err(_) => break,
        }
    }
    Ok(results)
}

#[cfg(test)]
mod health_check_tests {
    use super::*;
    use serde_json::Value;

    fn provider(provider_type: ProviderType, enabled: bool) -> Provider {
        Provider {
            name: "p".to_string(),
            provider_type,
            base_url: None,
            api_key: None,
            api_key_env: None,
            env: IndexMap::new(),
            note: None,
            official_url: None,
            managed: false,
            enabled,
            active: false,
            icon: None,
            icon_color: None,
            raw_other: Value::Null,
            usage_kinds: None,
            usage_config: None,
        }
    }

    #[test]
    fn health_target_requires_enabled_and_openai_compatible() {
        assert!(is_health_target(&provider(ProviderType::Kimi, true)));
        assert!(is_health_target(&provider(ProviderType::Openai, true)));
        assert!(is_health_target(&provider(
            ProviderType::OpenaiResponses,
            true
        )));
        // 停用的供应商不体检
        assert!(!is_health_target(&provider(ProviderType::Kimi, false)));
        // 非 OpenAI 兼容类型没有 /v1/models 路由，硬探是假阴性
        assert!(!is_health_target(&provider(ProviderType::Anthropic, true)));
        assert!(!is_health_target(&provider(
            ProviderType::GoogleGenai,
            true
        )));
        assert!(!is_health_target(&provider(ProviderType::Vertexai, true)));
        assert!(!is_health_target(&provider(
            ProviderType::Unknown("mystery".to_string()),
            true
        )));
    }

    #[test]
    fn usage_check_skips_empty_kinds_and_disabled_panel() {
        let mut p = provider(ProviderType::Openai, true);
        assert!(!wants_usage_check(&p));

        p.usage_kinds = Some(vec![]);
        assert!(!wants_usage_check(&p));

        p.usage_kinds = Some(vec!["balance:deepseek".to_string()]);
        assert!(wants_usage_check(&p));

        // 面板里明确关掉用量查询 → 不查、也不记成失败
        p.usage_config = Some(UsageConfig {
            enabled: false,
            template_type: "auto".to_string(),
            base_url: None,
            access_token: None,
            user_id: None,
            auto_query_interval_minutes: None,
            timeout_seconds: None,
            threshold: None,
        });
        assert!(!wants_usage_check(&p));
    }

    /// 构造 usage_config；`enabled` 之外的字段对本组用例无意义。
    fn usage_config(enabled: bool, template_type: &str) -> UsageConfig {
        UsageConfig {
            enabled,
            template_type: template_type.to_string(),
            base_url: None,
            access_token: None,
            user_id: None,
            auto_query_interval_minutes: None,
            timeout_seconds: None,
            threshold: None,
        }
    }

    #[test]
    fn usage_check_runs_for_gateway_template_without_kinds() {
        // NewAPI / Sub2API 模板走网关自己的用量端点，绕过 usageKinds：
        // 未知域名（detect_provider 不命中）+ 只配模板时必须照查。
        for template in [UsageConfig::TEMPLATE_NEWAPI, UsageConfig::TEMPLATE_SUB2API] {
            let mut p = provider(ProviderType::Openai, true);
            p.usage_kinds = Some(vec![]);
            p.usage_config = Some(usage_config(true, template));
            assert!(wants_usage_check(&p), "template {template} 应触发账单查询");
        }
    }

    #[test]
    fn usage_check_skips_gateway_template_when_disabled() {
        // 面板里关了用量查询 → 模板再全也不查
        for template in [UsageConfig::TEMPLATE_NEWAPI, UsageConfig::TEMPLATE_SUB2API] {
            let mut p = provider(ProviderType::Openai, true);
            p.usage_kinds = Some(vec![]);
            p.usage_config = Some(usage_config(false, template));
            assert!(!wants_usage_check(&p), "template {template} 关闭时不应查询");
        }
    }

    #[test]
    fn usage_check_skips_empty_kinds_with_auto_or_no_template() {
        let mut p = provider(ProviderType::Openai, true);
        p.usage_kinds = Some(vec![]);
        // 无 usage_config
        assert!(!wants_usage_check(&p));
        // auto 模板 + enabled：仍然没有可查的东西
        p.usage_config = Some(usage_config(true, UsageConfig::TEMPLATE_AUTO));
        assert!(!wants_usage_check(&p));
    }

    #[test]
    fn usage_check_runs_for_kinds_with_enabled_panel() {
        let mut p = provider(ProviderType::Openai, true);
        p.usage_kinds = Some(vec!["balance:deepseek".to_string()]);
        p.usage_config = Some(usage_config(true, UsageConfig::TEMPLATE_AUTO));
        assert!(wants_usage_check(&p));

        // kinds 非空 + 模板也是网关模板 → 依然查
        p.usage_config = Some(usage_config(true, UsageConfig::TEMPLATE_NEWAPI));
        assert!(wants_usage_check(&p));
    }

    #[test]
    fn probe_404_is_neutral_other_errors_fail() {
        assert_eq!(classify_probe(Ok(())).state, HealthCheck::Pass);
        // 端点未实现 /v1/models（zhipuai-coding-plan 等中转）→ 中性，不算失败
        assert_eq!(
            classify_probe(Err("endpoint not found (HTTP 404)".to_string())).state,
            HealthCheck::Neutral
        );
        for err in [
            "request timed out",
            "connection failed (DNS or refused)",
            "Authentication failed (HTTP 401)",
            "API error (HTTP 502)",
            "response is not valid JSON",
            "missing base_url",
            "no API key configured",
        ] {
            assert_eq!(
                classify_probe(Err(err.to_string())).state,
                HealthCheck::Fail,
                "err: {err}"
            );
        }
    }

    #[test]
    fn usage_never_yields_neutral() {
        assert_eq!(classify_usage(Ok(())).state, HealthCheck::Pass);
        assert_eq!(
            classify_usage(Err("no API key configured".to_string())).state,
            HealthCheck::Fail
        );
    }

    #[test]
    fn auth_error_detection_survives_the_kind_prefix() {
        assert!(is_auth_error("Authentication failed (HTTP 401)"));
        assert!(is_auth_error("Authentication failed (HTTP 403)"));
        // kinds 循环的 `{kind}: {msg}` 包装
        assert!(is_auth_error(
            "balance:deepseek: Authentication failed (HTTP 401)"
        ));
        assert!(is_auth_error("plan:kimi_coding: Authentication failed (HTTP 401)"));
        // 多 kind 拼接时任一条命中即算
        assert!(is_auth_error(
            "balance:deepseek: API error (HTTP 500); plan:zhipu: Authentication failed (HTTP 401)"
        ));
        // 非鉴权失败不得误判
        assert!(!is_auth_error("API error (HTTP 500)"));
        assert!(!is_auth_error("balance:deepseek: API error (HTTP 500)"));
        assert!(!is_auth_error("usage query disabled in config panel"));
    }

    #[test]
    fn verdict_is_green_when_either_channel_passes() {
        let pass = classify_probe(Ok(()));
        let neutral = classify_probe(Err("endpoint not found (HTTP 404)".to_string()));
        let fail = classify_probe(Err("API error (HTTP 502)".to_string()));
        let usage_pass = classify_usage(Ok(()));

        // 账单通 + 探活 404（zhipuai-coding-plan 的真实场景）→ 绿
        assert_eq!(overall_verdict(&neutral, Some(&usage_pass)), HealthCheck::Pass);
        // 账单通 + 探活失败 → 绿（账单通了说明供应商可用）
        assert_eq!(overall_verdict(&fail, Some(&usage_pass)), HealthCheck::Pass);
        // 探活通 + 账单失败（非鉴权）→ 绿
        let usage_fail = classify_usage(Err("API error (HTTP 500)".to_string()));
        assert_eq!(overall_verdict(&pass, Some(&usage_fail)), HealthCheck::Pass);
        // 只有探活且通过 → 绿
        assert_eq!(overall_verdict(&pass, None), HealthCheck::Pass);
    }

    #[test]
    fn verdict_is_gray_only_when_everything_is_neutral() {
        let neutral = classify_probe(Err("endpoint not found (HTTP 404)".to_string()));
        // 探活 404 且没配 usageKinds → 灰（既没通过也没失败）
        assert_eq!(overall_verdict(&neutral, None), HealthCheck::Neutral);
        assert!(!fail_summary(&neutral, None).is_some());
    }

    #[test]
    fn verdict_is_red_when_everything_fails_or_the_key_is_bad() {
        let neutral = classify_probe(Err("endpoint not found (HTTP 404)".to_string()));
        let pass = classify_probe(Ok(()));
        let fail = classify_probe(Err("request timed out".to_string()));

        // 探活失败且没有账单结果 → 红
        assert_eq!(overall_verdict(&fail, None), HealthCheck::Fail);
        // 探活中性 + 账单失败 → 红
        let usage_fail = classify_usage(Err("API error (HTTP 500)".to_string()));
        assert_eq!(overall_verdict(&neutral, Some(&usage_fail)), HealthCheck::Fail);
        // 账单鉴权失败 → 红，即使探活通过（key 错了必须红）
        let usage_auth = classify_usage(Err("Authentication failed (HTTP 401)".to_string()));
        assert_eq!(overall_verdict(&pass, Some(&usage_auth)), HealthCheck::Fail);
        let usage_auth_kinded =
            classify_usage(Err("balance:deepseek: Authentication failed (HTTP 401)".to_string()));
        assert_eq!(
            overall_verdict(&neutral, Some(&usage_auth_kinded)),
            HealthCheck::Fail
        );
    }

    #[test]
    fn fail_summary_lists_only_failures() {
        let pass = classify_probe(Ok(()));
        let neutral = classify_probe(Err("endpoint not found (HTTP 404)".to_string()));
        let fail = classify_probe(Err("request timed out".to_string()));

        assert_eq!(fail_summary(&pass, None), None);
        // 中性原因不进失败汇总
        assert_eq!(fail_summary(&neutral, None), None);
        assert_eq!(
            fail_summary(&fail, None),
            Some("request timed out".to_string())
        );
        // 探活中性 + 账单失败 → 只汇总账单那条
        let usage_fail = classify_usage(Err("Authentication failed (HTTP 401)".to_string()));
        assert_eq!(
            fail_summary(&neutral, Some(&usage_fail)),
            Some("Authentication failed (HTTP 401)".to_string())
        );
        // 两条都失败：按「探活 → 账单」顺序拼接
        assert_eq!(
            fail_summary(&fail, Some(&usage_fail)),
            Some("request timed out; Authentication failed (HTTP 401)".to_string())
        );
    }
}

// ---------------------------------------------------------------------------
// Version check (lightweight: GET Gitea releases API, compare tag_name)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub update_available: bool,
    pub release_url: String,
    pub download_url: Option<String>,
}

fn parse_version(s: &str) -> Vec<u32> {
    s.trim_start_matches('v')
        .split('.')
        .filter_map(|p| p.parse::<u32>().ok())
        .collect()
}

fn version_lt(current: &str, latest: &str) -> bool {
    let c = parse_version(current);
    let l = parse_version(latest);
    for i in 0..c.len().max(l.len()) {
        let cv = *c.get(i).unwrap_or(&0);
        let lv = *l.get(i).unwrap_or(&0);
        if cv < lv {
            return true;
        }
        if cv > lv {
            return false;
        }
    }
    false
}

const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/billowliu2/KimiSwitch/releases?per_page=1";
const GH_PROXY_PREFIX: &str = "https://gh-proxy.com/";

fn github_mirror_url(url: &str) -> Option<String> {
    (url.starts_with("https://github.com/") || url.starts_with("https://api.github.com/"))
        .then(|| format!("{GH_PROXY_PREFIX}{url}"))
}

fn update_download_urls(url: &str) -> Vec<String> {
    let mut urls = vec![url.to_string()];
    if let Some(mirror) = github_mirror_url(url) {
        urls.push(mirror);
    }
    urls
}

#[tauri::command]
pub async fn check_for_update() -> Result<UpdateInfo, String> {
    let current = env!("CARGO_PKG_VERSION").to_string();
    // Gitea is the domestic primary channel. GitHub direct is preferred over
    // its mirror; every check retries the official source before gh-proxy.
    let sources = [
        "https://git.codingplan.site/api/v1/repos/admin/KimiCodeSwitch/releases?limit=1",
        GITHUB_RELEASES_API,
        "https://gh-proxy.com/https://api.github.com/repos/billowliu2/KimiSwitch/releases?per_page=1",
    ];

    // Release APIs require a User-Agent header (GitHub returns 403 without one).
    // Bundle the app version so the source is identifiable in any rate-limit
    // / abuse reports. A short timeout keeps the fallback responsive when the
    // private server is unreachable.
    let client = reqwest::Client::builder()
        .user_agent(concat!("KimiSwitch/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| format!("client build failed: {e}"))?;

    let mut errors: Vec<String> = Vec::new();
    for url in sources {
        match fetch_latest_release(&client, url).await {
            Ok((latest, release_url, download_url)) => {
                let update_available = version_lt(&current, &latest);
                return Ok(UpdateInfo {
                    current,
                    latest,
                    update_available,
                    release_url,
                    download_url,
                });
            }
            Err(e) => errors.push(format!("{url}: {e}")),
        }
    }

    Err(format!("all update sources failed: {}", errors.join("; ")))
}

/// GET a releases API (Gitea or GitHub, same array shape) and extract the
/// latest tag, release page URL and the installer asset for the current OS.
///
/// The *first* published (non-draft, non-prerelease) release wins. Both hosts
/// return releases newest-first, but a draft or an rc published after a stable
/// release would otherwise be picked and offered as the update — so filter
/// them out explicitly and take the newest survivor.
async fn fetch_latest_release(
    client: &reqwest::Client,
    url: &str,
) -> Result<(String, String, Option<String>), String> {
    let releases: serde_json::Value = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("parse failed: {e}"))?;

    let first = pick_published_release(&releases).ok_or("no published releases found")?;

    let latest = first
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("0.0.0")
        .to_string();

    let mut release_url = first
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if url.starts_with(GH_PROXY_PREFIX) {
        release_url = github_mirror_url(&release_url).unwrap_or(release_url);
    }

    let download_url = first
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|a| pick_asset_for_current_os(a));

    Ok((latest, release_url, download_url))
}

/// Newest release that is neither a draft nor a prerelease. Both hosts return
/// releases newest-first, so this is the first array element that survives the
/// filter. Drafts are invisible to users anyway; an rc published after a
/// stable release must not be offered as the update.
fn pick_published_release(releases: &serde_json::Value) -> Option<&serde_json::Value> {
    releases.as_array()?.iter().find(|r| {
        !r.get("draft").and_then(|v| v.as_bool()).unwrap_or(false)
            && !r.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// Silent download with progress events
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn download_update(
    app: tauri::AppHandle,
    url: String,
) -> Result<String, String> {
    use tauri::Emitter;

    let client = reqwest::Client::builder()
        .user_agent(concat!("KimiSwitch/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(8))
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|e| format!("client build failed: {e}"))?;
    let file_path = std::env::temp_dir().join(update_temp_filename());
    let mut errors = Vec::new();

    for candidate in update_download_urls(&url) {
        match download_update_from(&app, &client, &candidate, &file_path).await {
            Ok(()) => {
                let path_str = file_path.to_string_lossy().to_string();
                let _ = app.emit(
                    "download-complete",
                    serde_json::json!({ "path": &path_str }),
                );
                return Ok(path_str);
            }
            Err(e) => {
                errors.push(format!("{candidate}: {e}"));
                let _ = std::fs::remove_file(&file_path);
            }
        }
    }

    Err(format!("all download sources failed: {}", errors.join("; ")))
}

async fn download_update_from(
    app: &tauri::AppHandle,
    client: &reqwest::Client,
    url: &str,
    file_path: &std::path::Path,
) -> Result<(), String> {
    use futures_util::StreamExt;
    use std::io::Write;
    use tauri::Emitter;

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download request failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("download response failed: {e}"))?;
    let total = resp.content_length().unwrap_or(0);
    let mut file = std::fs::File::create(file_path)
        .map_err(|e| format!("create temp file failed: {e}"))?;
    let mut downloaded: u64 = 0;
    let mut stream = resp.bytes_stream();

    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result.map_err(|e| format!("read chunk failed: {e}"))?;
        file.write_all(&chunk)
            .map_err(|e| format!("write failed: {e}"))?;
        downloaded += chunk.len() as u64;

        let progress = if total > 0 {
            ((downloaded as f64 / total as f64) * 100.0).min(100.0) as u32
        } else {
            0
        };
        let _ = app.emit(
            "download-progress",
            serde_json::json!({
                "downloaded": downloaded,
                "total": total,
                "progress": progress,
            }),
        );
    }

    Ok(())
}

/// Open the downloaded installer (NSIS setup exe / dmg / AppImage) using the
/// system default handler.
#[tauri::command]
pub fn open_installer(app: tauri::AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_path(&path, None::<&str>)
        .map_err(|e| e.to_string())
}

/// Open the Kimi Code WebUI in the system default browser. Reuses an
/// already-running local `kimi web` server (embedded window, terminal, …);
/// otherwise spawns `kimi web`, which starts the server and opens the browser.
#[tauri::command]
pub async fn open_kimi_web(app: tauri::AppHandle) -> Result<(), String> {
    if kimi_web_alive(Duration::from_millis(800)).await {
        // Server already running — just open the browser at the local origin.
        return app
            .opener()
            .open_url(kimi_web_url(), None::<&str>)
            .map_err(|e| e.to_string());
    }
    let mut cmd = std::process::Command::new("kimi");
    cmd.arg("web");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: avoid a console window flashing next to the GUI.
        cmd.creation_flags(0x08000000);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "kimi executable not found on PATH — install Kimi Code CLI first".to_string()
            } else {
                format!("failed to start `kimi web`: {e}")
            }
        })
}

// ---------------------------------------------------------------------------
// Kimi Code WebUI — embedded in-app window
//
// `open_kimi_web_embedded` opens the Kimi Code Web UI inside a dedicated,
// independent top-level window (no parent/child relationship with the main
// window). At most one such window exists: re-invoking focuses it. The local
// `kimi web` server is reused when already running; otherwise one is spawned
// (`--no-open`) and terminated when the window closes or the app exits.
// ---------------------------------------------------------------------------

/// Shared state for the embedded WebUI window and the server we may have spawned.
#[derive(Default)]
pub struct KimiWebState {
    /// The embedded WebUI window (at most one).
    window: Mutex<Option<tauri::WebviewWindow>>,
    /// The `kimi web` child spawned by this app (None when reusing a server).
    child: Mutex<Option<std::process::Child>>,
    /// Serializes `open_kimi_web_embedded` invocations: a rapid double-click
    /// queues here instead of racing the window/server setup.
    launch_lock: tokio::sync::Mutex<()>,
}

const KIMI_WEB_PORT: u16 = 58627;
const KIMI_WEB_ORIGIN: &str = "http://127.0.0.1:58627";
const KIMI_WEB_WINDOW_LABEL: &str = "kimi-web-ui";

/// Build the Web UI URL; the home-wide bearer token rides in the `#token=`
/// fragment (same as the `kimi web` ready banner, see kimi-code
/// `cli/sub/web/access-urls.ts`).
fn kimi_web_url() -> String {
    let token = std::fs::read_to_string(
        crate::kimi_code_io::kimi_code_config_dir().join("server.token"),
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty());
    match token {
        Some(t) => format!("{KIMI_WEB_ORIGIN}/#token={t}"),
        None => format!("{KIMI_WEB_ORIGIN}/"),
    }
}

/// Best-effort probe of the local Kimi web server root.
async fn kimi_web_alive(timeout: Duration) -> bool {
    let Ok(client) = reqwest::Client::builder().timeout(timeout).build() else {
        return false;
    };
    client
        .get(KIMI_WEB_ORIGIN)
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

/// Kill the `kimi web` server spawned by this app (no-op when reusing one).
pub fn kill_spawned_kimi_web(state: &tauri::State<'_, KimiWebState>) {
    if let Ok(mut guard) = state.child.lock() {
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Open the Kimi Code WebUI in an embedded, independent top-level window.
#[tauri::command]
pub async fn open_kimi_web_embedded(
    app: tauri::AppHandle,
    state: tauri::State<'_, KimiWebState>,
) -> Result<(), String> {
    // Serialize concurrent invocations (rapid double-click): a second call
    // waits here until the first has finished building the window, then
    // re-checks the singleton below and focuses it instead.
    let _guard = state.launch_lock.lock().await;

    // Singleton (re-checked after acquiring the lock): focus the existing
    // window instead of creating a second one.
    if let Ok(guard) = state.window.lock() {
        if let Some(w) = guard.as_ref() {
            if w.is_visible().unwrap_or(false) {
                let _ = w.unminimize();
                let _ = w.set_focus();
                return Ok(());
            }
        }
    }

    // Reuse the server this app spawned earlier (still running), or a server
    // already running outside the app; only spawn when neither is present.
    // `spawned_by_me` gates every failure-path kill, so a reused server is
    // never terminated.
    let mut spawned_by_me = false;
    let mut child_running = false;
    if let Ok(mut guard) = state.child.lock() {
        // try_wait: Ok(None) = still running. Exited or unwaitable children
        // are treated as gone so a fresh server is spawned below.
        child_running = guard
            .as_mut()
            .map(|child| child.try_wait().map(|st| st.is_none()).unwrap_or(false))
            .unwrap_or(false);
    }
    if !child_running && !kimi_web_alive(Duration::from_millis(800)).await {
        let mut cmd = std::process::Command::new("kimi");
        cmd.args(["web", "--no-open", "--port", &KIMI_WEB_PORT.to_string()]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW — no console flash
        }
        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "kimi executable not found on PATH — install Kimi Code CLI first".to_string()
            } else {
                format!("failed to start `kimi web`: {e}")
            }
        })?;
        spawned_by_me = true;
        if let Ok(mut guard) = state.child.lock() {
            *guard = Some(child);
        }
    }

    // Wait for the server to come up (fresh start takes a moment).
    if !kimi_web_alive(Duration::from_secs(8)).await {
        if spawned_by_me {
            kill_spawned_kimi_web(&state);
        }
        return Err(format!("kimi web did not come up within 8s ({KIMI_WEB_ORIGIN})"));
    }

    // Build the URL, then create the window on the main thread (required on
    // macOS). The build result is awaited while still holding `launch_lock`,
    // so a concurrent second invocation blocks here and then lands on the
    // singleton re-check above once the window exists.
    let url: tauri::Url = match kimi_web_url().parse() {
        Ok(u) => u,
        Err(_) => return Err("invalid kimi web url".to_string()),
    };
    let (tx, rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
    let builder_app = app.clone();
    app.run_on_main_thread(move || {
        let result = build_kimi_web_window(&builder_app, &url);
        let _ = tx.send(result);
    })
    .map_err(|e| format!("failed to queue window creation: {e}"))?;
    match rx.await {
        Ok(result) => {
            if let Err(e) = result {
                // Window creation failed (e.g. label already taken): only stop
                // the server when this invocation spawned it.
                if spawned_by_me {
                    kill_spawned_kimi_web(&state);
                }
                return Err(e);
            }
            Ok(())
        }
        // Sender dropped without a result (app shutting down, build never
        // ran): never kill the server — a later invocation may reuse it.
        Err(_) => Ok(()),
    }
}

/// Build the embedded WebUI window on the main thread and track it for the
/// singleton check. On success, wires close/destroy events to forget the
/// window and stop the `kimi web` server this app spawned (reused servers are
/// untouched).
fn build_kimi_web_window(app: &tauri::AppHandle, url: &tauri::Url) -> Result<(), String> {
    let window = tauri::WebviewWindowBuilder::new(
        app,
        KIMI_WEB_WINDOW_LABEL,
        tauri::WebviewUrl::External(url.clone()),
    )
    .title("Kimi Code WebUI")
    .inner_size(1100.0, 750.0)
    .resizable(true)
    .center()
    .build()
    .map_err(|e| format!("failed to create kimi web window: {e}"))?;

    // Track the window for the singleton check.
    if let Ok(mut guard) = app.state::<KimiWebState>().window.lock() {
        *guard = Some(window.clone());
    }
    // Clean up when the window closes: forget it and stop the `kimi web`
    // server we spawned (reused servers are untouched).
    let w = window.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::Destroyed => {
            let app = w.app_handle().clone();
            let state = app.state::<KimiWebState>();
            if let Ok(mut guard) = state.window.lock() {
                *guard = None;
            }
            kill_spawned_kimi_web(&state);
        }
        _ => {}
    });
    Ok(())
}
/// Preference for Linux is AppImage (portable, no install). Windows prefers
/// the NSIS `-setup.exe` (MSI is no longer actively published since v0.8.3)
/// and falls back to `.msi` for releases that predate the switch. If the
/// preferred extension is not present, returns None so the UI can fall back
/// to "open release page" instead of guessing a less-preferred format.
fn pick_asset_for_os(assets: &[serde_json::Value], os: &str) -> Option<String> {
    let (preferred, fallback) = match os {
        "macos" => ("dmg", None),
        "linux" => ("AppImage", None),
        "windows" => ("setup.exe", Some("msi")),
        _ => return None,
    };
    asset_url_ending_with(assets, preferred)
        .or_else(|| fallback.and_then(|ext| asset_url_ending_with(assets, ext)))
        .map(str::to_string)
}

/// Download URL of the first release asset whose name ends with `ext`.
fn asset_url_ending_with<'a>(
    assets: &'a [serde_json::Value],
    ext: &str,
) -> Option<&'a str> {
    assets
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(|n| n.as_str())
                .map(|n| n.ends_with(ext))
                .unwrap_or(false)
        })
        .and_then(|a| a.get("browser_download_url"))
        .and_then(|v| v.as_str())
}

/// Pick the GitHub release asset for the current OS (runtime target).
fn pick_asset_for_current_os(assets: &[serde_json::Value]) -> Option<String> {
    pick_asset_for_os(assets, std::env::consts::OS)
}

/// Build the platform-specific temp filename for the downloaded installer.
fn update_temp_filename() -> String {
    let ext = match std::env::consts::OS {
        "macos" => "dmg",
        "linux" => "AppImage",
        // The preferred Windows installer is the NSIS setup exe; the fallback
        // (.msi, pre-v0.8.3-releases) keeps its own extension via the same
        // suffix match, so "exe" covers the actively published format.
        "windows" => "exe",
        _ => "bin",
    };
    format!("KimiSwitch_update.{ext}")
}

// ---------------------------------------------------------------------------
// Kimi Code CLI version tracking
//
// Settings shows three things: the `kimi` version installed on this machine,
// the latest upstream release, and whether this KimiSwitch build is known to
// work with that CLI version. The status mapping is a static baseline table —
// bump it whenever a CLI release changes something KimiSwitch depends on.
// ---------------------------------------------------------------------------

const KIMI_CODE_RELEASES_API: &str =
    "https://api.github.com/repos/MoonshotAI/kimi-code/releases?per_page=100";
const KIMI_CODE_CLI_TAG_PREFIX: &str = "@moonshot-ai/kimi-code@";

/// Hard deadline for `kimi --version`. The CLI is a bundled runtime that needs
/// ~2.5–3.8s just to boot on Windows (measured), so keep generous headroom —
/// a process that overruns it is killed and reported as "not installed".
const KIMI_CODE_VERSION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct KimiCodeVersionInfo {
    /// Installed CLI version, `None` when the `kimi` command is unavailable.
    pub installed: Option<String>,
    /// Latest upstream version, normalized to a bare `major.minor.patch`,
    /// `None` when unknown.
    pub latest: Option<String>,
    /// One of: current | outdated | partial | unknown | not_installed.
    pub status: String,
}

/// Extract the first `major.minor.patch` triple out of free-form text. Used on
/// both the CLI's `--version` output ("2.0.2", "kimi-code v0.43.1") and on
/// upstream release tags ("@moonshot-ai/kimi-code@2.0.2"); `None` when nothing
/// parseable shows up.
fn parse_kimi_version(output: &str) -> Option<String> {
    let re = regex::Regex::new(r"(\d+)\.(\d+)\.(\d+)").ok()?;
    let caps = re.captures(output)?;
    Some(format!("{}.{}.{}", &caps[1], &caps[2], &caps[3]))
}

/// Parse a `major.minor.patch` triple. A leading `v` and any pre-release /
/// build suffix are ignored; missing minor/patch default to 0. Hand-rolled on
/// purpose — three integers do not justify a semver dependency.
fn semver_triple(version: &str) -> Option<(u32, u32, u32)> {
    let core = version
        .trim()
        .trim_start_matches(|c: char| c == 'v' || c == 'V')
        .split(|c: char| c == '-' || c == '+')
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.trim().parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").trim().parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").trim().parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// Adaptation baseline against the kimi-code CLI:
///   2.11.0       verified end to end ("current"; candidate-based secondary
///                model pool, auto_review flag, provider registries)
///   2.10.1       verified end to end ("current"; adds the beta tui_dom flag
///                and preserves the new MCP, image and skills config fields)
///   2.10.0       verified end to end ("current"; adds the read_media_merged
///                experimental flag on top of the 2.9.0 baseline below)
///   2.9.0        verified end to end ("current"; bucketed [experimental],
///                legacy session-meta fallback, audio/dynamic-tool capabilities,
///                kimi default base_url, revoked OAuth tombstone)
///   2.0.2–2.8.1  supported ("current"; earlier config baselines)
///   >= 2.11.1    unverified — default to "unknown", never auto-"current"
///   >= 0.43.1 quota parsing moved upstream — upgrade KimiSwitch ("outdated")
///   >= 0.43.0 the auto_session_title flag is gone ("partial")
///   <  0.43.0 untested ("unknown")
///
/// 2.0.2 and 2.5.0 share the "current" status on purpose: both are known-good
/// for us, and the sub-2.0.2 branches are what the badge has to warn about.
fn kimi_code_status(installed: Option<&str>) -> &'static str {
    let Some(version) = installed else {
        return "not_installed";
    };
    match semver_triple(version) {
        Some(t) if t > (2, 11, 0) => "unknown",
        Some(t) if t >= (2, 0, 2) => "current",
        Some(t) if t >= (0, 43, 1) => "outdated",
        Some(t) if t >= (0, 43, 0) => "partial",
        _ => "unknown",
    }
}

/// Wait for a child process with a hard deadline, polling `try_wait` so a hung
/// CLI cannot block the check forever. `None` on spawn failure, wait error or
/// timeout (the child is killed on timeout).
fn run_with_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    }
    child.wait_with_output().ok()
}

/// Run `kimi --version` and parse the version out of it. Windows goes through
/// `cmd /C` so npm-style `kimi.cmd` shims resolve as well; a missing binary, a
/// timeout and unparseable output all collapse to `None`.
fn detect_kimi_code_version() -> Option<String> {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").arg("kimi").arg("--version");
        c
    } else {
        let mut c = std::process::Command::new("kimi");
        c.arg("--version");
        c
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window flashing next to the GUI.
        cmd.creation_flags(0x08000000);
    }

    let output = run_with_timeout(cmd, KIMI_CODE_VERSION_TIMEOUT)?;
    // The version normally lands on stdout; some shims write it to stderr, so
    // fall back to stderr only for a successful exit — a failed command's
    // error text must not be scraped for digits.
    if let Some(version) = parse_kimi_version(&String::from_utf8_lossy(&output.stdout)) {
        return Some(version);
    }
    if !output.status.success() {
        return None;
    }
    parse_kimi_version(&String::from_utf8_lossy(&output.stderr))
}

/// Locally installed kimi-code CLI version, `None` when the CLI is missing,
/// times out, or prints nothing parseable. Blocking work runs off the UI
/// thread so the 5s deadline cannot freeze the window.
#[tauri::command]
pub async fn get_kimi_code_version() -> Option<String> {
    tauri::async_runtime::spawn_blocking(detect_kimi_code_version)
        .await
        .unwrap_or(None)
}

/// Latest upstream kimi-code release, normalized to a bare version by
/// `normalize_release_tag`. Mirrors `check_for_update`: GitHub requires a
/// User-Agent, the timeout keeps the check snappy, and network/parse failures
/// surface as `Err` so the UI can tell "unknown" apart from "no release".
#[tauri::command]
pub async fn get_kimi_code_latest() -> Result<Option<String>, String> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("KimiSwitch/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| format!("client build failed: {e}"))?;

    let releases: serde_json::Value = client
        .get(KIMI_CODE_RELEASES_API)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("parse failed: {e}"))?;

    Ok(latest_kimi_code_cli_release(&releases))
}

/// Latest published CLI release. The repository also ships desktop and editor
/// releases, so `/releases/latest` can point at another product entirely.
fn latest_kimi_code_cli_release(releases: &serde_json::Value) -> Option<String> {
    releases.as_array()?.iter().find_map(|release| {
        if release.get("draft").and_then(|v| v.as_bool()).unwrap_or(false)
            || release
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        {
            return None;
        }
        release
            .get("tag_name")
            .and_then(|v| v.as_str())
            .filter(|tag| tag.starts_with(KIMI_CODE_CLI_TAG_PREFIX))
            .map(normalize_release_tag)
            .filter(|tag| !tag.is_empty())
    })
}

/// Reduce a release tag to a bare version. Upstream does not use plain
/// `v1.2.3` tags — they look like `@moonshot-ai/kimi-code@2.0.2` — so pull the
/// first `major.minor.patch` triple out of whatever shape shows up; only when
/// that fails fall back to the tag minus a leading `v`.
fn normalize_release_tag(tag: &str) -> String {
    if let Some(version) = parse_kimi_version(tag) {
        return version;
    }
    tag.trim()
        .trim_start_matches(|c: char| c == 'v' || c == 'V')
        .to_string()
}

/// Installed version + upstream latest + adaptation status, in one round trip
/// for the Settings card. A failing upstream lookup degrades to
/// `latest: None` instead of an error so the local half still renders.
#[tauri::command]
pub async fn get_kimi_code_version_info() -> KimiCodeVersionInfo {
    let installed = get_kimi_code_version().await;
    let latest = get_kimi_code_latest().await.unwrap_or(None);
    KimiCodeVersionInfo {
        status: kimi_code_status(installed.as_deref()).to_string(),
        installed,
        latest,
    }
}

#[cfg(test)]
mod kimi_code_version_tests {
    use super::*;

    #[test]
    fn parses_bare_and_decorated_version_output() {
        assert_eq!(parse_kimi_version("2.0.2"), Some("2.0.2".to_string()));
        assert_eq!(parse_kimi_version("0.43.1\n"), Some("0.43.1".to_string()));
        assert_eq!(
            parse_kimi_version("kimi-code v1.2.3"),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            parse_kimi_version("kimi-code 0.43.1 (build abc123)"),
            Some("0.43.1".to_string())
        );
        // A not-found error or empty output must not yield a version.
        assert_eq!(parse_kimi_version("'kimi' is not recognized"), None);
        assert_eq!(parse_kimi_version(""), None);
    }

    #[test]
    fn semver_triple_handles_prefix_and_suffix() {
        assert_eq!(semver_triple("v2.0.2"), Some((2, 0, 2)));
        assert_eq!(semver_triple("0.43.1-beta.2"), Some((0, 43, 1)));
        assert_eq!(semver_triple("2.0"), Some((2, 0, 0)));
        assert_eq!(semver_triple(" 1.2.3 "), Some((1, 2, 3)));
        assert_eq!(semver_triple("nope"), None);
        assert_eq!(semver_triple(""), None);
    }

    #[test]
    fn normalizes_the_upstream_tag_shapes() {
        // Upstream ships scoped npm-style tags, not plain `vX.Y.Z`.
        assert_eq!(
            normalize_release_tag("@moonshot-ai/kimi-code@2.0.2"),
            "2.0.2".to_string()
        );
        assert_eq!(normalize_release_tag("v0.43.1"), "0.43.1".to_string());
        assert_eq!(normalize_release_tag("2.0.2"), "2.0.2".to_string());
        // Unparseable tag falls back to the raw tag minus a leading `v`.
        assert_eq!(normalize_release_tag("nightly"), "nightly".to_string());
        assert_eq!(normalize_release_tag(""), String::new());
    }

    #[test]
    fn latest_release_selects_the_stable_cli_tag() {
        let releases = serde_json::json!([
            {
                "tag_name": "kimi-code-desktop@1.8.0-canary.20261216032428-15a2e05",
                "draft": false,
                "prerelease": true
            },
            {
                "tag_name": "kimi-code-desktop@1.7.1",
                "draft": false,
                "prerelease": false
            },
            {
                "tag_name": "@moonshot-ai/kimi-code@2.11.0-rc.1",
                "draft": false,
                "prerelease": true
            },
            {
                "tag_name": "@moonshot-ai/kimi-code@2.10.1",
                "draft": false,
                "prerelease": false
            }
        ]);
        assert_eq!(
            latest_kimi_code_cli_release(&releases).as_deref(),
            Some("2.10.1")
        );

        let desktop_only = serde_json::json!([
            { "tag_name": "kimi-code-desktop@1.7.1", "draft": false, "prerelease": false }
        ]);
        assert_eq!(latest_kimi_code_cli_release(&desktop_only), None);
    }

    #[test]
    fn status_follows_the_adaptation_baseline() {
        assert_eq!(kimi_code_status(None), "not_installed");
        assert_eq!(kimi_code_status(Some("2.0.2")), "current");
        assert_eq!(kimi_code_status(Some("2.1.0")), "current");
        assert_eq!(kimi_code_status(Some("2.4.1")), "current");
        assert_eq!(kimi_code_status(Some("2.5.0")), "current");
        assert_eq!(kimi_code_status(Some("2.5.2")), "current");
        assert_eq!(kimi_code_status(Some("2.7.0")), "current");
        assert_eq!(kimi_code_status(Some("2.8.0")), "current");
        assert_eq!(kimi_code_status(Some("2.8.1")), "current");
        assert_eq!(kimi_code_status(Some("2.8.2")), "current");
        assert_eq!(kimi_code_status(Some("2.9.0")), "current");
        assert_eq!(kimi_code_status(Some("2.9.1")), "current");
        assert_eq!(kimi_code_status(Some("2.10.0")), "current");
        assert_eq!(kimi_code_status(Some("2.10.1")), "current");
        assert_eq!(kimi_code_status(Some("2.10.2")), "current");
        assert_eq!(kimi_code_status(Some("2.11.0")), "current");
        assert_eq!(kimi_code_status(Some("2.11.1")), "unknown");
        assert_eq!(kimi_code_status(Some("3.0.0")), "unknown");
        assert_eq!(kimi_code_status(Some("0.43.1")), "outdated");
        assert_eq!(kimi_code_status(Some("2.0.1")), "outdated");
        assert_eq!(kimi_code_status(Some("0.43.0")), "partial");
        assert_eq!(kimi_code_status(Some("0.42.9")), "unknown");
        assert_eq!(kimi_code_status(Some("garbage")), "unknown");
    }

    #[test]
    fn status_treats_the_2_5_x_line_as_current() {
        // Pre-release / build suffixes must not fall below the 2.5.0 gate.
        assert_eq!(kimi_code_status(Some("2.5.0-canary.20261030040529-bd0d4de")), "current");
        assert_eq!(kimi_code_status(Some("v2.5.2")), "current");
        assert_eq!(kimi_code_status(Some("2.6.0")), "current");
    }

    #[test]
    fn missing_binary_yields_none_instead_of_hanging() {
        let cmd = std::process::Command::new("kimi-code-not-installed-xyz");
        assert!(run_with_timeout(cmd, Duration::from_secs(2)).is_none());
    }
}

#[cfg(test)]
mod asset_picker_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn published_release_skips_draft_and_prerelease() {
        // Gitea/GitHub 顺序：最新在前。若最新是 draft 或 rc，必须跳到下一个
        // 正式版，否则会把未发布/预发布版本当成更新推给用户。
        let releases = json!([
            { "tag_name": "v0.9.0", "draft": false, "prerelease": true },
            { "tag_name": "v0.8.5", "draft": true, "prerelease": false },
            { "tag_name": "v0.8.4", "draft": false, "prerelease": false },
        ]);
        assert_eq!(
            pick_published_release(&releases)
                .and_then(|r| r.get("tag_name"))
                .and_then(|v| v.as_str()),
            Some("v0.8.4")
        );
    }

    #[test]
    fn published_release_takes_the_newest_when_all_are_stable() {
        let releases = json!([
            { "tag_name": "v0.8.5", "draft": false, "prerelease": false },
            { "tag_name": "v0.8.4", "draft": false, "prerelease": false },
        ]);
        assert_eq!(
            pick_published_release(&releases)
                .and_then(|r| r.get("tag_name"))
                .and_then(|v| v.as_str()),
            Some("v0.8.5")
        );
    }

    #[test]
    fn published_release_none_when_empty_or_all_unpublished() {
        assert!(pick_published_release(&json!([])).is_none());
        assert!(pick_published_release(&json!([
            { "tag_name": "v1.0.0-rc1", "prerelease": true }
        ]))
        .is_none());
        // 非数组（错误响应体）不得 panic
        assert!(pick_published_release(&json!({ "message": "rate limited" })).is_none());
    }

    fn assets(names: &[&str]) -> Vec<serde_json::Value> {
        names
            .iter()
            .map(|n| {
                json!({
                    "name": n,
                    "browser_download_url": format!("https://example.com/{n}"),
                })
            })
            .collect()
    }

    #[test]
    fn windows_prefers_nsis_setup_exe_over_msi() {
        let assets = assets(&[
            "Kimi.Switch_0.8.3_x64_en-US.msi",
            "Kimi.Switch_0.8.3_x64-setup.exe",
            "Kimi.Switch_0.8.3_aarch64.dmg",
        ]);
        let url = pick_asset_for_os(&assets, "windows");
        assert_eq!(
            url.as_deref(),
            Some("https://example.com/Kimi.Switch_0.8.3_x64-setup.exe")
        );
    }

    #[test]
    fn windows_falls_back_to_msi_when_no_setup_exe() {
        // Pre-v0.8.3 releases (and older Gitea releases) ship only the .msi.
        let assets = assets(&["Kimi.Switch_0.8.2_x64_en-US.msi"]);
        let url = pick_asset_for_os(&assets, "windows");
        assert_eq!(
            url.as_deref(),
            Some("https://example.com/Kimi.Switch_0.8.2_x64_en-US.msi")
        );
    }

    #[test]
    fn macos_picks_dmg() {
        let assets = assets(&["KimiSwitch_0.7.0_x64_en-US.msi", "KimiSwitch_0.7.0_aarch64.dmg", "KimiSwitch_0.7.0_amd64.AppImage"]);
        let url = pick_asset_for_os(&assets, "macos");
        assert_eq!(url.as_deref(), Some("https://example.com/KimiSwitch_0.7.0_aarch64.dmg"));
    }

    #[test]
    fn linux_picks_appimage() {
        let assets = assets(&["KimiSwitch_0.7.0_x64_en-US.msi", "KimiSwitch_0.7.0_aarch64.dmg", "KimiSwitch_0.7.0_amd64.AppImage"]);
        let url = pick_asset_for_os(&assets, "linux");
        assert_eq!(url.as_deref(), Some("https://example.com/KimiSwitch_0.7.0_amd64.AppImage"));
    }

    #[test]
    fn missing_target_returns_none() {
        let assets = assets(&["KimiSwitch_0.7.0_x64_en-US.msi"]);
        let url = pick_asset_for_os(&assets, "macos");
        assert_eq!(url, None);
    }

    #[test]
    fn empty_assets_returns_none() {
        let url = pick_asset_for_os(&[], "linux");
        assert_eq!(url, None);
    }

    #[test]
    fn unknown_os_returns_none() {
        let assets = assets(&["KimiSwitch_0.7.0_x64_en-US.msi"]);
        let url = pick_asset_for_os(&assets, "freebsd");
        assert_eq!(url, None);
    }

    #[test]
    fn github_download_adds_proxy_only_as_fallback() {
        let direct = "https://github.com/billowliu2/KimiSwitch/releases/download/v0.9.6/Kimi.Switch_x64-setup.exe";
        assert_eq!(
            update_download_urls(direct),
            vec![direct.to_string(), format!("{GH_PROXY_PREFIX}{direct}")]
        );
        let api = GITHUB_RELEASES_API;
        assert_eq!(github_mirror_url(api).as_deref(), Some(
            "https://gh-proxy.com/https://api.github.com/repos/billowliu2/KimiSwitch/releases?per_page=1"
        ));
    }

    #[test]
    fn non_github_and_existing_proxy_urls_are_not_rewritten() {
        let gitea = "https://git.codingplan.site/admin/KimiCodeSwitch/releases/download/v0.9.6/setup.exe";
        assert_eq!(update_download_urls(gitea), vec![gitea.to_string()]);
        let proxied = format!("{GH_PROXY_PREFIX}{GITHUB_RELEASES_API}");
        assert_eq!(update_download_urls(&proxied), vec![proxied]);
        assert_eq!(github_mirror_url("https://github.com.evil.example/a"), None);
    }
}

/// Open an external https/http URL in the system default browser.
/// Uses the Rust opener directly (bypassing the JS plugin scope) so it
/// works regardless of capability scope configuration.
#[tauri::command]
pub fn open_external_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}
// ---------------------------------------------------------------------------
// Kimi OAuth device-code sign-in (in-app replacement for `kimi login`)
// ---------------------------------------------------------------------------

/// Step 1: ask the region's OAuth host for a user_code + verification URI.
/// `region` is `"cn"` (default) or `"global"`.
#[tauri::command]
pub async fn kimi_oauth_start(
    region: Option<String>,
) -> Result<crate::oauth::DeviceAuthorization, String> {
    let region = crate::oauth::KimiRegion::from_opt(region.as_deref());
    crate::oauth::start_device_authorization(region).await
}

/// Step 2: poll the region's token endpoint until the user approves. On
/// success the tokens are written to the region's credentials file and the
/// provider is provisioned in config.toml (`kimi login` no longer needed).
/// Errors are transient (network); deterministic outcomes (pending / success /
/// expired / denied / timeout) come back in the enum.
#[tauri::command]
pub async fn kimi_oauth_poll(
    device_code: String,
    interval: i64,
    region: Option<String>,
) -> Result<crate::oauth::DevicePollStatus, String> {
    let region = crate::oauth::KimiRegion::from_opt(region.as_deref());
    crate::oauth::poll_device_token(&device_code, interval, region).await
}

// ---------------------------------------------------------------------------
// Experimental feature env-var probe (Kimi Code experimental flags)
// ---------------------------------------------------------------------------

/// Read the Kimi Code environment variables that are currently set (non-empty)
/// in this process's environment. Every `[experimental]` feature env var is
/// probed — the frontend uses a per-feature env var to mark the matching
/// config.toml `[experimental]` toggle as locked, since a single-feature env
/// var outranks the config file in Kimi Code's flag resolution. The master
/// `KIMI_CODE_EXPERIMENTAL_FLAG` (2.9.0+: only the beta tier) and
/// `KIMI_CODE_LEGACY_FLAG` are probed too — the latter lets AgentSettingsPanel
/// decide whether to dual-write the v1 engine's loop_control keys.
///
/// As of Kimi Code 2.11.0 the upstream registry holds 9 flags, 5 of which have
/// a `tui` stage: notify_user, tower, auto_review, prompt_prediction and
/// tui_dom. wait_for retired and read_media_merged graduated. The other four
/// (session_mentions, sidebar_multi_tab, context_inspector, ui_plugins) are
/// desktop/web-only and are not editable in this app, so their env vars are
/// not probed. `worktree` no longer exists upstream.
///
/// Non-flag probes: `KIMI_CODE_LEGACY_FLAG` (v1 engine switch) and
/// `KIMI_CODE_WATCH` (kimi-code 2.0.1+ `[watch] enabled` override) are not
/// experimental flags — they gate a config section instead — but they are
/// returned through the same map so the frontend can show the config value
/// that is actually in effect.
///
/// The flag id → env var mapping mirrors `EXPERIMENTAL_FLAGS` in
/// src/lib/subagent-settings.ts; keep both lists in sync.
///
/// Truthy values per the CLI: `1` / `true` / `yes` / `on` (case-insensitive);
/// the raw values are returned and the truthy check happens on the frontend.
static EXPERIMENTAL_FLAG_ENV_VARS: [(&str, &str); 5] = [
    ("notify_user", "KIMI_CODE_EXPERIMENTAL_NOTIFY_USER"),
    ("tower", "KIMI_CODE_EXPERIMENTAL_TOWER"),
    ("auto_review", "KIMI_CODE_EXPERIMENTAL_AUTO_REVIEW"),
    (
        "prompt_prediction",
        "KIMI_CODE_EXPERIMENTAL_PROMPT_PREDICTION",
    ),
    ("tui_dom", "KIMI_CODE_EXPERIMENTAL_TUI_DOM"),
];

#[tauri::command]
pub fn get_experimental_env_status() -> HashMap<String, String> {
    const VARS: [(&str, &str); 8] = [
        // The five [experimental.cli] feature flags.
        EXPERIMENTAL_FLAG_ENV_VARS[0],
        EXPERIMENTAL_FLAG_ENV_VARS[1],
        EXPERIMENTAL_FLAG_ENV_VARS[2],
        EXPERIMENTAL_FLAG_ENV_VARS[3],
        EXPERIMENTAL_FLAG_ENV_VARS[4],
        // Non-flag probes consumed by the frontend:
        ("master", "KIMI_CODE_EXPERIMENTAL_FLAG"),
        ("legacy", "KIMI_CODE_LEGACY_FLAG"),
        // Not an experimental flag either: the `[watch] enabled` override
        // (kimi-code 2.0.1+). Consumed by AgentSettingsPanel's watch toggle.
        ("watch", "KIMI_CODE_WATCH"),
    ];
    let mut out = HashMap::new();
    for (_, name) in VARS {
        if let Ok(value) = std::env::var(name) {
            if !value.trim().is_empty() {
                out.insert(name.to_string(), value);
            }
        }
    }
    out
}

#[cfg(test)]
mod experimental_env_probe_tests {
    use super::*;

    #[test]
    fn experimental_env_probe_matches_kimi_code_2_11_0() {
        assert_eq!(
            EXPERIMENTAL_FLAG_ENV_VARS.map(|(_, name)| name),
            [
                "KIMI_CODE_EXPERIMENTAL_NOTIFY_USER",
                "KIMI_CODE_EXPERIMENTAL_TOWER",
                "KIMI_CODE_EXPERIMENTAL_AUTO_REVIEW",
                "KIMI_CODE_EXPERIMENTAL_PROMPT_PREDICTION",
                "KIMI_CODE_EXPERIMENTAL_TUI_DOM",
            ]
        );
    }
}

#[cfg(test)]
mod usage_key_tests {
    use super::*;
    use serde_json::Value;

    fn provider(
        api_key: Option<&str>,
        api_key_env: Option<&str>,
        env: IndexMap<String, String>,
    ) -> Provider {
        Provider {
            name: "p".to_string(),
            provider_type: ProviderType::Openai,
            base_url: None,
            api_key: api_key.map(String::from),
            api_key_env: api_key_env.map(String::from),
            env,
            note: None,
            official_url: None,
            managed: false,
            enabled: true,
            active: false,
            icon: None,
            icon_color: None,
            raw_other: Value::Null,
            usage_kinds: None,
            usage_config: None,
        }
    }

    #[test]
    fn api_key_env_resolves_from_the_process_environment() {
        std::env::set_var("KIMI_SWITCH_TEST_KEY_FROM_ENV", "sk-from-env");
        let p = provider(None, Some("KIMI_SWITCH_TEST_KEY_FROM_ENV"), IndexMap::new());
        assert_eq!(
            resolve_usage_api_key(&p).unwrap().as_deref(),
            Some("sk-from-env")
        );
    }

    #[test]
    fn api_key_env_outranks_a_stored_api_key() {
        std::env::set_var("KIMI_SWITCH_TEST_KEY_WINS", "sk-from-env");
        let p = provider(
            Some("sk-stored"),
            Some("KIMI_SWITCH_TEST_KEY_WINS"),
            IndexMap::new(),
        );
        assert_eq!(
            resolve_usage_api_key(&p).unwrap().as_deref(),
            Some("sk-from-env")
        );
    }

    #[test]
    fn unset_api_key_env_fails_naming_provider_and_variable() {
        let mut p = provider(None, Some("KIMI_SWITCH_TEST_KEY_MISSING"), IndexMap::new());
        p.name = "my-proxy".to_string();
        let err = resolve_usage_api_key(&p).unwrap_err();
        assert!(err.contains("my-proxy"), "{err}");
        assert!(err.contains("KIMI_SWITCH_TEST_KEY_MISSING"), "{err}");
    }

    #[test]
    fn blank_api_key_env_value_fails_and_blank_field_falls_through() {
        std::env::set_var("KIMI_SWITCH_TEST_KEY_BLANK", "   ");
        let p = provider(None, Some("KIMI_SWITCH_TEST_KEY_BLANK"), IndexMap::new());
        assert!(resolve_usage_api_key(&p).is_err());

        // An empty field (env mode selected, name not typed yet) is not a
        // reference at all — the stored key is used.
        let p = provider(Some("sk-stored"), Some(""), IndexMap::new());
        assert_eq!(
            resolve_usage_api_key(&p).unwrap().as_deref(),
            Some("sk-stored")
        );
    }

    #[test]
    fn falls_back_to_stored_key_then_provider_env_section() {
        let p = provider(Some("sk-stored"), None, IndexMap::new());
        assert_eq!(
            resolve_usage_api_key(&p).unwrap().as_deref(),
            Some("sk-stored")
        );

        let mut env = IndexMap::new();
        env.insert("OPENAI_API_KEY".to_string(), "sk-env-section".to_string());
        let p = provider(None, None, env);
        assert_eq!(
            resolve_usage_api_key(&p).unwrap().as_deref(),
            Some("sk-env-section")
        );

        let p = provider(None, None, IndexMap::new());
        assert_eq!(resolve_usage_api_key(&p).unwrap(), None);
    }
}

/// End-to-end persistence tests for the Kimi Code agent: a UI edit followed
/// by save_agent_config_command must land in BOTH stores (config.toml and
/// SQLite) and must not resurrect deleted models on the next load.
#[cfg(test)]
mod config_persistence_tests {
    use super::*;

    /// Serialize env mutation with every other env-mutating test in the
    /// binary (shared crate-level lock; see lib.rs `test_state`).
    fn with_env_homes<T>(f: impl FnOnce(&std::path::Path) -> T) -> T {
        let _guard = crate::test_state::lock();
        let home = tempfile::tempdir().unwrap();
        let db_dir = tempfile::tempdir().unwrap();
        std::env::set_var("KIMI_CODE_HOME", home.path());
        std::env::set_var("KIMI_SWITCH_DB_PATH", db_dir.path().join("test.db"));
        db::close_cached_conn_for_tests();
        let out = f(home.path());
        db::close_cached_conn_for_tests();
        std::env::remove_var("KIMI_CODE_HOME");
        std::env::remove_var("KIMI_SWITCH_DB_PATH");
        out
    }

    #[test]
    fn kimi_web_url_reads_token_from_kimi_code_home() {
        with_env_homes(|home| {
            std::fs::write(home.join("server.token"), "test-token\n").unwrap();
            assert_eq!(
                kimi_web_url(),
                format!("{KIMI_WEB_ORIGIN}/#token=test-token")
            );
        });
    }

    const TOML_WITH_STALE_MODELS: &str = r#"
default_model = "opencode-go/longcat-2.5-preview-free"

[providers.opencode-go]
type = "openai"
base_url = "https://opencode.ai/zen/go/v1"
api_key = "sk-test"

[models."opencode-go-copy/deepseek-v4-flash"]
provider = "opencode-go"
model = "deepseek-v4-flash"
max_context_size = 512000

[models."opencode-go-1/space-bunny-free"]
provider = "opencode-go"
model = "space-bunny-free"
max_context_size = 512000

[models."opencode-go/longcat-2.5-preview-free"]
provider = "opencode-go"
model = "longcat-2.5-preview-free"
max_context_size = 1000000
"#;

    #[test]
    fn ui_delete_then_save_persists_to_both_stores_and_never_resurrects() {
        with_env_homes(|home| {
            std::fs::write(home.join("config.toml"), TOML_WITH_STALE_MODELS).unwrap();

            // Load from the seeded config.toml, then mirror it into SQLite to
            // reproduce the user's real state: stale aliases in BOTH stores.
            let mut config = load_agent_config_uncached(Agent::KimiCode).unwrap();
            assert!(config.models.contains_key("opencode-go-copy/deepseek-v4-flash"));
            assert!(config.models.contains_key("opencode-go-1/space-bunny-free"));
            db::save_config(&Agent::KimiCode, &config).unwrap();

            // Simulate the UI's model delete (onModelDelete): drop the stale
            // aliases from the in-memory config, then save.
            config.models.retain(|alias, _| {
                !alias.starts_with("opencode-go-copy/") && !alias.starts_with("opencode-go-1/")
            });
            save_agent_config_command(Agent::KimiCode, config).unwrap();

            // config.toml: stale sections gone, live model kept.
            let toml_text = std::fs::read_to_string(home.join("config.toml")).unwrap();
            assert!(!toml_text.contains("opencode-go-copy"));
            assert!(!toml_text.contains("opencode-go-1"));
            assert!(toml_text.contains("opencode-go/longcat-2.5-preview-free"));

            // SQLite mirror: stale rows gone.
            let db_config = db::load_config(&Agent::KimiCode).unwrap();
            assert!(!db_config.models.contains_key("opencode-go-copy/deepseek-v4-flash"));
            assert!(!db_config.models.contains_key("opencode-go-1/space-bunny-free"));

            // Reload through the real load path: no resurrection from SQLite.
            let reloaded = load_agent_config_uncached(Agent::KimiCode).unwrap();
            assert!(!reloaded.models.contains_key("opencode-go-copy/deepseek-v4-flash"));
            assert!(!reloaded.models.contains_key("opencode-go-1/space-bunny-free"));
            assert!(reloaded.models.contains_key("opencode-go/longcat-2.5-preview-free"));
        });
    }

    #[test]
    fn cli_added_provider_and_model_survive_a_later_save() {
        // End-to-end for the save path: the CLI keeps writing config.toml
        // (catalog onboarding adds [providers.*]/[models.*]) between our load
        // and our save. Those entries are not in the import-time baseline, so
        // the save must keep them instead of overwriting both tables.
        with_env_homes(|home| {
            std::fs::write(home.join("config.toml"), TOML_WITH_STALE_MODELS).unwrap();
            let config = load_agent_config_uncached(Agent::KimiCode).unwrap();

            // The CLI onboards another provider + model behind our back.
            let cli_updated = format!(
                "{}\n[providers.cli-added]\ntype = \"openai\"\nbase_url = \"https://cli.example.com/v1\"\napi_key = \"sk-cli\"\n\n[models.\"cli-added/cli-model\"]\nprovider = \"cli-added\"\nmodel = \"cli-model\"\nmax_context_size = 64000\n",
                TOML_WITH_STALE_MODELS.trim_end()
            );
            std::fs::write(home.join("config.toml"), cli_updated).unwrap();

            // Saving the stale in-memory config must not wipe the CLI entries.
            save_agent_config_command(Agent::KimiCode, config).unwrap();

            let toml_text = std::fs::read_to_string(home.join("config.toml")).unwrap();
            assert!(
                toml_text.contains("[providers.cli-added]"),
                "CLI-added provider must survive the save:\n{toml_text}"
            );
            assert!(toml_text.contains("\"cli-added/cli-model\""));
            // The UI-managed blocks are still written as before.
            assert!(toml_text.contains("[providers.opencode-go]"));
        });
    }

    #[test]
    fn sqlite_models_whose_provider_was_deleted_do_not_resurrect() {
        with_env_homes(|home| {
            // config.toml already clean: only the live provider + model.
            let toml = r#"
default_model = "opencode-go/longcat-2.5-preview-free"

[providers.opencode-go]
type = "openai"
base_url = "https://opencode.ai/zen/go/v1"
api_key = "sk-test"

[models."opencode-go/longcat-2.5-preview-free"]
provider = "opencode-go"
model = "longcat-2.5-preview-free"
max_context_size = 1000000
"#;
            std::fs::write(home.join("config.toml"), toml).unwrap();

            // Seed SQLite with a zombie model whose provider no longer exists
            // (left behind by an old rename-then-delete).
            let mut providers = IndexMap::new();
            providers.insert(
                "opencode-go".to_string(),
                Provider {
                    name: "opencode-go".to_string(),
                    provider_type: ProviderType::Openai,
                    base_url: Some("https://opencode.ai/zen/go/v1".to_string()),
                    api_key: Some("sk-test".to_string()),
                    api_key_env: None,
                    env: IndexMap::new(),
                    note: None,
                    official_url: None,
                    managed: false,
                    enabled: true,
                    active: true,
                    icon: None,
                    icon_color: None,
                    raw_other: serde_json::Value::Null,
                    usage_kinds: None,
                    usage_config: None,
                },
            );
            let mut models = IndexMap::new();
            models.insert(
                "opencode-go-copy/deepseek-v4-flash".to_string(),
                Model {
                    alias: "opencode-go-copy/deepseek-v4-flash".to_string(),
                    provider: "opencode-go-copy".to_string(),
                    model: "deepseek-v4-flash".to_string(),
                    provider_id: None,
                    name: None,
                    aliases: vec![],
                    max_context_size: 512_000,
                    display_name: None,
                    supports_1m: false,
                    capabilities: vec![],
                    raw_other: serde_json::Value::Null,
                },
            );
            let seeded = Config {
                default_model: Some("opencode-go/longcat-2.5-preview-free".to_string()),
                providers,
                models,
                raw_other: serde_json::Value::Null,
                imported_section_keys: vec![],
                imported_provider_names: vec![],
                imported_model_aliases: vec![],
            };
            db::save_config(&Agent::KimiCode, &seeded).unwrap();

            // Loading must NOT merge the zombie back: its provider is gone,
            // so it can never be shown or selected, and merging it would
            // rewrite it into config.toml on the next save.
            let loaded = load_agent_config_uncached(Agent::KimiCode).unwrap();
            assert!(!loaded.models.contains_key("opencode-go-copy/deepseek-v4-flash"));
            assert!(loaded.models.contains_key("opencode-go/longcat-2.5-preview-free"));

            // And a save after that load must keep config.toml clean.
            save_agent_config_command(Agent::KimiCode, loaded).unwrap();
            let toml_text = std::fs::read_to_string(home.join("config.toml")).unwrap();
            assert!(!toml_text.contains("opencode-go-copy"));
        });
    }

    #[test]
    fn sqlite_kimi_v2_model_identity_and_legacy_roundtrip() {
        // Regression: the SQLite fallback store must persist the kimi-code 2.8
        // v2 model identity (provider_id/name/aliases) and the empty legacy
        // provider/model fields through a real load → save → load round-trip.
        // The old implementation dropped provider_id/name/aliases to None/[]
        // on both writes and reads, so a model that is v2-identity only would
        // lose its identity — this test locks that in.
        with_env_homes(|_home| {
            // A v2 model (legacy provider/model empty) plus a legacy model.
            let mut providers = IndexMap::new();
            providers.insert(
                "aws".to_string(),
                Provider {
                    name: "aws".to_string(),
                    provider_type: ProviderType::Bedrock,
                    base_url: None,
                    api_key: None,
                    api_key_env: None,
                    env: IndexMap::new(),
                    note: None,
                    official_url: None,
                    managed: false,
                    enabled: true,
                    active: true,
                    icon: None,
                    icon_color: None,
                    raw_other: serde_json::Value::Null,
                    usage_kinds: None,
                    usage_config: None,
                },
            );
            let mut models = IndexMap::new();
            models.insert(
                "direct".to_string(),
                Model {
                    alias: "direct".to_string(),
                    provider: String::new(),
                    model: String::new(),
                    provider_id: Some("aws".to_string()),
                    name: Some("anthropic.claude-sonnet".to_string()),
                    aliases: vec!["fast".to_string(), "sonnet".to_string()],
                    max_context_size: 200_000,
                    display_name: None,
                    supports_1m: false,
                    capabilities: vec![],
                    raw_other: serde_json::Value::Null,
                },
            );
            models.insert(
                "opencode-go/longcat".to_string(),
                Model {
                    alias: "opencode-go/longcat".to_string(),
                    provider: "opencode-go".to_string(),
                    model: "longcat-2.5".to_string(),
                    provider_id: None,
                    name: None,
                    aliases: vec!["lc".to_string()],
                    max_context_size: 1_000_000,
                    display_name: None,
                    supports_1m: true,
                    capabilities: vec![],
                    raw_other: serde_json::Value::Null,
                },
            );
            let config = Config {
                default_model: Some("direct".to_string()),
                providers,
                models,
                raw_other: serde_json::Value::Null,
                imported_section_keys: vec![],
                imported_provider_names: vec![],
                imported_model_aliases: vec![],
            };

            db::save_config(&Agent::KimiCode, &config).unwrap();
            let loaded = db::load_config(&Agent::KimiCode).unwrap();

            // v2-only model keeps its identity verbatim.
            let v2 = loaded.models.get("direct").unwrap();
            assert_eq!(v2.provider_id.as_deref(), Some("aws"));
            assert_eq!(v2.name.as_deref(), Some("anthropic.claude-sonnet"));
            assert_eq!(v2.aliases, vec!["fast".to_string(), "sonnet".to_string()]);
            // The empty legacy identity is preserved (a v2 model must not
            // silently acquire legacy provider/model from somewhere else).
            assert_eq!(v2.provider, "");
            assert_eq!(v2.model, "");

            // Legacy model keeps its legacy identity and its aliases.
            let legacy = loaded.models.get("opencode-go/longcat").unwrap();
            assert_eq!(legacy.provider, "opencode-go");
            assert_eq!(legacy.model, "longcat-2.5");
            assert_eq!(legacy.provider_id, None);
            assert_eq!(legacy.name, None);
            assert_eq!(legacy.aliases, vec!["lc".to_string()]);

            let roundtrip = db::save_config(&Agent::KimiCode, &loaded).and_then(|_| {
                db::load_config(&Agent::KimiCode)
            });
            let roundtrip = roundtrip.unwrap();
            assert_eq!(
                roundtrip.models.get("direct").unwrap().provider_id.as_deref(),
                Some("aws")
            );
            assert_eq!(
                roundtrip.models.get("direct").unwrap().name.as_deref(),
                Some("anthropic.claude-sonnet")
            );
            assert_eq!(
                roundtrip.models.get("direct").unwrap().aliases,
                vec!["fast".to_string(), "sonnet".to_string()]
            );
            assert_eq!(roundtrip.models.get("direct").unwrap().provider, "");
            assert_eq!(roundtrip.models.get("direct").unwrap().model, "");
            assert_eq!(
                roundtrip.models.get("opencode-go/longcat").unwrap().provider,
                "opencode-go"
            );
            assert_eq!(
                roundtrip.models.get("opencode-go/longcat").unwrap().model,
                "longcat-2.5"
            );
        });
    }

    #[test]
    fn migration_adds_v2_model_columns_and_keeps_existing_rows() {
        // A pre-existing models table WITHOUT the v2 identity columns (an old
        // install) must be migrated by db::load_config: after the ALTER TABLE
        // columns are added, the legacy provider/model rows still load and the
        // new columns read as empty (providers fall back to legacy, aliases to
        // the '[]' default).
        with_env_homes(|home| {
            // Drop the connection cache so the manually-created old-schema db
            // below is what init_db will open and migrate.
            let db_path = std::env::var_os("KIMI_SWITCH_DB_PATH").unwrap();
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE providers (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        agent TEXT NOT NULL,
                        name TEXT NOT NULL,
                        provider_type TEXT NOT NULL,
                        base_url TEXT,
                        api_key TEXT,
                        api_key_env TEXT,
                        env TEXT,
                        note TEXT,
                        official_url TEXT,
                        managed INTEGER NOT NULL DEFAULT 0,
                        enabled INTEGER NOT NULL DEFAULT 1,
                        active INTEGER NOT NULL DEFAULT 0,
                        raw_other TEXT,
                        UNIQUE(agent, name)
                    );
                CREATE TABLE models (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        agent TEXT NOT NULL,
                        alias TEXT NOT NULL,
                        provider_name TEXT NOT NULL,
                        model TEXT NOT NULL,
                        max_context_size INTEGER NOT NULL,
                        display_name TEXT,
                        supports_1m INTEGER NOT NULL DEFAULT 0,
                        capabilities TEXT,
                        raw_other TEXT,
                        UNIQUE(agent, alias)
                    );
                CREATE TABLE settings (
                        key TEXT PRIMARY KEY,
                        value TEXT NOT NULL
                    );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO models
                 (agent, alias, provider_name, model, max_context_size)
                 VALUES ('kimi_code', 'p1/m1', 'p1', 'm1', 128000)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO providers
                 (agent, name, provider_type)
                 VALUES ('kimi_code', 'p1', 'openai')",
                [],
            )
            .unwrap();
            drop(conn);
            let _ = home;

            let loaded = db::load_config(&Agent::KimiCode).unwrap();
            let model = loaded.models.get("p1/m1").unwrap();
            assert_eq!(model.provider, "p1");
            assert_eq!(model.model, "m1");
            assert_eq!(model.provider_id, None);
            assert_eq!(model.name, None);
            assert_eq!(model.aliases, Vec::<String>::new());
            assert!(loaded.providers.contains_key("p1"));

            // Idempotency: a second load runs the same migration and succeeds.
            db::load_config(&Agent::KimiCode).unwrap();
        });
    }

    #[test]
    fn sqlite_fallback_recovers_a_providerid_only_model_missing_from_config_toml() {
        // Command-layer regression: config.toml lists a provider but NO models
        // at all; the model lives only in the SQLite fallback store as a v2
        // providerId/name/aliases row (empty legacy provider/model). The merge
        // in load_agent_config_uncached must resolve the model's provider via
        // provider_id first (falling back to legacy `provider`), so the model
        // and its full identity are recovered. The old code checked only
        // `m.provider`, which is "" here, so it skipped the model entirely.
        with_env_homes(|home| {
            // config.toml has the provider but no [models."..."] sections.
            let toml = r#"
default_model = "aws/sonnet"

[providers.aws]
type = "bedrock"
"#;
            std::fs::write(home.join("config.toml"), toml).unwrap();

            // SQLite holds a v2-only model bound to that provider plus an
            // aliases list.
            let mut providers = IndexMap::new();
            providers.insert(
                "aws".to_string(),
                Provider {
                    name: "aws".to_string(),
                    provider_type: ProviderType::Bedrock,
                    base_url: None,
                    api_key: None,
                    api_key_env: None,
                    env: IndexMap::new(),
                    note: None,
                    official_url: None,
                    managed: false,
                    enabled: true,
                    active: true,
                    icon: None,
                    icon_color: None,
                    raw_other: serde_json::Value::Null,
                    usage_kinds: None,
                    usage_config: None,
                },
            );
            let mut models = IndexMap::new();
            models.insert(
                "aws/sonnet".to_string(),
                Model {
                    alias: "aws/sonnet".to_string(),
                    provider: String::new(), // v2-only: legacy identity empty
                    model: String::new(),
                    provider_id: Some("aws".to_string()),
                    name: Some("anthropic.claude-sonnet".to_string()),
                    aliases: vec!["fast".to_string()],
                    max_context_size: 200_000,
                    display_name: None,
                    supports_1m: false,
                    capabilities: vec![],
                    raw_other: serde_json::Value::Null,
                },
            );
            db::save_config(
                &Agent::KimiCode,
                &Config {
                    default_model: Some("aws/sonnet".to_string()),
                    providers,
                    models,
                    raw_other: serde_json::Value::Null,
                    imported_section_keys: vec![],
                    imported_provider_names: vec![],
                    imported_model_aliases: vec![],
                },
            )
            .unwrap();

            // Loading through the real command path must recover the model
            // with its full providerId/name/aliases identity.
            let loaded = load_agent_config_uncached(Agent::KimiCode).unwrap();
            let model = loaded.models.get("aws/sonnet").expect(
                "providerId-only model must be recovered from the SQLite fallback store",
            );
            assert_eq!(model.provider_id.as_deref(), Some("aws"));
            assert_eq!(model.name.as_deref(), Some("anthropic.claude-sonnet"));
            assert_eq!(model.aliases, vec!["fast".to_string()]);
            // A v2-only model must not silently acquire legacy identity.
            assert_eq!(model.provider, "");
            assert_eq!(model.model, "");
            assert!(loaded.providers.contains_key("aws"));
        });
    }

    fn plain_provider(name: &str) -> Provider {
        Provider {
            name: name.to_string(),
            provider_type: ProviderType::Openai,
            base_url: Some("https://opencode.ai/zen/go/v1".to_string()),
            api_key: Some("sk-test".to_string()),
            api_key_env: None,
            env: IndexMap::new(),
            note: None,
            official_url: None,
            managed: false,
            enabled: true,
            active: true,
            icon: None,
            icon_color: None,
            raw_other: serde_json::Value::Null,
            usage_kinds: None,
            usage_config: None,
        }
    }

    #[test]
    fn deleting_a_provider_prunes_its_orphan_usage_settings() {
        with_env_homes(|home| {
            std::fs::write(home.join("config.toml"), TOML_WITH_STALE_MODELS).unwrap();
            let mut config = load_agent_config_uncached(Agent::KimiCode).unwrap();

            // Provider present: its usage settings survive the save.
            config.providers.get_mut("opencode-go").unwrap().usage_kinds =
                Some(vec!["plan:opencode_go".to_string()]);
            save_agent_config_command(Agent::KimiCode, config.clone()).unwrap();
            assert_eq!(
                db::get_setting_pub("usage_kinds:opencode-go").unwrap().as_deref(),
                Some(r#"["plan:opencode_go"]"#)
            );

            // Seed orphans the way history did (renamed/deleted providers).
            db::set_setting_pub("usage_kinds:opencode-go-copy", r#"["plan:opencode_go"]"#)
                .unwrap();
            db::set_setting_pub("usage_config:opencode-go-1", "{}").unwrap();
            // Non-usage settings must never be touched by the prune.
            db::set_setting_pub("app.language", "zh").unwrap();

            // Delete the provider (UI semantics) and save.
            config.providers.shift_remove("opencode-go");
            config.models.retain(|_, m| m.provider != "opencode-go");
            config.default_model = None;
            save_agent_config_command(Agent::KimiCode, config).unwrap();

            // The provider's own settings and the historical orphans are gone.
            assert_eq!(db::get_setting_pub("usage_kinds:opencode-go").unwrap(), None);
            assert_eq!(db::get_setting_pub("usage_kinds:opencode-go-copy").unwrap(), None);
            assert_eq!(db::get_setting_pub("usage_config:opencode-go-1").unwrap(), None);
            assert_eq!(db::get_setting_pub("app.language").unwrap().as_deref(), Some("zh"));

            // Re-adding a provider with the same name starts clean (no
            // resurrection of the pruned rows).
            let mut config = load_agent_config_uncached(Agent::KimiCode).unwrap();
            config
                .providers
                .insert("opencode-go".to_string(), plain_provider("opencode-go"));
            save_agent_config_command(Agent::KimiCode, config).unwrap();
            assert_eq!(db::get_setting_pub("usage_kinds:opencode-go").unwrap(), None);
            assert_eq!(db::get_setting_pub("app.language").unwrap().as_deref(), Some("zh"));
        });
    }

    #[test]
    fn pruning_never_touches_the_other_agents_usage_settings() {
        with_env_homes(|home| {
            std::fs::write(home.join("config.toml"), TOML_WITH_STALE_MODELS).unwrap();

            // Pi (the other agent) has its own provider with usage settings.
            let mut pi_providers = IndexMap::new();
            pi_providers.insert("pi-provider".to_string(), plain_provider("pi-provider"));
            db::save_config(
                &Agent::Pi,
                &Config {
                    default_model: None,
                    providers: pi_providers,
                    models: IndexMap::new(),
                    raw_other: serde_json::Value::Null,
                    imported_section_keys: vec![],
                    imported_provider_names: vec![],
                    imported_model_aliases: vec![],
                },
            )
            .unwrap();
            db::set_setting_pub("usage_kinds:pi-provider", r#"["balance:deepseek"]"#)
                .unwrap();
            db::set_setting_pub("usage_config:pi-provider", "{}").unwrap();

            // Save the Kimi Code config (which has no `pi-provider`).
            let config = load_agent_config_uncached(Agent::KimiCode).unwrap();
            save_agent_config_command(Agent::KimiCode, config).unwrap();

            // The other agent's settings survive the prune.
            assert_eq!(
                db::get_setting_pub("usage_kinds:pi-provider").unwrap().as_deref(),
                Some(r#"["balance:deepseek"]"#)
            );
            assert_eq!(db::get_setting_pub("usage_config:pi-provider").unwrap().as_deref(), Some("{}"));
        });
    }
}
