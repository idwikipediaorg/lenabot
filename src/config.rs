use std::{collections::HashMap, fs, path::Path};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const CONFIG_PATH: &str = "config.json";
pub const OVERRIDES_PATH: &str = "overrides.json";
pub const STREAMS_PATH: &str = "eventStreams.json";
pub const TRANSLATEWIKI_PATH: &str = "translatewiki.json";
pub const PING_PATH: &str = "pingSubscriptions.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub token: String,
    pub prefix: String,
    pub user_agent: String,
    pub repo: String,
    pub answer_bots: bool,
    pub domain: String,
    pub lang: String,
    pub wiki: String,
    pub interwiki: HashMap<String, String>,
    pub translatewiki_channel: Option<String>,
    pub translatewiki_lang: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            token: String::new(),
            prefix: "!".into(),
            user_agent: format!(
                "Lenabot/{} (https://github.com/idwikipediaorg/lenabot)",
                env!("CARGO_PKG_VERSION")
            ),
            repo: "https://github.com/idwikipediaorg/lenabot".into(),
            answer_bots: false,
            domain: "id.wikipedia.org".into(),
            lang: "id".into(),
            wiki: "https://id.wikipedia.org/wiki/$1".into(),
            interwiki: HashMap::new(),
            translatewiki_channel: None,
            translatewiki_lang: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GuildOverride {
    pub prefix: Option<String>,
    pub wiki: Option<String>,
    pub lang: Option<String>,
    pub domain: Option<String>,
    pub answer_bots: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamFilter {
    pub domain: String,
    pub bot: bool,
    pub in_comment: String,
    pub in_title: String,
    pub diff_length: i64,
    pub minor: bool,
    pub patrolled: String,
    pub change_type: String,
}

impl Default for StreamFilter {
    fn default() -> Self {
        Self {
            domain: "id.wikipedia.org".into(),
            bot: false,
            in_comment: String::new(),
            in_title: String::new(),
            diff_length: 0,
            minor: true,
            patrolled: "any".into(),
            change_type: "any".into(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamStore {
    pub subscriptions: HashMap<String, HashMap<String, StreamFilter>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TranslateWikiStore {
    pub languages: HashMap<String, TranslateWikiLanguage>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TranslateWikiLanguage {
    pub channels: HashMap<String, Option<String>>,
}

pub fn load_or_create<T>(path: &str, default: T) -> Result<T>
where
    T: for<'de> Deserialize<'de> + Serialize,
{
    if !Path::new(path).exists() {
        save(path, &default)?;
        tracing::info!("Created default {path}");
        return Ok(default);
    }

    let text = fs::read_to_string(path).with_context(|| format!("Reading {path}"))?;
    serde_json::from_str(&text).with_context(|| format!("Parsing {path}"))
}

pub fn save<T: Serialize>(path: &str, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)?;
    let temporary_path = format!("{path}.tmp");
    fs::write(&temporary_path, text).with_context(|| format!("Writing {temporary_path}"))?;
    fs::rename(&temporary_path, path).with_context(|| format!("Replacing {path}"))?;
    Ok(())
}

pub fn validate(config: &Config) -> Result<()> {
    if config.token.trim().is_empty() {
        bail!(
            "{CONFIG_PATH} was created with defaults. Add your Discord bot token to its `token` field, then run the bot again."
        );
    }
    if config.prefix.trim().is_empty() {
        bail!("The command prefix in {CONFIG_PATH} cannot be empty");
    }
    if !config.wiki.contains("$1") {
        bail!("The default `wiki` URL in {CONFIG_PATH} must contain `$1`");
    }
    Ok(())
}
