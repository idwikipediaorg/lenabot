use std::{collections::HashMap, sync::Arc};

use anyhow::Result;
use tokio::sync::RwLock;

use crate::config::{self, Config, GuildOverride, StreamFilter, StreamStore, TranslateWikiStore};
use crate::ping::PingStore;

pub type SharedState = Arc<RwLock<BotState>>;

pub struct BotState {
    pub config: Config,
    pub overrides: HashMap<String, GuildOverride>,
    pub streams: StreamStore,
    pub translatewiki: TranslateWikiStore,
    pub pings: PingStore,
    pub responses: HashMap<u64, u64>,
}

impl BotState {
    pub fn new(
        config: Config,
        overrides: HashMap<String, GuildOverride>,
        streams: StreamStore,
        translatewiki: TranslateWikiStore,
        pings: PingStore,
    ) -> Self {
        Self {
            config,
            overrides,
            streams,
            translatewiki,
            pings,
            responses: HashMap::new(),
        }
    }

    pub fn effective_config(&self, guild_id: Option<u64>) -> Config {
        let mut effective = self.config.clone();
        if let Some(overrides) = guild_id.and_then(|id| self.overrides.get(&id.to_string())) {
            if let Some(value) = &overrides.prefix {
                effective.prefix.clone_from(value);
            }
            if let Some(value) = &overrides.wiki {
                effective.wiki.clone_from(value);
            }
            if let Some(value) = &overrides.lang {
                effective.lang.clone_from(value);
            }
            if let Some(value) = &overrides.domain {
                effective.domain.clone_from(value);
            }
            if let Some(value) = overrides.answer_bots {
                effective.answer_bots = value;
            }
        }
        effective
    }

    pub fn set_override(&mut self, guild_id: u64, key: &str, value: &str) -> Result<()> {
        let entry = self.overrides.entry(guild_id.to_string()).or_default();
        match key {
            "wiki" if value.contains("$1") => entry.wiki = Some(value.to_owned()),
            "wiki" => anyhow::bail!("The wiki URL must contain `$1`"),
            "lang" if !value.trim().is_empty() => entry.lang = Some(value.to_owned()),
            "lang" => anyhow::bail!("The language cannot be empty"),
            "domain" if is_wikimedia_domain(value) => {
                entry.domain = Some(value.to_ascii_lowercase())
            }
            "domain" => anyhow::bail!("The domain must be a Wikimedia project host"),
            "prefix" if !value.trim().is_empty() => entry.prefix = Some(value.to_owned()),
            "prefix" => anyhow::bail!("The prefix cannot be empty"),
            "answer_bots" => {
                entry.answer_bots = Some(
                    value
                        .parse::<bool>()
                        .map_err(|_| anyhow::anyhow!("`answer_bots` must be `true` or `false`"))?,
                )
            }
            _ => anyhow::bail!(
                "Supported settings are `wiki`, `lang`, `domain`, `prefix`, and `answer_bots`"
            ),
        }
        config::save(config::OVERRIDES_PATH, &self.overrides)
    }

    pub fn reset_override(&mut self, guild_id: u64, key: &str) -> Result<()> {
        let Some(entry) = self.overrides.get_mut(&guild_id.to_string()) else {
            anyhow::bail!("This server has no override for `{key}`");
        };
        match key {
            "wiki" => entry.wiki = None,
            "lang" => entry.lang = None,
            "domain" => entry.domain = None,
            "prefix" => entry.prefix = None,
            "answer_bots" => entry.answer_bots = None,
            _ => anyhow::bail!(
                "Supported settings are `wiki`, `lang`, `domain`, `prefix`, and `answer_bots`"
            ),
        }
        if entry.wiki.is_none()
            && entry.lang.is_none()
            && entry.domain.is_none()
            && entry.prefix.is_none()
            && entry.answer_bots.is_none()
        {
            self.overrides.remove(&guild_id.to_string());
        }

        config::save(config::OVERRIDES_PATH, &self.overrides)
    }

    pub fn open_stream(
        &mut self,
        key: String,
        channel_id: u64,
        filter: StreamFilter,
    ) -> Result<()> {
        self.streams
            .subscriptions
            .entry(key)
            .or_default()
            .insert(channel_id.to_string(), filter);
        config::save(config::STREAMS_PATH, &self.streams)
    }

    pub fn close_stream(&mut self, key: &str, channel_id: u64) -> Result<bool> {
        let Some(channels) = self.streams.subscriptions.get_mut(key) else {
            return Ok(false);
        };
        let removed = channels.remove(&channel_id.to_string()).is_some();
        if channels.is_empty() {
            self.streams.subscriptions.remove(key);
        }
        config::save(config::STREAMS_PATH, &self.streams)?;
        Ok(removed)
    }

    pub fn subscribe_translatewiki(&mut self, channel_id: u64, language: &str) -> Result<()> {
        let language = language.to_ascii_lowercase();
        let entry = self.translatewiki.languages.entry(language).or_default();
        let channel = channel_id.to_string();
        entry.channels.entry(channel).or_insert(None);
        config::save(config::TRANSLATEWIKI_PATH, &self.translatewiki)
    }

    pub fn unsubscribe_translatewiki(&mut self, channel_id: u64, language: &str) -> Result<bool> {
        let language = language.to_ascii_lowercase();
        let Some(entry) = self.translatewiki.languages.get_mut(&language) else {
            return Ok(false);
        };
        let removed = entry.channels.remove(&channel_id.to_string()).is_some();
        if entry.channels.is_empty() {
            self.translatewiki.languages.remove(&language);
        }
        config::save(config::TRANSLATEWIKI_PATH, &self.translatewiki)?;
        Ok(removed)
    }
}

fn is_wikimedia_domain(domain: &str) -> bool {
    let domain = domain.to_ascii_lowercase();
    [
        ".wikipedia.org",
        ".wiktionary.org",
        ".wikibooks.org",
        ".wikinews.org",
        ".wikiquote.org",
        ".wikisource.org",
        ".wikiversity.org",
        ".wikivoyage.org",
        ".wikimedia.org",
        ".wikidata.org",
        ".wikifunctions.org",
        "www.mediawiki.org",
    ]
    .iter()
    .any(|suffix| domain.ends_with(suffix))
}
