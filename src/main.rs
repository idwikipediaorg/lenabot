mod bot;
mod config;
mod feeds;
mod links;
mod ping;
mod state;

use std::sync::Arc;

use anyhow::{Context as _, Result};
use serenity::http::Http;
use tracing::info;

use crate::{
    bot::{shared_state, start_client},
    config::{Config, GuildOverride, StreamStore, TranslateWikiStore},
    state::BotState,
};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config: Config = config::load_or_create(config::CONFIG_PATH, Config::default())?;
    let overrides: std::collections::HashMap<String, GuildOverride> =
        config::load_or_create(config::OVERRIDES_PATH, Default::default())?;
    let streams: StreamStore =
        config::load_or_create(config::STREAMS_PATH, StreamStore::default())?;
    let mut translatewiki: TranslateWikiStore =
        config::load_or_create(config::TRANSLATEWIKI_PATH, TranslateWikiStore::default())?;
    let pings: ping::PingStore =
        config::load_or_create(config::PING_PATH, ping::PingStore::default())?;
    config::validate(&config)?;
    if let (Some(channel), Some(language)) = (
        config.translatewiki_channel.as_deref(),
        config.translatewiki_lang.as_deref(),
    ) {
        let channel_id = channel
            .parse::<u64>()
            .context("`translatewiki_channel` must be a Discord channel ID")?;
        let entry = translatewiki
            .languages
            .entry(language.to_ascii_lowercase())
            .or_default();
        let channel = channel_id.to_string();
        if let std::collections::hash_map::Entry::Vacant(channel) = entry.channels.entry(channel) {
            channel.insert(None);
            config::save(config::TRANSLATEWIKI_PATH, &translatewiki)?;
        }
    }

    let state = shared_state(BotState::new(
        config.clone(),
        overrides,
        streams,
        translatewiki,
        pings,
    ));
    let http = Arc::new(Http::new(&config.token));
    feeds::start(state.clone(), http, config.user_agent.clone());
    let mut client = start_client(&config, state).await?;
    info!("Starting Lenabot");
    client.start().await?;
    Ok(())
}
