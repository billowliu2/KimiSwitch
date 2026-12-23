//! Kimi Code configuration I/O.
//!
//! Kimi Code stores its configuration in `~/.kimi-code/config.toml`.
//! This module reads/writes that file and converts between Kimi's TOML
//! format and Kimi Switch's internal `Config`/`Provider`/`Model` types.

use std::path::PathBuf;

use anyhow::Context;
use indexmap::IndexMap;
use serde_json::Value;
use toml::value::{Table, Value as TomlValue};

use crate::config_io::backup_file;
use crate::models::{Agent, Config, Model, Provider, ProviderType};

pub type KimiResult<T> = anyhow::Result<T>;

pub fn kimi_code_config_dir() -> PathBuf {
    std::env::var_os("KIMI_CODE_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".kimi-code")))
        .expect("failed to resolve Kimi Code config directory")
}

pub fn kimi_code_config_path() -> PathBuf {
    kimi_code_config_dir().join("config.toml")
}

/// Read the existing Kimi Code `config.toml`, or return an empty table if it
/// does not exist yet.
pub fn load_kimi_code_config() -> KimiResult<TomlValue> {
    let path = kimi_code_config_path();
    if !path.exists() {
        return Ok(TomlValue::Table(Table::new()));
    }
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let value: TomlValue = content
        .parse()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(value)
}

/// Write the given TOML value to Kimi Code's config file, creating the
/// directory if needed and backing up the previous file.
pub fn save_kimi_code_config(value: &TomlValue) -> KimiResult<()> {
    let path = kimi_code_config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }

    if path.exists() {
        backup_file(&path, 7).with_context(|| {
            format!("failed to back up Kimi Code config {}", path.display())
        })?;
    }

    let content = toml::to_string_pretty(value)
        .with_context(|| "failed to serialize Kimi Code config.toml")?;
    std::fs::write(&path, content)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

/// Import a Kimi Code TOML config into Kimi Switch's internal `Config`.
pub fn kimi_code_to_config(value: &TomlValue) -> Config {
    let root = value.as_table().cloned().unwrap_or_default();

    let default_model = root
        .get("default_model")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut providers = IndexMap::new();
    let mut models = IndexMap::new();

    // Read models first so we can determine which provider the default_model
    // belongs to. Only that provider should be marked active in the UI.
    if let Some(models_table) = root.get("models").and_then(|v| v.as_table()) {
        for (alias, mv) in models_table {
            let table = mv.as_table().cloned().unwrap_or_default();
            // kimi-code 2.8 v2 identity: the model references a provider via
            // `provider_id` and a wire model via `name`. The legacy
            // `provider` / `model` keys are separate and keep their own
            // (possibly empty) values, so an empty legacy field is preserved
            // instead of being folded into the v2 identity.
            let provider = table
                .get("provider")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let model_id = table
                .get("model")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_default();
            // An empty-but-present `provider_id`/`name` is preserved as
            // Some("") rather than dropped: it is a distinct "v2 identity set
            // to blank" state from "v2 identity absent" (None). Only the
            // latter falls back to the legacy `provider`/`model` fields on
            // read, so a v2 model cleared to "" does not silently acquire the
            // legacy fields on the next round-trip.
            let provider_id = table
                .get("provider_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let name = table
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let aliases: Vec<String> = table
                .get("aliases")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let max_context_size = table
                .get("max_context_size")
                .and_then(|v| v.as_integer())
                .map(|n| n as u64)
                .unwrap_or(128_000);
            let display_name = table
                .get("display_name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let capabilities: Vec<String> = table
                .get("capabilities")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let supports_1m = max_context_size >= 1_000_000;

            let raw_other = {
                let mut rest = table.clone();
                rest.remove("provider");
                rest.remove("model");
                rest.remove("provider_id");
                rest.remove("name");
                rest.remove("aliases");
                rest.remove("max_context_size");
                rest.remove("display_name");
                rest.remove("capabilities");
                toml_value_to_json(&TomlValue::Table(rest))
            };

            models.insert(
                alias.clone(),
                Model {
                    alias: alias.clone(),
                    provider,
                    model: model_id,
                    provider_id,
                    name,
                    aliases,
                    max_context_size,
                    display_name,
                    supports_1m,
                    capabilities,
                    raw_other,
                },
            );
        }
    }

    let active_provider_name = default_model
        .as_ref()
        .and_then(|alias| models.get(alias))
        .map(|m| m.provider_id.as_deref().unwrap_or(m.provider.as_str()));

    if let Some(providers_table) = root.get("providers").and_then(|v| v.as_table()) {
        for (name, pv) in providers_table {
            let table = pv.as_table().cloned().unwrap_or_default();
            let provider_type = table
                .get("type")
                .and_then(|v| v.as_str())
                .map(ProviderType::from_kimi_type)
                .unwrap_or(ProviderType::Kimi);

            let base_url = table.get("base_url").and_then(|v| v.as_str()).map(|s| s.to_string());
            let api_key = table.get("api_key").and_then(|v| v.as_str()).map(|s| s.to_string());
            // kimi-code 2.0.0+: `api_key_env` names the environment variable
            // holding the credential; it is mutually exclusive with `api_key`.
            // Captured as its own field (not left in raw_other) so export can
            // enforce the exclusivity and the UI can edit it.
            let api_key_env = table
                .get("api_key_env")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let managed = table.contains_key("oauth")
                || table.get("managed").and_then(|v| v.as_bool()).unwrap_or(false);
            let enabled = table.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);

            let env: IndexMap<String, String> = table
                .get("env")
                .and_then(|v| v.as_table())
                .map(|t| {
                    t.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();

            let icon = table
                .get("icon")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let icon_color = table
                .get("icon_color")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());

            let raw_other = {
                let mut rest = table.clone();
                rest.remove("type");
                rest.remove("base_url");
                rest.remove("api_key");
                rest.remove("api_key_env");
                rest.remove("managed");
                rest.remove("enabled");
                rest.remove("env");
                // NOTE: `oauth` is intentionally kept in raw_other so that the
                // exact `storage`/`key` block round-trips verbatim on export.
                // Previously it was stripped here and regenerated on export
                // with a key derived from the provider name, which corrupted
                // the managed:kimi-code credential reference (e.g.
                // "oauth/kimi-code" became "oauth/managed-kimi-code").
                toml_value_to_json(&TomlValue::Table(rest))
            };

            providers.insert(
                name.clone(),
                Provider {
                    name: name.clone(),
                    provider_type,
                    base_url: base_url.filter(|s| !s.is_empty()),
                    api_key: api_key.filter(|s| !s.is_empty()),
                    api_key_env: api_key_env.filter(|s| !s.is_empty()),
                    env,
                    note: None,
                    official_url: None,
                    managed,
                    enabled,
                    active: active_provider_name == Some(name.as_str()),
                    icon,
                    icon_color,
                    raw_other,
                    usage_kinds: None,
                    usage_config: None,
                },
            );
        }
    }

    let mut rest = root;
    rest.remove("default_model");
    rest.remove("providers");
    rest.remove("models");
    // Baseline of top-level keys seen at import time (table order). Export
    // only drops baseline keys that later disappeared from raw_other, i.e.
    // sections the user removed in the UI — sections the CLI adds after
    // import are not in the baseline and survive the round-trip.
    let imported_section_keys: Vec<String> = rest.keys().cloned().collect();
    // Same baseline idea for the two tables that live outside raw_other: the
    // provider names and model aliases parsed above, in file order. Export
    // only drops entries that were in these sets (the user removed them in
    // the UI); entries the CLI adds after import are not in the sets and are
    // merged back from the file on save.
    let imported_provider_names: Vec<String> = providers.keys().cloned().collect();
    let imported_model_aliases: Vec<String> = models.keys().cloned().collect();
    let raw_other = toml_value_to_json(&TomlValue::Table(rest));

    Config {
        default_model,
        providers,
        models,
        raw_other,
        imported_section_keys,
        imported_provider_names,
        imported_model_aliases,
    }
}

/// opencode Console Go (the "Go 套餐" gateway) rejects requests that lack an
/// `x-opencode-session` header (400: required for routing and prompt-cache
/// affinity). When exporting a provider pointing at the Go endpoint, ensure
/// the header exists; an existing user-set value is kept as-is.
fn ensure_opencode_go_session_header(provider: &Provider, pt: &mut Table) {
    let is_go = provider
        .base_url
        .as_deref()
        .map(|u| u.trim_end_matches('/').starts_with("https://opencode.ai/zen/go"))
        .unwrap_or(false);
    if !is_go {
        return;
    }
    let mut headers = pt
        .get("custom_headers")
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    headers
        .entry("x-opencode-session".to_string())
        .or_insert_with(|| TomlValue::String("kimi-switch".to_string()));
    pt.insert("custom_headers".to_string(), TomlValue::Table(headers));
}

/// Export Kimi Switch's internal `Config` to a Kimi Code TOML config value.
///
/// If `existing` is provided, unknown top-level sections (e.g. `services`) are
/// preserved, as are provider and model entries the CLI added after our import
/// (see [`merge_cli_added_entries`]); otherwise a fresh TOML table is used.
pub fn config_to_kimi_code(config: &Config, existing: Option<&TomlValue>) -> TomlValue {
    let mut root = existing
        .and_then(|v| v.as_table().cloned())
        .unwrap_or_default();

    root.insert(
        "default_model".to_string(),
        config
            .default_model
            .clone()
            .map(TomlValue::String)
            .unwrap_or(TomlValue::String("".to_string())),
    );

    let mut providers_table = Table::new();
    for (name, provider) in &config.providers {
        // Write ALL providers to Kimi Code config. The active provider is
        // selected via `default_model`, so keeping the full list matches the
        // CLI's native multi-provider behavior and prevents data loss when
        // switching.
        let mut pt = Table::new();
        pt.insert("type".to_string(), TomlValue::String(provider.provider_type.as_str().to_string()));
        if let Some(base_url) = provider.base_url.clone().filter(|s| !s.is_empty()) {
            pt.insert("base_url".to_string(), TomlValue::String(base_url));
        }
        // `api_key_env` (kimi-code 2.0.0+) and `api_key` are mutually
        // exclusive upstream: emitting both makes the CLI reject the provider
        // block, so the env var name alone is written whenever the provider is
        // configured that way. A legacy row that still carries the key in
        // raw_other (imports before the field existed) is used as the source
        // too, so the setting survives the upgrade.
        let api_key_env = provider
            .api_key_env
            .clone()
            .or_else(|| {
                provider
                    .raw_other
                    .get("api_key_env")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .filter(|s| !s.is_empty());
        // Managed (OAuth) providers persist an empty api_key line so the block
        // matches the official CLI's provisioned shape (apiKey: ''). A
        // user-set api_key on a managed provider (api_key outranks OAuth in
        // the CLI's credential priority) must survive the round-trip.
        if let Some(env_key) = api_key_env {
            pt.insert("api_key_env".to_string(), TomlValue::String(env_key));
        } else if provider.managed
            && provider.api_key.as_deref().map_or(true, |s| s.is_empty())
        {
            pt.insert("api_key".to_string(), TomlValue::String("".to_string()));
        } else if let Some(api_key) = provider.api_key.clone().filter(|s| !s.is_empty()) {
            pt.insert("api_key".to_string(), TomlValue::String(api_key));
        }
        pt.insert("enabled".to_string(), TomlValue::Boolean(provider.enabled));
        if let Some(icon) = provider.icon.clone().filter(|s| !s.is_empty()) {
            pt.insert("icon".to_string(), TomlValue::String(icon));
        }
        if let Some(icon_color) = provider.icon_color.clone().filter(|s| !s.is_empty()) {
            pt.insert("icon_color".to_string(), TomlValue::String(icon_color));
        }
        if !provider.env.is_empty() {
            let mut env_table = Table::new();
            for (k, v) in &provider.env {
                env_table.insert(k.clone(), TomlValue::String(v.clone()));
            }
            pt.insert("env".to_string(), TomlValue::Table(env_table));
        }
        if provider.managed {
            // Preserve existing oauth config if present, otherwise create a default entry.
            let oauth = provider
                .raw_other
                .get("oauth")
                .and_then(json_to_toml)
                .unwrap_or_else(|| {
                    let mut t = Table::new();
                    t.insert("storage".to_string(), TomlValue::String("file".to_string()));
                    t.insert("key".to_string(), TomlValue::String(format!("oauth/{}", name.replace(':', "-"))));
                    TomlValue::Table(t)
                });
            pt.insert("oauth".to_string(), oauth);
        }
        // Merge remaining raw fields (oauth, env and api_key_env are handled
        // explicitly above). `default_model` is a first-class Kimi Code
        // provider field (catalog onboarding writes "<provider>/<model>"
        // there), so it lives in raw_other and is written back verbatim.
        if let TomlValue::Table(mut extra) = json_to_toml(&provider.raw_other).unwrap_or(TomlValue::Table(Table::new())) {
            extra.remove("oauth");
            extra.remove("env");
            extra.remove("api_key_env");
            for (k, v) in extra {
                pt.insert(k, v);
            }
        }
        ensure_opencode_go_session_header(provider, &mut pt);
        providers_table.insert(name.clone(), TomlValue::Table(pt));
    }
    // Union with the on-disk table so provider blocks the CLI added after our
    // import (catalog onboarding, `/provider` command) are not wiped by the
    // full-table write below.
    merge_cli_added_entries(
        &mut providers_table,
        existing,
        "providers",
        &config.imported_provider_names,
    );
    root.insert("providers".to_string(), TomlValue::Table(providers_table));

    // Write all models — each provider's models are kept so the CLI's
    // /provider command can list and switch between them.
    let mut models_table = Table::new();
    for (alias, model) in &config.models {
        let mut mt = Table::new();
        // Legacy `provider`/`model` are written only when non-empty, so a
        // v2-identity model does not gain empty legacy keys (see the brief on
        // "新版身份不写空 provider/model").
        if !model.provider.is_empty() {
            mt.insert("provider".to_string(), TomlValue::String(model.provider.clone()));
        }
        if !model.model.is_empty() {
            mt.insert("model".to_string(), TomlValue::String(model.model.clone()));
        }
        // kimi-code 2.8 v2 identity keys. An explicit Some (including the
        // empty string) is written back so a cleared v2 identity does not
        // round-trip into the legacy `provider`/`model` keys; only None
        // (absent v2 identity) means the legacy fields own the model.
        if let Some(provider_id) = model.provider_id.clone() {
            mt.insert("provider_id".to_string(), TomlValue::String(provider_id));
        }
        if let Some(name) = model.name.clone() {
            mt.insert("name".to_string(), TomlValue::String(name));
        }
        if !model.aliases.is_empty() {
            mt.insert(
                "aliases".to_string(),
                TomlValue::Array(
                    model
                        .aliases
                        .iter()
                        .map(|a| TomlValue::String(a.clone()))
                        .collect(),
                ),
            );
        }
        mt.insert(
            "max_context_size".to_string(),
            TomlValue::Integer(model.max_context_size as i64),
        );
        if let Some(display_name) = model.display_name.clone().filter(|s| !s.is_empty()) {
            mt.insert("display_name".to_string(), TomlValue::String(display_name));
        }
        let capabilities = model.capabilities.clone();
        if !capabilities.is_empty() {
            mt.insert(
                "capabilities".to_string(),
                TomlValue::Array(capabilities.into_iter().map(TomlValue::String).collect()),
            );
        }
        if let TomlValue::Table(mut extra) = json_to_toml(&model.raw_other).unwrap_or(TomlValue::Table(Table::new())) {
            extra.remove("provider");
            extra.remove("model");
            extra.remove("provider_id");
            extra.remove("name");
            extra.remove("aliases");
            extra.remove("max_context_size");
            extra.remove("display_name");
            extra.remove("capabilities");
            for (k, v) in extra {
                mt.insert(k, v);
            }
        }
        models_table.insert(alias.clone(), TomlValue::Table(mt));
    }
    // Same union for the models table: `[models."alias"]` entries the CLI
    // added after our import (model catalog refresh) must survive the save.
    merge_cli_added_entries(
        &mut models_table,
        existing,
        "models",
        &config.imported_model_aliases,
    );
    root.insert("models".to_string(), TomlValue::Table(models_table));

    // Sync UI-managed top-level sections (thinking, experimental,
    // secondary_model, ...) from config.raw_other back into the root.
    // At import time every top-level key except default_model/providers/
    // models was collected into raw_other, and their keys recorded in
    // `imported_section_keys` (the import-time baseline). Keys present in
    // raw_other are written back (persisting UI edits); keys that were in
    // the baseline but are absent from raw_other were removed by the user
    // and are dropped from `existing`. Top-level keys NOT in the baseline
    // were added by the CLI after import and are preserved untouched. An
    // empty baseline (Config not built via import) deletes nothing.
    let mut managed_keys = std::collections::HashSet::new();
    if let TomlValue::Table(extra) =
        json_to_toml(&config.raw_other).unwrap_or(TomlValue::Table(Table::new()))
    {
        for (k, v) in extra {
            if k == "default_model" || k == "providers" || k == "models" {
                continue;
            }
            managed_keys.insert(k.clone());
            root.insert(k, v);
        }
    }
    let stale_keys: Vec<String> = root
        .keys()
        .filter(|k| {
            *k != "default_model"
                && *k != "providers"
                && *k != "models"
                && !managed_keys.contains(*k)
                && config.imported_section_keys.iter().any(|b| b == *k)
        })
        .cloned()
        .collect();
    for k in stale_keys {
        root.remove(&k);
    }

    TomlValue::Table(root)
}

/// Union a UI-built table (`[providers]` / `[models]`) with the same table on
/// disk, so entries the CLI wrote after our import are not lost to the
/// full-table write.
///
/// Per disk entry: a key the UI table defines is left alone (the UI version
/// wins), a key absent from the UI table but present in `baseline` (the
/// import-time key set) was removed by the user and is dropped, and a key
/// absent from both was added by the CLI and is copied over verbatim. An
/// empty baseline (`Config` not built via import) keeps every disk-only
/// entry — same rule as the top-level stale-key cleanup above.
fn merge_cli_added_entries(
    ui_table: &mut Table,
    existing: Option<&TomlValue>,
    section: &str,
    baseline: &[String],
) {
    let disk_entries = match existing.and_then(|v| v.get(section)).and_then(|v| v.as_table()) {
        Some(t) => t,
        None => return,
    };
    for (key, value) in disk_entries {
        if ui_table.contains_key(key) {
            continue;
        }
        if baseline.iter().any(|b| b == key) {
            continue;
        }
        ui_table.insert(key.clone(), value.clone());
    }
}

fn toml_value_to_json(value: &TomlValue) -> Value {
    match value {
        TomlValue::String(s) => Value::String(s.clone()),
        TomlValue::Integer(n) => Value::Number((*n).into()),
        TomlValue::Float(n) => Value::Number(serde_json::Number::from_f64(*n).unwrap_or(Value::Null.as_u64().unwrap_or(0).into())),
        TomlValue::Boolean(b) => Value::Bool(*b),
        TomlValue::Array(arr) => Value::Array(arr.iter().map(toml_value_to_json).collect()),
        TomlValue::Table(t) => {
            let mut map = serde_json::Map::new();
            for (k, v) in t {
                map.insert(k.clone(), toml_value_to_json(v));
            }
            Value::Object(map)
        }
        TomlValue::Datetime(dt) => Value::String(dt.to_string()),
    }
}

fn json_to_toml(value: &Value) -> Option<TomlValue> {
    match value {
        Value::Null => None,
        Value::Bool(b) => Some(TomlValue::Boolean(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(TomlValue::Integer(i))
            } else if let Some(f) = n.as_f64() {
                Some(TomlValue::Float(f))
            } else {
                None
            }
        }
        Value::String(s) => Some(TomlValue::String(s.clone())),
        Value::Array(arr) => Some(TomlValue::Array(
            arr.iter().filter_map(json_to_toml).collect(),
        )),
        Value::Object(obj) => {
            let mut t = Table::new();
            for (k, v) in obj {
                if let Some(tv) = json_to_toml(v) {
                    t.insert(k.clone(), tv);
                }
            }
            Some(TomlValue::Table(t))
        }
    }
}

/// Convenience entry point used by commands: load and convert.
pub fn load_kimi_code_config_as_config() -> KimiResult<Config> {
    let value = load_kimi_code_config()?;
    Ok(kimi_code_to_config(&value))
}

/// Convenience entry point used by commands: convert and save.
pub fn save_config_as_kimi_code(config: &Config) -> KimiResult<()> {
    let existing = load_kimi_code_config().ok();
    let value = config_to_kimi_code(config, existing.as_ref());
    save_kimi_code_config(&value)
}

/// Open the Kimi Code config directory in the system file manager.
pub fn open_kimi_code_config_dir() -> KimiResult<()> {
    let path = kimi_code_config_dir();
    std::fs::create_dir_all(&path)
        .with_context(|| format!("failed to create directory {}", path.display()))?;
    Ok(())
}

impl Agent {
    pub fn config_dir(&self) -> PathBuf {
        match self {
            Agent::KimiCode => kimi_code_config_dir(),
            Agent::Pi => crate::pi_io::pi_agent_dir(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kimi_code_v2_model_identity_and_overrides_roundtrip() {
        let input: TomlValue = r#"
default_model = "direct"
[providers.aws]
type = "bedrock"
[models.direct]
provider_id = "aws"
name = "anthropic.claude-sonnet"
aliases = ["fast"]
max_context_size = 200000
[models.direct.overrides]
max_context_size = 100000
display_name = "Effective name"
"#
        .parse()
        .unwrap();

        let config = kimi_code_to_config(&input);
        let model = config.models.get("direct").unwrap();
        assert_eq!(model.provider_id.as_deref(), Some("aws"));
        assert_eq!(model.name.as_deref(), Some("anthropic.claude-sonnet"));
        assert_eq!(model.aliases, vec!["fast"]);
        assert_eq!(model.provider, "");
        assert_eq!(model.model, "");
        assert_eq!(config.providers.get("aws").unwrap().active, true);

        let output = config_to_kimi_code(&config, Some(&input));
        let saved = output.get("models").and_then(|v| v.get("direct")).unwrap();
        assert_eq!(saved.get("provider_id").and_then(|v| v.as_str()), Some("aws"));
        assert_eq!(
            saved.get("name").and_then(|v| v.as_str()),
            Some("anthropic.claude-sonnet")
        );
        assert!(saved.get("provider").is_none());
        assert!(saved.get("model").is_none());
        assert_eq!(
            saved.get("overrides"),
            input
                .get("models")
                .and_then(|v| v.get("direct"))
                .and_then(|v| v.get("overrides"))
        );
    }

    #[test]
    fn kimi_code_v2_empty_identity_roundtrip() {
        // A v2 model whose `provider_id`/`name` were cleared in the UI to an
        // empty STRING (not removed) must round-trip as the empty string and
        // must NOT fall back to writing legacy `provider`/`model` keys. Only a
        // missing key (None) means the legacy fields own the identity.
        let input: TomlValue = r#"
default_model = "aws/sonnet"
[models."aws/sonnet"]
provider_id = ""
name = ""
max_context_size = 200000
"#
        .parse()
        .unwrap();

        let config = kimi_code_to_config(&input);
        let model = config.models.get("aws/sonnet").unwrap();
        // The empty-but-present v2 keys are preserved as Some("").
        assert_eq!(model.provider_id.as_deref(), Some(""));
        assert_eq!(model.name.as_deref(), Some(""));
        // And the legacy fields were NOT implicitly populated from them —
        // exporting as a full round-trip must not invent legacy keys.
        assert_eq!(model.provider, "");
        assert_eq!(model.model, "");

        let output = config_to_kimi_code(&config, Some(&input));
        let saved = output.get("models").and_then(|v| v.get("aws/sonnet")).unwrap();
        assert_eq!(saved.get("provider_id").and_then(|v| v.as_str()), Some(""));
        assert_eq!(saved.get("name").and_then(|v| v.as_str()), Some(""));
        assert!(saved.get("provider").is_none(), "legacy provider must not be written for an empty v2 key");
        assert!(saved.get("model").is_none(), "legacy model must not be written for an empty v2 key");

        // A config whose v2 keys are None (absent) still writes the legacy
        // fields as before — legacy identity is untouched by this fix.
        let mut legacy_provider = IndexMap::new();
        legacy_provider.insert(
            "p".to_string(),
            Provider {
                name: "p".to_string(),
                provider_type: ProviderType::Openai,
                base_url: Some("https://a.example.com".to_string()),
                api_key: Some("sk-a".to_string()),
                api_key_env: None,
                env: IndexMap::new(),
                note: None,
                official_url: None,
                managed: false,
                enabled: true,
                active: true,
                icon: None,
                icon_color: None,
                raw_other: Value::Null,
                usage_kinds: None,
                usage_config: None,
            },
        );
        let mut legacy_models = IndexMap::new();
        legacy_models.insert(
            "p/m".to_string(),
            Model {
                alias: "p/m".to_string(),
                provider: "p".to_string(),
                model: "m".to_string(),
                provider_id: None,
                name: None,
                aliases: vec![],
                max_context_size: 128_000,
                display_name: None,
                supports_1m: false,
                capabilities: vec![],
                raw_other: Value::Null,
            },
        );
        let legacy_config = Config {
            default_model: None,
            providers: legacy_provider,
            models: legacy_models,
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };
        let exported = config_to_kimi_code(&legacy_config, None);
        let model_entry = exported
            .as_table().unwrap()
            .get("models").unwrap()
            .as_table().unwrap()
            .get("p/m").unwrap()
            .as_table().unwrap();
        assert_eq!(model_entry.get("provider").and_then(|v| v.as_str()), Some("p"));
        assert_eq!(model_entry.get("model").and_then(|v| v.as_str()), Some("m"));
        assert!(model_entry.get("provider_id").is_none());
        assert!(model_entry.get("name").is_none());
    }

    #[test]
    fn kimi_code_bedrock_provider_type_roundtrip() {
        // `bedrock` is a first-class Kimi Code `type` the CLI accepts; it must
        // map to a concrete ProviderType (not Unknown) and survive an
        // import → export round-trip verbatim, with no default base URL.
        let toml_str = r#"
default_model = "direct"
[providers.aws]
type = "bedrock"
[models.direct]
provider_id = "aws"
name = "anthropic.claude-sonnet"
max_context_size = 200000
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let config = kimi_code_to_config(&value);

        assert_eq!(
            config.providers.get("aws").unwrap().provider_type,
            ProviderType::Bedrock
        );
        assert_eq!(
            config.providers.get("aws").unwrap().provider_type.as_str(),
            "bedrock"
        );
        assert_eq!(
            ProviderType::from_kimi_type("bedrock"),
            ProviderType::Bedrock
        );
        assert_eq!(
            ProviderType::Bedrock.default_base_url(),
            None,
            "Bedrock must not fall into the OpenAI default base URL"
        );

        let exported = config_to_kimi_code(&config, Some(&value));
        let pt = exported
            .as_table().unwrap()
            .get("providers").unwrap()
            .as_table().unwrap()
            .get("aws").unwrap()
            .as_table().unwrap();
        assert_eq!(pt.get("type").and_then(|v| v.as_str()), Some("bedrock"));
    }

    #[test]
    fn kimi_code_import_extracts_providers_and_models() {
        let toml_str = r#"
default_model = "kimi-code/kimi-for-coding"
default_thinking = true

[providers."managed:kimi-code"]
type = "kimi"
api_key = ""
base_url = "https://api.kimi.com/coding/v1"

[providers."managed:kimi-code".oauth]
storage = "file"
key = "oauth/kimi-code"

[models."kimi-code/kimi-for-coding"]
provider = "managed:kimi-code"
model = "kimi-for-coding"
max_context_size = 262144
capabilities = ["thinking", "always_thinking", "image_in", "video_in", "tool_use"]
display_name = "K2.7 Code"

[services.moonshot_search]
base_url = "https://api.kimi.com/coding/v1/search"
api_key = ""
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let config = kimi_code_to_config(&value);

        assert_eq!(config.default_model.as_deref(), Some("kimi-code/kimi-for-coding"));
        assert_eq!(config.providers.len(), 1);
        assert_eq!(config.models.len(), 1);

        let provider = config.providers.get("managed:kimi-code").unwrap();
        assert_eq!(provider.provider_type, ProviderType::Kimi);
        assert!(provider.managed);
        assert_eq!(provider.base_url.as_deref(), Some("https://api.kimi.com/coding/v1"));

        let model = config.models.get("kimi-code/kimi-for-coding").unwrap();
        assert_eq!(model.provider, "managed:kimi-code");
        assert_eq!(model.model, "kimi-for-coding");
        assert_eq!(model.max_context_size, 262144);
        assert!(model.capabilities.contains(&"thinking".to_string()));
        // supports_1m reflects context size only, not thinking capability.
        assert!(!model.supports_1m);

        // Unknown top-level sections are preserved.
        let services = config.raw_other.get("services");
        assert!(services.is_some());
    }

    #[test]
    fn kimi_code_export_roundtrip_preserves_model() {
        let mut providers = IndexMap::new();
        providers.insert(
            "glmzhongzhuan".to_string(),
            Provider {
                name: "glmzhongzhuan".to_string(),
                provider_type: ProviderType::Anthropic,
                base_url: Some("https://fast.cdks.work".to_string()),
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
                raw_other: Value::Null,
                usage_kinds: None,
                usage_config: None,
            },
        );
        let mut models = IndexMap::new();
        models.insert(
            "glm-5.2".to_string(),
            Model {
                alias: "glm-5.2".to_string(),
                provider: "glmzhongzhuan".to_string(),
                model: "glm-5.2".to_string(),
                provider_id: None,
                name: None,
                aliases: vec![],
                max_context_size: 900_000,
                display_name: None,
                supports_1m: true,
                capabilities: vec!["thinking".to_string()],
                raw_other: Value::Null,
            },
        );
        let config = Config {
            default_model: Some("glm-5.2".to_string()),
            providers,
            models,
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };

        let exported = config_to_kimi_code(&config, None);
        let root = exported.as_table().unwrap();
        assert_eq!(
            root.get("default_model").and_then(|v| v.as_str()),
            Some("glm-5.2")
        );

        let providers_table = root.get("providers").unwrap().as_table().unwrap();
        let provider = providers_table.get("glmzhongzhuan").unwrap().as_table().unwrap();
        assert_eq!(provider.get("type").and_then(|v| v.as_str()), Some("anthropic"));
        assert_eq!(provider.get("api_key").and_then(|v| v.as_str()), Some("sk-test"));

        let models_table = root.get("models").unwrap().as_table().unwrap();
        let model = models_table.get("glm-5.2").unwrap().as_table().unwrap();
        assert_eq!(model.get("model").and_then(|v| v.as_str()), Some("glm-5.2"));
        let caps = model.get("capabilities").unwrap().as_array().unwrap();
        assert!(caps.iter().any(|v| v.as_str() == Some("thinking")));
    }

    #[test]
    fn kimi_code_export_writes_and_drops_max_output_size() {
        // max_output_size is not a first-class Model field: it round-trips
        // through raw_other and must land in config.toml verbatim, and must be
        // removable (unset = upstream default) without disturbing its siblings.
        let mut providers = IndexMap::new();
        providers.insert(
            "p".to_string(),
            Provider {
                name: "p".to_string(),
                provider_type: ProviderType::Openai,
                base_url: Some("https://a.example.com".to_string()),
                api_key: Some("sk-a".to_string()),
                api_key_env: None,
                env: IndexMap::new(),
                note: None,
                official_url: None,
                managed: false,
                enabled: true,
                active: true,
                icon: None,
                icon_color: None,
                raw_other: Value::Null,
                usage_kinds: None,
                usage_config: None,
            },
        );
        let make_model = |raw_other: Value| Model {
            alias: "p/m".to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            provider_id: None,
            name: None,
            aliases: vec![],
            max_context_size: 128_000,
            display_name: None,
            supports_1m: false,
            capabilities: vec![],
            raw_other,
        };

        let mut models = IndexMap::new();
        models.insert(
            "p/m".to_string(),
            make_model(serde_json::json!({
                "max_output_size": 32768,
                "support_efforts": ["low", "high"],
            })),
        );
        let config = Config {
            default_model: None,
            providers,
            models,
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };

        let exported = config_to_kimi_code(&config, None);
        let root = exported.as_table().unwrap();
        let model = root
            .get("models")
            .unwrap()
            .as_table()
            .unwrap()
            .get("p/m")
            .unwrap()
            .as_table()
            .unwrap();
        assert_eq!(model.get("max_output_size").and_then(|v| v.as_integer()), Some(32768));
        assert!(model.get("support_efforts").is_some());

        // Re-import through real TOML text (the same serialize → parse path
        // save_kimi_code_config / load_kimi_code_config use): the key must
        // come back in the model's raw_other as an integer.
        let toml_text = toml::to_string_pretty(&exported).unwrap();
        assert!(toml_text.contains("max_output_size = 32768"), "toml: {toml_text}");
        let reparsed: TomlValue = toml_text.parse().unwrap();
        let parsed = kimi_code_to_config(&reparsed);
        let loaded = parsed.models.get("p/m").unwrap();
        assert_eq!(
            loaded.raw_other.get("max_output_size").and_then(|v| v.as_i64()),
            Some(32768)
        );

        // Clearing the override drops the key entirely.
        let mut models = IndexMap::new();
        models.insert(
            "p/m".to_string(),
            make_model(serde_json::json!({ "support_efforts": ["low", "high"] })),
        );
        let config = Config {
            default_model: None,
            providers: IndexMap::new(),
            models,
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };
        let exported = config_to_kimi_code(&config, None);
        let root = exported.as_table().unwrap();
        let model = root
            .get("models")
            .unwrap()
            .as_table()
            .unwrap()
            .get("p/m")
            .unwrap()
            .as_table()
            .unwrap();
        assert!(model.get("max_output_size").is_none());
    }

    #[test]
    fn kimi_code_export_adds_opencode_go_session_header() {
        let make_provider = |base_url: &str, raw_other: Value| Provider {
            name: "p".to_string(),
            provider_type: ProviderType::Openai,
            base_url: Some(base_url.to_string()),
            api_key: Some("sk-test".to_string()),
            api_key_env: None,
            env: IndexMap::new(),
            note: None,
            official_url: None,
            managed: false,
            enabled: true,
            active: false,
            icon: None,
            icon_color: None,
            raw_other,
            usage_kinds: None,
            usage_config: None,
        };
        let export = |p: Provider| {
            let mut providers = IndexMap::new();
            providers.insert("p".to_string(), p);
            let config = Config {
                default_model: None,
                providers,
                models: IndexMap::new(),
                raw_other: Value::Null,
                imported_section_keys: Vec::new(),
                imported_provider_names: Vec::new(),
                imported_model_aliases: Vec::new(),
            };
            let exported = config_to_kimi_code(&config, None);
            let root = exported.as_table().unwrap().clone();
            root.get("providers")
                .and_then(|v| v.as_table())
                .and_then(|t| t.get("p"))
                .and_then(|v| v.as_table().cloned())
                .unwrap()
        };

        // Go endpoint without headers → header injected.
        let p = export(make_provider("https://opencode.ai/zen/go/v1", Value::Null));
        let headers = p.get("custom_headers").unwrap().as_table().unwrap();
        assert_eq!(
            headers.get("x-opencode-session").and_then(|v| v.as_str()),
            Some("kimi-switch")
        );

        // Existing user-set value is preserved, not overwritten.
        let raw = serde_json::json!({
            "custom_headers": { "x-opencode-session": "my-session" }
        });
        let p = export(make_provider("https://opencode.ai/zen/go/v1", raw));
        let headers = p.get("custom_headers").unwrap().as_table().unwrap();
        assert_eq!(
            headers.get("x-opencode-session").and_then(|v| v.as_str()),
            Some("my-session")
        );

        // PAYG zen endpoint and unrelated providers are left alone.
        let p = export(make_provider("https://opencode.ai/zen/v1", Value::Null));
        assert!(p.get("custom_headers").is_none());
        let p = export(make_provider("https://api.deepseek.com/v1", Value::Null));
        assert!(p.get("custom_headers").is_none());
    }

    #[test]
    fn kimi_code_export_syncs_raw_other_top_level_sections() {
        // Regression: UI-managed top-level sections ([thinking],
        // [experimental], [secondary_model], ...) collected into raw_other at
        // import time must be written back on export; sections removed from
        // raw_other must be dropped from the output.
        let toml_str = r#"
default_model = "glm-5.2"
default_thinking = true

[providers."glmzhongzhuan"]
type = "anthropic"
api_key = "sk-test"

[models."glm-5.2"]
provider = "glmzhongzhuan"
model = "glm-5.2"
max_context_size = 900000

[thinking]
enabled = true

[experimental]
secondary-model = true

[secondary_model]
model = "glm-5.2"
default_effort = "low"
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let mut config = kimi_code_to_config(&value);

        // raw_other collected the unknown top-level sections
        let raw = config.raw_other.as_object().unwrap();
        assert!(raw.contains_key("thinking"));
        assert!(raw.contains_key("experimental"));
        assert!(raw.contains_key("secondary_model"));

        // UI edit: flip the experimental flag off and drop secondary_model
        let mut raw = config.raw_other.as_object().unwrap().clone();
        raw.insert(
            "experimental".to_string(),
            serde_json::json!({"secondary-model": false}),
        );
        raw.remove("secondary_model");
        config.raw_other = serde_json::Value::Object(raw);

        let exported = config_to_kimi_code(&config, Some(&value));
        let root = exported.as_table().unwrap();

        // Updated section is written back
        let exp = root.get("experimental").unwrap().as_table().unwrap();
        assert_eq!(
            exp.get("secondary-model").and_then(|v| v.as_bool()),
            Some(false)
        );
        // Removed section is dropped
        assert!(root.get("secondary_model").is_none());
        // Untouched sections are preserved
        let thinking = root.get("thinking").unwrap().as_table().unwrap();
        assert_eq!(
            thinking.get("enabled").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            root.get("default_thinking").and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn kimi_code_export_does_not_inject_thinking_from_supports_1m() {
        let mut providers = IndexMap::new();
        providers.insert(
            "test-provider".to_string(),
            Provider {
                name: "test-provider".to_string(),
                provider_type: ProviderType::Anthropic,
                base_url: Some("https://example.com".to_string()),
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
                raw_other: Value::Null,
                usage_kinds: None,
                usage_config: None,
            },
        );
        let mut models = IndexMap::new();
        models.insert(
            "big-model".to_string(),
            Model {
                alias: "big-model".to_string(),
                provider: "test-provider".to_string(),
                model: "big-model".to_string(),
                provider_id: None,
                name: None,
                aliases: vec![],
                max_context_size: 2_000_000,
                display_name: None,
                supports_1m: true,
                capabilities: vec![],
                raw_other: Value::Null,
            },
        );
        let config = Config {
            default_model: Some("big-model".to_string()),
            providers,
            models,
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };

        let exported = config_to_kimi_code(&config, None);
        let root = exported.as_table().unwrap();
        let models_table = root.get("models").unwrap().as_table().unwrap();
        let model = models_table.get("big-model").unwrap().as_table().unwrap();
        // supports_1m=true but capabilities empty → must NOT inject "thinking".
        let caps = model.get("capabilities");
        match caps {
            None => {}
            Some(v) => {
                let arr = v.as_array().unwrap();
                assert!(
                    !arr.iter().any(|c| c.as_str() == Some("thinking")),
                    "thinking should not be injected from supports_1m"
                );
            }
        }
    }

    #[test]
    fn kimi_code_oauth_key_roundtrip() {
        // Regression: importing then exporting managed:kimi-code must preserve
        // the exact oauth key "oauth/kimi-code". Previously the oauth block
        // was dropped on import and regenerated on export as
        // "oauth/managed-kimi-code", breaking the official subscription.
        let toml_str = r#"
default_model = "kimi-code/k3"

[providers."managed:kimi-code"]
type = "kimi"
api_key = ""
base_url = "https://api.kimi.com/coding/v1"

[providers."managed:kimi-code".oauth]
storage = "file"
key = "oauth/kimi-code"

[models."kimi-code/k3"]
provider = "managed:kimi-code"
model = "k3"
max_context_size = 1048576
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let config = kimi_code_to_config(&value);

        // Export back to TOML.
        let exported = config_to_kimi_code(&config, None);
        let root = exported.as_table().unwrap();
        let providers = root.get("providers").unwrap().as_table().unwrap();
        let managed = providers.get("managed:kimi-code").unwrap().as_table().unwrap();
        let oauth = managed.get("oauth").unwrap().as_table().unwrap();
        assert_eq!(
            oauth.get("key").and_then(|v| v.as_str()),
            Some("oauth/kimi-code"),
            "oauth key must round-trip verbatim, not be regenerated"
        );
        assert_eq!(
            oauth.get("storage").and_then(|v| v.as_str()),
            Some("file")
        );
    }

    #[test]
    fn kimi_code_export_writes_all_providers() {
        // Regression: inactive providers must still be written to config.toml
        // so that switching does not wipe the provider list.
        let mut providers = IndexMap::new();
        providers.insert(
            "active-one".to_string(),
            Provider {
                name: "active-one".to_string(),
                provider_type: ProviderType::Anthropic,
                base_url: Some("https://a.example.com".to_string()),
                api_key: Some("sk-a".to_string()),
                api_key_env: None,
                env: IndexMap::new(),
                note: None,
                official_url: None,
                managed: false,
                enabled: true,
                active: true,
                icon: None,
                icon_color: None,
                raw_other: Value::Null,
                usage_kinds: None,
                usage_config: None,
            },
        );
        providers.insert(
            "inactive-one".to_string(),
            Provider {
                name: "inactive-one".to_string(),
                provider_type: ProviderType::Openai,
                base_url: Some("https://b.example.com".to_string()),
                api_key: Some("sk-b".to_string()),
                api_key_env: None,
                env: IndexMap::new(),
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
            },
        );
        let config = Config {
            default_model: None,
            providers,
            models: IndexMap::new(),
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };

        let exported = config_to_kimi_code(&config, None);
        let root = exported.as_table().unwrap();
        let providers_table = root.get("providers").unwrap().as_table().unwrap();
        assert_eq!(providers_table.len(), 2, "both providers must be written");
        assert!(providers_table.contains_key("active-one"));
        assert!(providers_table.contains_key("inactive-one"));
    }

    #[test]
    fn kimi_code_provider_default_model_roundtrip() {
        // `default_model` on a provider block is a first-class Kimi Code field
        // (catalog onboarding writes "<provider>/<model>" there), not a
        // Kimi-Switch-private key: it must land in raw_other on import and be
        // written back verbatim on export.
        let toml_str = r#"
default_model = "p/m1"

[providers.p]
type = "openai"
api_key = "sk-x"
default_model = "p/m2"

[models."p/m1"]
provider = "p"
model = "m1"
max_context_size = 128000

[models."p/m2"]
provider = "p"
model = "m2"
max_context_size = 128000
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let config = kimi_code_to_config(&value);

        let provider = config.providers.get("p").unwrap();
        assert_eq!(
            provider.raw_other.get("default_model").and_then(|v| v.as_str()),
            Some("p/m2"),
            "provider default_model must be readable from raw_other after import"
        );

        let exported = config_to_kimi_code(&config, Some(&value));
        let pt = exported
            .as_table().unwrap()
            .get("providers").unwrap()
            .as_table().unwrap()
            .get("p").unwrap()
            .as_table()
            .unwrap();
        assert_eq!(
            pt.get("default_model").and_then(|v| v.as_str()),
            Some("p/m2"),
            "provider default_model must be written back to config.toml"
        );

        // The value also survives a real serialize → parse round-trip (the
        // path save_kimi_code_config / load_kimi_code_config use).
        let text = toml::to_string_pretty(&exported).unwrap();
        let reparsed: TomlValue = text.parse().unwrap();
        let reloaded = kimi_code_to_config(&reparsed);
        assert_eq!(
            reloaded
                .providers
                .get("p").unwrap()
                .raw_other.get("default_model").and_then(|v| v.as_str()),
            Some("p/m2")
        );

        // A value set in the UI (App.tsx writes raw_other.default_model)
        // reaches the file the same way.
        let mut ui_config = kimi_code_to_config(&value);
        ui_config
            .providers
            .get_mut("p")
            .unwrap()
            .raw_other["default_model"] = serde_json::json!("p/m1");
        let exported = config_to_kimi_code(&ui_config, None);
        let pt = exported
            .as_table().unwrap()
            .get("providers").unwrap()
            .as_table().unwrap()
            .get("p").unwrap()
            .as_table()
            .unwrap();
        assert_eq!(pt.get("default_model").and_then(|v| v.as_str()), Some("p/m1"));
    }

    #[test]
    fn kimi_code_export_managed_api_key_roundtrip() {
        // Regression: a managed (OAuth) provider keeps the official provisioned
        // shape (empty api_key line) when it has no key, but a user-set api_key
        // on a managed provider (api_key outranks OAuth in the CLI's credential
        // priority) must survive the round-trip.
        let managed_provider = |api_key: Option<&str>| Provider {
            name: "managed:kimi-code".to_string(),
            provider_type: ProviderType::Kimi,
            base_url: Some("https://api.kimi.com/coding/v1".to_string()),
            api_key: api_key.map(String::from),
            api_key_env: None,
            env: IndexMap::new(),
            note: None,
            official_url: None,
            managed: true,
            enabled: true,
            active: true,
            icon: None,
            icon_color: None,
            raw_other: serde_json::json!({
                "oauth": {"storage": "file", "key": "oauth/kimi-code"}
            }),
            usage_kinds: None,
            usage_config: None,
        };

        // No api_key → the empty provisioned line is written.
        let config = Config {
            default_model: None,
            providers: IndexMap::from([(
                "managed:kimi-code".to_string(),
                managed_provider(None),
            )]),
            models: IndexMap::new(),
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };
        let exported = config_to_kimi_code(&config, None);
        let provider = exported
            .as_table().unwrap()
            .get("providers").unwrap()
            .as_table().unwrap()
            .get("managed:kimi-code").unwrap()
            .as_table().unwrap();
        assert_eq!(provider.get("api_key").and_then(|v| v.as_str()), Some(""));

        // User-set api_key on a managed provider survives.
        let config = Config {
            default_model: None,
            providers: IndexMap::from([(
                "managed:kimi-code".to_string(),
                managed_provider(Some("sk-user-key")),
            )]),
            models: IndexMap::new(),
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };
        let exported = config_to_kimi_code(&config, None);
        let provider = exported
            .as_table().unwrap()
            .get("providers").unwrap()
            .as_table().unwrap()
            .get("managed:kimi-code").unwrap()
            .as_table().unwrap();
        assert_eq!(
            provider.get("api_key").and_then(|v| v.as_str()),
            Some("sk-user-key")
        );
    }

    #[test]
    fn kimi_code_unknown_provider_type_roundtrip() {
        // A provider `type` string the CLI knows but Kimi Switch does not
        // must survive import → export verbatim, not be rewritten to "kimi".
        let toml_str = r#"
default_model = "p1/custom-model"

[providers.p1]
type = "custom-xyz"
api_key = "sk-x"

[models."p1/custom-model"]
provider = "p1"
model = "custom-model"
max_context_size = 128000
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let config = kimi_code_to_config(&value);

        let provider = config.providers.get("p1").unwrap();
        assert_eq!(
            provider.provider_type,
            ProviderType::Unknown("custom-xyz".to_string())
        );

        let exported = config_to_kimi_code(&config, Some(&value));
        let provider = exported
            .as_table().unwrap()
            .get("providers").unwrap()
            .as_table().unwrap()
            .get("p1").unwrap()
            .as_table().unwrap();
        assert_eq!(
            provider.get("type").and_then(|v| v.as_str()),
            Some("custom-xyz"),
            "unknown provider type must round-trip verbatim"
        );
    }

    #[test]
    fn kimi_code_export_preserves_sections_added_after_import() {
        // Top-level sections the CLI added AFTER we imported (not in the
        // import-time baseline) must survive export instead of being wiped
        // by the stale-key cleanup.
        let imported_str = r#"
default_model = "glm-5.2"

[providers."glmzhongzhuan"]
type = "anthropic"
api_key = "sk-test"

[models."glm-5.2"]
provider = "glmzhongzhuan"
model = "glm-5.2"
max_context_size = 900000

[thinking]
enabled = true
"#;
        let imported: TomlValue = imported_str.parse().unwrap();
        let config = kimi_code_to_config(&imported);

        // The on-disk file now contains an extra [swarm] section the CLI
        // wrote after our import.
        let existing: TomlValue = format!("{}\n[swarm]\ntimeout_ms = 123\n", imported_str.trim_end())
            .parse()
            .unwrap();

        let exported = config_to_kimi_code(&config, Some(&existing));
        let root = exported.as_table().unwrap();
        let swarm = root.get("swarm").unwrap().as_table().unwrap();
        assert_eq!(
            swarm.get("timeout_ms").and_then(|v| v.as_integer()),
            Some(123),
            "CLI-added [swarm] section must be preserved"
        );
        // Baseline sections are still synced as before.
        let thinking = root.get("thinking").unwrap().as_table().unwrap();
        assert_eq!(thinking.get("enabled").and_then(|v| v.as_bool()), Some(true));
    }

    #[test]
    fn kimi_code_export_drops_user_removed_sections() {
        // A section that WAS in the import baseline but was removed from
        // raw_other (the user deleted it in the UI) must still be dropped
        // from the exported file.
        let toml_str = r#"
default_model = "glm-5.2"

[providers."glmzhongzhuan"]
type = "anthropic"
api_key = "sk-test"

[models."glm-5.2"]
provider = "glmzhongzhuan"
model = "glm-5.2"
max_context_size = 900000

[thinking]
enabled = true
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let mut config = kimi_code_to_config(&value);
        assert!(
            config.imported_section_keys.contains(&"thinking".to_string()),
            "baseline must record the imported [thinking] section"
        );

        // UI removed the thinking section.
        let mut raw = config.raw_other.as_object().unwrap().clone();
        raw.remove("thinking");
        config.raw_other = Value::Object(raw);

        let exported = config_to_kimi_code(&config, Some(&value));
        let root = exported.as_table().unwrap();
        assert!(
            !root.contains_key("thinking"),
            "user-removed section must be dropped on export"
        );
    }

    #[test]
    fn kimi_code_import_extracts_api_key_env() {
        // kimi-code 2.0.0+: `api_key_env` names the environment variable that
        // holds the credential. It must become its own Provider field and stop
        // living in raw_other, so export can enforce the api_key exclusivity.
        let toml_str = r#"
default_model = "p1/m1"

[providers.p1]
type = "openai"
base_url = "https://proxy.example.com/v1"
api_key_env = "MY_PROXY_KEY"

[models."p1/m1"]
provider = "p1"
model = "m1"
max_context_size = 128000
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let config = kimi_code_to_config(&value);

        let provider = config.providers.get("p1").unwrap();
        assert_eq!(provider.api_key_env.as_deref(), Some("MY_PROXY_KEY"));
        assert_eq!(provider.api_key, None);
        assert!(
            provider.raw_other.get("api_key_env").is_none(),
            "api_key_env must not stay in raw_other"
        );

        let exported = config_to_kimi_code(&config, Some(&value));
        let exported_provider = exported
            .as_table().unwrap()
            .get("providers").unwrap()
            .as_table().unwrap()
            .get("p1").unwrap()
            .as_table().unwrap();
        assert_eq!(
            exported_provider.get("api_key_env").and_then(|v| v.as_str()),
            Some("MY_PROXY_KEY")
        );
        assert!(
            !exported_provider.contains_key("api_key"),
            "api_key and api_key_env are mutually exclusive upstream"
        );
    }

    #[test]
    fn kimi_code_export_api_key_env_wins_over_stored_api_key() {
        // A provider switched to env-var credentials in the UI must export
        // ONLY `api_key_env`: writing both keys makes the CLI reject the block.
        // A legacy raw_other copy of the key acts as the source when the field
        // is empty (rows saved before the field existed).
        let make_provider = |api_key: Option<&str>, api_key_env: Option<&str>, raw: Value| Provider {
            name: "p".to_string(),
            provider_type: ProviderType::Openai,
            base_url: Some("https://proxy.example.com/v1".to_string()),
            api_key: api_key.map(String::from),
            api_key_env: api_key_env.map(String::from),
            env: IndexMap::new(),
            note: None,
            official_url: None,
            managed: false,
            enabled: true,
            active: false,
            icon: None,
            icon_color: None,
            raw_other: raw,
            usage_kinds: None,
            usage_config: None,
        };
        let export = |p: Provider| {
            let config = Config {
                default_model: None,
                providers: IndexMap::from([("p".to_string(), p)]),
                models: IndexMap::new(),
                raw_other: Value::Null,
                imported_section_keys: Vec::new(),
                imported_provider_names: Vec::new(),
                imported_model_aliases: Vec::new(),
            };
            config_to_kimi_code(&config, None)
                .as_table().unwrap()
                .get("providers").unwrap()
                .as_table().unwrap()
                .get("p").unwrap()
                .as_table()
                .unwrap()
                .clone()
        };

        // Both fields set (a DB row saved before the UI cleared the key).
        let pt = export(make_provider(Some("sk-stale"), Some("MY_PROXY_KEY"), Value::Null));
        assert_eq!(pt.get("api_key_env").and_then(|v| v.as_str()), Some("MY_PROXY_KEY"));
        assert!(!pt.contains_key("api_key"), "the stored key must be dropped");

        // Legacy row: only raw_other carries the key.
        let pt = export(make_provider(
            Some("sk-stale"),
            None,
            serde_json::json!({"api_key_env": "LEGACY_KEY"}),
        ));
        assert_eq!(pt.get("api_key_env").and_then(|v| v.as_str()), Some("LEGACY_KEY"));
        assert!(!pt.contains_key("api_key"));

        // No env reference → the stored key is written as before.
        let pt = export(make_provider(Some("sk-keep"), None, Value::Null));
        assert_eq!(pt.get("api_key").and_then(|v| v.as_str()), Some("sk-keep"));
        assert!(!pt.contains_key("api_key_env"));
    }

    #[test]
    fn kimi_code_roundtrip_preserves_mcp_default_deferred() {
        // kimi-code 2.2.0 adds `default_deferred` (the global default for
        // deferred MCP tool disclosure) to the top-level [mcp] section. The
        // whole section travels through raw_other, so both orderings must
        // round-trip: present at import time, and written by the CLI only
        // after we imported.
        let toml_str = r#"
default_model = "p1/m1"

[providers.p1]
type = "openai"
api_key = "sk-test"

[models."p1/m1"]
provider = "p1"
model = "m1"
max_context_size = 128000

[mcp]
startup_timeout_ms = 30000
tool_timeout_ms = 60000
default_deferred = true
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let config = kimi_code_to_config(&value);

        assert!(
            config.raw_other.get("mcp").is_some(),
            "[mcp] must be carried in raw_other"
        );
        assert!(
            config.imported_section_keys.contains(&"mcp".to_string()),
            "baseline must record the imported [mcp] section"
        );

        // (a) [mcp] existed at import time — it must be written back verbatim.
        let exported = config_to_kimi_code(&config, Some(&value));
        let mcp = exported
            .as_table().unwrap()
            .get("mcp").unwrap()
            .as_table().unwrap();
        assert_eq!(
            mcp.get("default_deferred").and_then(|v| v.as_bool()),
            Some(true),
            "[mcp] default_deferred must survive export"
        );
        assert_eq!(
            mcp.get("startup_timeout_ms").and_then(|v| v.as_integer()),
            Some(30000)
        );
        assert_eq!(
            mcp.get("tool_timeout_ms").and_then(|v| v.as_integer()),
            Some(60000)
        );

        // (b) [mcp] absent at import, added by the CLI afterwards — not in the
        // baseline, so the stale-key cleanup must leave it untouched.
        let without_mcp = r#"
default_model = "p1/m1"

[providers.p1]
type = "openai"
api_key = "sk-test"

[models."p1/m1"]
provider = "p1"
model = "m1"
max_context_size = 128000
"#;
        let imported: TomlValue = without_mcp.parse().unwrap();
        let config = kimi_code_to_config(&imported);
        assert!(!config.imported_section_keys.contains(&"mcp".to_string()));

        let existing: TomlValue = format!(
            "{}\n[mcp]\nstartup_timeout_ms = 30000\ntool_timeout_ms = 60000\ndefault_deferred = true\n",
            without_mcp.trim_end()
        )
        .parse()
        .unwrap();

        let exported = config_to_kimi_code(&config, Some(&existing));
        let mcp = exported
            .as_table().unwrap()
            .get("mcp").unwrap()
            .as_table().unwrap();
        assert_eq!(
            mcp.get("default_deferred").and_then(|v| v.as_bool()),
            Some(true),
            "CLI-added [mcp] default_deferred must be preserved"
        );
        assert_eq!(
            mcp.get("startup_timeout_ms").and_then(|v| v.as_integer()),
            Some(30000)
        );
    }

    #[test]
    fn kimi_code_roundtrip_preserves_model_upgrade_metadata() {
        // kimi-code 2.2.0 adds an `upgrade` sub-table per model
        // ({ model, migration_markdown, retirement_at }) describing the
        // retirement/migration target. It is not one of the five known model
        // keys, so it lives in the model's raw_other and must survive both a
        // plain round-trip and an edit of a known field.
        let toml_str = r#"
default_model = "p1/m1"

[providers.p1]
type = "openai"
api_key = "sk-test"

[models."p1/m1"]
provider = "p1"
model = "m1"
max_context_size = 128000

[models."p1/m1".upgrade]
model = "kimi-k3"
migration_markdown = "Move to kimi-k3 before retirement."
retirement_at = "2027-01-15T00:00:00Z"
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let config = kimi_code_to_config(&value);

        let model = config.models.get("p1/m1").unwrap();
        assert!(
            model.raw_other.get("upgrade").is_some(),
            "upgrade must be carried in the model raw_other"
        );
        // The known keys are still extracted normally.
        assert_eq!(model.max_context_size, 128000);

        let exported = config_to_kimi_code(&config, Some(&value));
        let mt = exported
            .as_table().unwrap()
            .get("models").unwrap()
            .as_table().unwrap()
            .get("p1/m1").unwrap()
            .as_table().unwrap();
        let upgrade = mt.get("upgrade").expect("upgrade sub-table").as_table().unwrap();
        assert_eq!(
            upgrade.get("model").and_then(|v| v.as_str()),
            Some("kimi-k3")
        );
        assert_eq!(
            upgrade.get("retirement_at").and_then(|v| v.as_str()),
            Some("2027-01-15T00:00:00Z")
        );
        assert_eq!(
            upgrade.get("migration_markdown").and_then(|v| v.as_str()),
            Some("Move to kimi-k3 before retirement.")
        );

        // Editing a known field (the UI path) must not drop the passthrough
        // `upgrade` metadata.
        let mut edited = config;
        edited.models.get_mut("p1/m1").unwrap().max_context_size = 262_144;
        let exported = config_to_kimi_code(&edited, Some(&value));
        let mt = exported
            .as_table().unwrap()
            .get("models").unwrap()
            .as_table().unwrap()
            .get("p1/m1").unwrap()
            .as_table().unwrap();
        assert_eq!(
            mt.get("max_context_size").and_then(|v| v.as_integer()),
            Some(262_144)
        );
        let upgrade = mt.get("upgrade").expect("upgrade sub-table").as_table().unwrap();
        assert_eq!(
            upgrade.get("model").and_then(|v| v.as_str()),
            Some("kimi-k3"),
            "upgrade metadata must survive an edit of a known field"
        );
        assert_eq!(
            upgrade.get("retirement_at").and_then(|v| v.as_str()),
            Some("2027-01-15T00:00:00Z")
        );
    }

    #[test]
    fn kimi_code_export_keeps_cli_added_providers_and_models() {
        // The CLI keeps writing config.toml behind our back (model catalog
        // refresh, catalog onboarding adding [providers.*]/[models.*]). A save
        // that runs after such a write must not wipe those entries: they are
        // not in the import-time baseline, so the export union keeps them.
        let imported_str = r#"
default_model = "p1/m1"

[providers.p1]
type = "openai"
api_key = "sk-1"

[models."p1/m1"]
provider = "p1"
model = "m1"
max_context_size = 128000

[models."p1/m2"]
provider = "p1"
model = "m2"
max_context_size = 200000
"#;
        let imported: TomlValue = imported_str.parse().unwrap();
        let config = kimi_code_to_config(&imported);
        assert_eq!(config.imported_provider_names, vec!["p1".to_string()]);
        assert_eq!(
            config.imported_model_aliases,
            vec!["p1/m1".to_string(), "p1/m2".to_string()]
        );

        // On disk the CLI onboarded provider p2 and its model after our import.
        let cli_updated: TomlValue = format!(
            "{}\n[providers.p2]\ntype = \"openai\"\nbase_url = \"https://cli.example.com/v1\"\napi_key = \"sk-2\"\n\n[models.\"p2/m3\"]\nprovider = \"p2\"\nmodel = \"m3\"\nmax_context_size = 64000\n",
            imported_str.trim_end()
        )
        .parse()
        .unwrap();

        let exported = config_to_kimi_code(&config, Some(&cli_updated));
        let root = exported.as_table().unwrap();

        let providers = root.get("providers").unwrap().as_table().unwrap();
        assert!(providers.contains_key("p1"), "UI provider must still be written");
        let p2 = providers
            .get("p2")
            .expect("CLI-added provider must survive the save")
            .as_table()
            .unwrap();
        assert_eq!(p2.get("api_key").and_then(|v| v.as_str()), Some("sk-2"));
        assert_eq!(
            p2.get("base_url").and_then(|v| v.as_str()),
            Some("https://cli.example.com/v1"),
            "the CLI's provider block must be kept verbatim"
        );

        let models = root.get("models").unwrap().as_table().unwrap();
        assert!(models.contains_key("p1/m2"));
        let m3 = models
            .get("p2/m3")
            .expect("CLI-added model must survive the save")
            .as_table()
            .unwrap();
        assert_eq!(m3.get("provider").and_then(|v| v.as_str()), Some("p2"));
        assert_eq!(
            m3.get("max_context_size").and_then(|v| v.as_integer()),
            Some(64000)
        );
    }

    #[test]
    fn kimi_code_export_drops_user_removed_provider_and_its_models() {
        // A provider that WAS in the import baseline and is gone from the UI
        // (the user deleted it) must still be dropped, together with the
        // models that only it owned.
        let toml_str = r#"
default_model = "p1/m1"

[providers.p1]
type = "openai"
api_key = "sk-1"

[providers.p2]
type = "openai"
api_key = "sk-2"

[models."p1/m1"]
provider = "p1"
model = "m1"
max_context_size = 128000

[models."p1/m2"]
provider = "p1"
model = "m2"
max_context_size = 200000

[models."p2/m9"]
provider = "p2"
model = "m9"
max_context_size = 64000
"#;
        let value: TomlValue = toml_str.parse().unwrap();
        let mut config = kimi_code_to_config(&value);
        assert!(config.imported_provider_names.contains(&"p1".to_string()));
        assert!(config.imported_model_aliases.contains(&"p1/m2".to_string()));

        config.providers.retain(|name, _| name != "p1");
        config.models.retain(|_, m| m.provider != "p1");
        config.default_model = Some("p2/m9".to_string());

        let exported = config_to_kimi_code(&config, Some(&value));
        let root = exported.as_table().unwrap();

        let providers = root.get("providers").unwrap().as_table().unwrap();
        assert!(
            !providers.contains_key("p1"),
            "user-removed provider must be dropped on export"
        );
        assert!(providers.contains_key("p2"));

        let models = root.get("models").unwrap().as_table().unwrap();
        assert!(
            !models.keys().any(|k| k.starts_with("p1/")),
            "models of the removed provider must be dropped on export"
        );
        assert!(models.contains_key("p2/m9"));
    }

    #[test]
    fn kimi_code_export_keeps_disk_entries_with_empty_baseline() {
        // A Config that was not built via import carries empty baselines, i.e.
        // "we know nothing about what the user deleted", which must delete
        // nothing from the on-disk tables (same rule as the top-level
        // stale-key cleanup).
        let existing: TomlValue = r#"
default_model = "disk-p/disk-m"

[providers.disk-p]
type = "openai"
api_key = "sk-disk"

[models."disk-p/disk-m"]
provider = "disk-p"
model = "disk-m"
max_context_size = 128000
"#
        .parse()
        .unwrap();

        let config = Config {
            default_model: None,
            providers: IndexMap::from([(
                "ui-p".to_string(),
                Provider {
                    name: "ui-p".to_string(),
                    provider_type: ProviderType::Openai,
                    base_url: Some("https://ui.example.com/v1".to_string()),
                    api_key: Some("sk-ui".to_string()),
                    api_key_env: None,
                    env: IndexMap::new(),
                    note: None,
                    official_url: None,
                    managed: false,
                    enabled: true,
                    active: true,
                    icon: None,
                    icon_color: None,
                    raw_other: Value::Null,
                    usage_kinds: None,
                    usage_config: None,
                },
            )]),
            models: IndexMap::new(),
            raw_other: Value::Null,
            imported_section_keys: Vec::new(),
            imported_provider_names: Vec::new(),
            imported_model_aliases: Vec::new(),
        };

        let exported = config_to_kimi_code(&config, Some(&existing));
        let root = exported.as_table().unwrap();

        let providers = root.get("providers").unwrap().as_table().unwrap();
        assert!(providers.contains_key("ui-p"));
        assert!(
            providers.contains_key("disk-p"),
            "an empty baseline must not drop disk-only providers"
        );

        let models = root.get("models").unwrap().as_table().unwrap();
        assert!(
            models.contains_key("disk-p/disk-m"),
            "an empty baseline must not drop disk-only models"
        );
    }

    #[test]
    fn kimi_code_latest_config_fields_roundtrip() {
        let input: TomlValue = r#"
default_model = "test/model"
cloud_instructions = false

[auto_review]
model = "test/model"
timeout_ms = 30000

[model_overrides]
stream = false

[experimental.cli]
tui_dom = true
auto_review = true

[loop_control]
compaction_trigger_ratio = 0.9

[provider_registries.corp]
url = "https://example.com/api.json"
api_key_env = "CORP_API_KEY"
exclude = ["old-provider"]

[tools]
enabled = ["Read", "Bash"]
disabled = ["WebSearch", "mcp__github__*"]

[secondary_model]
follow_main = true
providers = ["test"]
rule = "检索使用轻量模型"

[secondary_model.models]
"test/model" = { description = "困难任务", effort = "high" }

[mcp]
max_stdio_message_bytes = 67108864

[image]
max_edge_px = 2048
read_byte_budget = 512000

[[skills.config]]
name = "example-skill"
enabled = false

[[skills.config]]
path = "skills/other/SKILL.md"
enabled = true

[providers.test]
type = "openai"
base_url = "https://example.com/v1"
api_key = "test-key"
registry = "corp"

[models."test/model"]
provider_id = "test"
name = "test-model"
max_context_size = 128000
"#
        .parse()
        .unwrap();

        let config = kimi_code_to_config(&input);
        let exported = config_to_kimi_code(&config, Some(&input));
        for section in ["auto_review", "model_overrides", "experimental", "loop_control", "provider_registries", "secondary_model", "tools", "mcp", "image", "skills"] {
            assert_eq!(
                exported.get(section),
                input.get(section),
                "{section} must survive import and export verbatim"
            );
        }

        let text = toml::to_string_pretty(&exported).unwrap();
        assert_eq!(
            exported.get("cloud_instructions"),
            input.get("cloud_instructions")
        );
        assert_eq!(
            exported
                .get("providers")
                .and_then(|p| p.get("test"))
                .and_then(|p| p.get("registry"))
                .and_then(|v| v.as_str()),
            Some("corp")
        );
        assert!(text.contains("[[skills.config]]"), "toml: {text}");
        let reparsed: TomlValue = text.parse().unwrap();
        let reloaded = kimi_code_to_config(&reparsed);
        let exported_again = config_to_kimi_code(&reloaded, Some(&reparsed));
        for section in ["auto_review", "model_overrides", "experimental", "loop_control", "provider_registries", "secondary_model", "tools", "mcp", "image", "skills"] {
            assert_eq!(
                exported_again.get(section),
                input.get(section),
                "{section} must survive a real TOML serialize/parse round-trip"
            );
        }
        assert_eq!(
            exported_again.get("cloud_instructions"),
            input.get("cloud_instructions")
        );
        assert_eq!(
            exported_again
                .get("providers")
                .and_then(|p| p.get("test"))
                .and_then(|p| p.get("registry"))
                .and_then(|v| v.as_str()),
            Some("corp")
        );
    }
}
