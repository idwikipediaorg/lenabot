use std::{collections::HashMap, time::Duration};

use anyhow::{Context as _, Result};
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Deserializer};
use serenity::{
    all::{ChannelId, CreateEmbed, CreateEmbedFooter, CreateMessage, Timestamp},
    http::Http,
};
use tokio::time::sleep;
use tracing::{error, info, warn};

use crate::{
    config::{self, StreamFilter, TranslateWikiLanguage},
    ping,
    state::SharedState,
};

#[derive(Debug, Deserialize)]
pub(crate) struct RecentChange {
    #[serde(default, rename = "type")]
    change_type: String,
    #[serde(default)]
    pub(crate) title: String,
    #[serde(default, deserialize_with = "deserialize_i64")]
    namespace: i64,
    #[serde(default, deserialize_with = "deserialize_string")]
    comment: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    user: String,
    #[serde(default, deserialize_with = "deserialize_bool")]
    bot: bool,
    #[serde(default, deserialize_with = "deserialize_bool")]
    minor: bool,
    #[serde(default, deserialize_with = "deserialize_bool")]
    patrolled: bool,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub(crate) server_name: String,
    #[serde(default, deserialize_with = "deserialize_timestamp")]
    timestamp: String,
    #[serde(default)]
    length: ChangeLength,
    #[serde(default)]
    pub(crate) revision: ChangeRevision,
}

#[derive(Debug, Default, Deserialize)]
struct ChangeLength {
    #[serde(default, deserialize_with = "deserialize_i64")]
    old: i64,
    #[serde(default, deserialize_with = "deserialize_i64")]
    new: i64,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ChangeRevision {
    #[serde(default, deserialize_with = "deserialize_i64")]
    old: i64,
    #[serde(default, deserialize_with = "deserialize_i64")]
    pub(crate) new: i64,
}

fn deserialize_i64<'de, D>(deserializer: D) -> std::result::Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None | Some(serde_json::Value::Null) => Ok(0),
        Some(serde_json::Value::Number(number)) => number
            .as_i64()
            .ok_or_else(|| serde::de::Error::custom("expected an integer")),
        Some(serde_json::Value::String(value)) if value.is_empty() => Ok(0),
        Some(serde_json::Value::String(value)) => value
            .parse()
            .map_err(|_| serde::de::Error::custom("expected an integer or null")),
        Some(_) => Err(serde::de::Error::custom("expected an integer or null")),
    }
}

fn deserialize_bool<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None | Some(serde_json::Value::Null) => Ok(false),
        Some(serde_json::Value::Bool(value)) => Ok(value),
        Some(serde_json::Value::String(value)) => match value.as_str() {
            "" | "0" | "false" => Ok(false),
            "1" | "true" => Ok(true),
            _ => Err(serde::de::Error::custom(
                "expected a boolean or empty string",
            )),
        },
        Some(_) => Err(serde::de::Error::custom(
            "expected a boolean or empty string",
        )),
    }
}

fn deserialize_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value.unwrap_or_default())
}

fn deserialize_timestamp<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None | Some(serde_json::Value::Null) => Ok(String::new()),
        Some(serde_json::Value::String(value)) => Ok(value),
        Some(serde_json::Value::Number(number)) => {
            let seconds = number
                .as_i64()
                .ok_or_else(|| serde::de::Error::custom("expected integer Unix timestamp"))?;
            let millis = seconds
                .checked_mul(1000)
                .ok_or_else(|| serde::de::Error::custom("Unix timestamp is out of range"))?;
            let timestamp = Timestamp::from_millis(millis).map_err(serde::de::Error::custom)?;
            timestamp
                .to_rfc3339()
                .ok_or_else(|| serde::de::Error::custom("timestamp formatting failed"))
        }
        Some(_) => Err(serde::de::Error::custom(
            "expected RFC 3339 string, integer Unix timestamp, or null",
        )),
    }
}

#[derive(Debug, Deserialize)]
struct TranslateWikiResponse {
    query: TranslateWikiQuery,
}

#[derive(Debug, Deserialize)]
struct TranslateWikiQuery {
    messagecollection: Vec<TranslateWikiMessage>,
}

#[derive(Debug, Deserialize)]
struct TranslateWikiMessage {
    key: String,
    properties: HashMap<String, serde_json::Value>,
}

pub fn start(state: SharedState, http: std::sync::Arc<Http>, user_agent: String) {
    tokio::spawn(run_event_streams(
        state.clone(),
        http.clone(),
        user_agent.clone(),
    ));
    tokio::spawn(run_translatewiki(state, http, user_agent));
}

async fn run_event_streams(state: SharedState, http: std::sync::Arc<Http>, user_agent: String) {
    let client = match Client::builder()
        .user_agent(&user_agent)
        .connect_timeout(Duration::from_secs(15))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            error!(%error, "Could not create HTTP client for EventStreams");
            return;
        }
    };

    loop {
        let has_subscriptions = {
            let state = state.read().await;
            !state.streams.subscriptions.is_empty() || !state.pings.subscriptions.is_empty()
        };
        if !has_subscriptions {
            sleep(Duration::from_secs(10)).await;
            continue;
        }

        let response = match client
            .get("https://stream.wikimedia.org/v2/stream/recentchange")
            .header("Accept", "text/event-stream")
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                warn!(status = %response.status(), "Wikimedia EventStreams returned an unsuccessful status");
                sleep(Duration::from_secs(10)).await;
                continue;
            }
            Err(error) => {
                warn!(%error, "Could not connect to Wikimedia EventStreams");
                sleep(Duration::from_secs(10)).await;
                continue;
            }
        };

        info!("Connected to Wikimedia EventStreams");
        let mut bytes = response.bytes_stream();
        let mut line_buffer = Vec::new();
        let mut data_lines = Vec::new();
        while let Some(chunk) = bytes.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    warn!(%error, "Wikimedia EventStreams connection ended");
                    break;
                }
            };
            line_buffer.extend_from_slice(&chunk);
            while let Some(newline) = line_buffer.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = line_buffer.drain(..=newline).collect();
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                let line = String::from_utf8_lossy(&line);
                if let Some(data) = line.strip_prefix("data:") {
                    data_lines.push(data.trim_start().to_owned());
                } else if line.is_empty() && !data_lines.is_empty() {
                    let payload = data_lines.join("\n");
                    data_lines.clear();
                    match serde_json::from_str::<RecentChange>(&payload) {
                        Ok(change) => {
                            if let Err(error) =
                                ping::process_change(&client, &state, &http, &change).await
                            {
                                warn!(%error, "Could not process report ping");
                            }
                            if let Err(error) = send_stream_change(&state, &http, change).await {
                                warn!(%error, "Could not process Wikimedia change event");
                            }
                        }
                        Err(error) => warn!(%error, "Could not parse Wikimedia change event"),
                    }
                }
            }
        }
        sleep(Duration::from_secs(5)).await;
    }
}

async fn send_stream_change(state: &SharedState, http: &Http, change: RecentChange) -> Result<()> {
    if !matches!(change.change_type.as_str(), "edit" | "new")
        || !is_wikimedia_domain(&change.server_name)
    {
        return Ok(());
    }

    let deliveries = {
        let state = state.read().await;
        matching_stream_channels(&state.streams, &change)?
    };

    if deliveries.is_empty() {
        return Ok(());
    }
    let page_url = format!(
        "https://{}/wiki/{}",
        change.server_name,
        urlencoding::encode(&change.title.replace(' ', "_"))
    );
    let embed = recent_change_embed(&change, &page_url);
    for channel in deliveries {
        if let Err(error) = send_embed(http, channel, embed.clone()).await {
            warn!(channel, %error, "Could not deliver Wikimedia change alert");
        }
    }
    Ok(())
}

fn matching_stream_channels(
    streams: &crate::config::StreamStore,
    change: &RecentChange,
) -> Result<Vec<u64>> {
    let namespace_key = format!("namespace:{}", change.namespace);
    let mut deliveries = Vec::new();
    for (key, channels) in &streams.subscriptions {
        let matches_title = key
            .strip_prefix("title:")
            .is_some_and(|title| same_page_title(title, &change.title));
        if !matches_title && key != &namespace_key {
            continue;
        }
        for (channel, filter) in channels {
            if filter.domain.eq_ignore_ascii_case(&change.server_name)
                && matches_filter(filter, change)
            {
                deliveries.push(
                    channel
                        .parse::<u64>()
                        .context("Invalid stored channel ID")?,
                );
            }
        }
    }
    deliveries.sort_unstable();
    deliveries.dedup();
    Ok(deliveries)
}

fn same_page_title(left: &str, right: &str) -> bool {
    left.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('_', " ")
        .to_lowercase()
        == right
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace('_', " ")
            .to_lowercase()
}

fn recent_change_embed(change: &RecentChange, page_url: &str) -> CreateEmbed {
    let domain = &change.server_name;
    let title = &change.title;
    let encoded_user = urlencoding::encode(&change.user);
    let diff_url = format!(
        "https://{domain}/w/index.php?diff={}&oldid={}",
        change.revision.new, change.revision.old
    );
    let user_url = format!("https://{domain}/wiki/User:{encoded_user}");
    let talk_url = format!("https://{domain}/wiki/User_talk:{encoded_user}");
    let contributions_url =
        format!("https://{domain}/w/index.php?title=Special:Contributions/{encoded_user}");
    let byte_diff = change.length.new.saturating_sub(change.length.old);
    let color = match byte_diff.cmp(&0) {
        std::cmp::Ordering::Greater => 0x2ECC71,
        std::cmp::Ordering::Less => 0xE74C3C,
        std::cmp::Ordering::Equal => 0x95A5A6,
    };
    let mut description = format!(
        "[diff]({diff_url}) · ({byte_diff:+}) · [{}]({user_url}) ([talk]({talk_url}) | [contribs]({contributions_url}))",
        escape_markdown(&change.user)
    );
    if !change.comment.trim().is_empty() {
        description.push_str(&format!("\n*{}*", escape_markdown(&change.comment)));
    }

    let mut embed = CreateEmbed::new()
        .color(color)
        .title(format!("🔔 {title}"))
        .url(page_url)
        .description(description)
        .footer(CreateEmbedFooter::new("Wikimedia recent changes"));

    if let Ok(timestamp) = Timestamp::parse(&change.timestamp) {
        embed = embed.timestamp(timestamp);
    }
    embed
}

fn escape_markdown(text: &str) -> String {
    let escaped = escape_discord(text);
    let mut result = String::with_capacity(escaped.len());
    for character in escaped.chars() {
        if matches!(character, '\\' | '*' | '_' | '~' | '|' | '`') {
            result.push('\\');
        }
        result.push(character);
    }
    result
}

fn matches_filter(filter: &StreamFilter, change: &RecentChange) -> bool {
    if change.bot && !filter.bot {
        return false;
    }
    if change.minor && !filter.minor {
        return false;
    }
    if !filter.in_title.is_empty()
        && !change
            .title
            .to_lowercase()
            .contains(&filter.in_title.to_lowercase())
    {
        return false;
    }
    if !filter.in_comment.is_empty()
        && !change
            .comment
            .to_lowercase()
            .contains(&filter.in_comment.to_lowercase())
    {
        return false;
    }
    let diff = change
        .length
        .new
        .saturating_sub(change.length.old)
        .unsigned_abs();
    if filter.diff_length > 0 && diff < filter.diff_length as u64 {
        return false;
    }
    if filter.change_type != "any" && filter.change_type != change.change_type {
        return false;
    }
    match filter.patrolled.as_str() {
        "patrolled" if !change.patrolled => return false,
        "unpatrolled" if change.patrolled => return false,
        _ => {}
    }
    true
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

async fn run_translatewiki(state: SharedState, http: std::sync::Arc<Http>, user_agent: String) {
    let client = match Client::builder()
        .user_agent(&user_agent)
        .timeout(Duration::from_secs(30))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            error!(%error, "Could not create HTTP client for TranslateWiki");
            return;
        }
    };

    loop {
        let languages = state.read().await.translatewiki.languages.clone();

        for (language, subscription) in languages {
            if let Err(error) =
                poll_translatewiki(&client, &state, &http, &user_agent, &language, subscription)
                    .await
            {
                warn!(%language, %error, "TranslateWiki poll failed");
            }
        }
        sleep(Duration::from_secs(60)).await;
    }
}

async fn poll_translatewiki(
    client: &Client,
    state: &SharedState,
    http: &Http,
    user_agent: &str,
    language: &str,
    subscription: TranslateWikiLanguage,
) -> Result<()> {
    let response: TranslateWikiResponse = client
        .get("https://translatewiki.net/w/api.php")
        .query(&[
            ("action", "query"),
            ("list", "messagecollection"),
            ("mcgroup", "!recent"),
            ("mclanguage", language),
            ("mclimit", "500"),
            ("mcfilter", "!last-translator:646"),
            ("mcprop", "properties"),
            ("format", "json"),
        ])
        .header("User-Agent", user_agent)
        .send()
        .await
        .context("Requesting TranslateWiki API")?
        .error_for_status()
        .context("TranslateWiki API returned an unsuccessful status")?
        .json()
        .await
        .context("Parsing TranslateWiki API response")?;

    let messages: Vec<_> = response
        .query
        .messagecollection
        .into_iter()
        .filter(|message| is_translatewiki_project_key(&message.key))
        .collect();
    let Some(latest_key) = messages.first().map(|message| message.key.clone()) else {
        return Ok(());
    };

    for (channel, cursor) in subscription.channels {
        let channel_id = match channel.parse::<u64>() {
            Ok(channel_id) => channel_id,
            Err(error) => {
                warn!(%channel, %error, "Ignoring invalid stored TranslateWiki channel ID");
                continue;
            }
        };
        let Some(cursor) = cursor else {
            save_translatewiki_cursor(state, language, &channel, latest_key.clone()).await?;
            continue;
        };

        let mut new_messages = Vec::new();
        for message in &messages {
            if message.key == cursor {
                break;
            }
            new_messages.push(message);
        }
        if new_messages.is_empty() {
            continue;
        }

        let content = format_translatewiki_changes(language, &new_messages);
        match send_alert(http, channel_id, &content).await {
            Ok(()) => {
                save_translatewiki_cursor(state, language, &channel, new_messages[0].key.clone())
                    .await?;
            }
            Err(error) => {
                warn!(channel_id, %error, "Could not deliver TranslateWiki change alert");
            }
        }
    }
    Ok(())
}

async fn save_translatewiki_cursor(
    state: &SharedState,
    language: &str,
    channel: &str,
    cursor: String,
) -> Result<()> {
    let mut state = state.write().await;
    if let Some(entry) = state.translatewiki.languages.get_mut(language)
        && let Some(channel_cursor) = entry.channels.get_mut(channel)
    {
        *channel_cursor = Some(cursor);
        config::save(config::TRANSLATEWIKI_PATH, &state.translatewiki)?;
    }
    Ok(())
}

fn is_translatewiki_project_key(key: &str) -> bool {
    ["8:", "1206:", "1238:", "1244:", "1248:", "1274:"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

fn format_translatewiki_changes(language: &str, changes: &[&TranslateWikiMessage]) -> String {
    let mut content = format!(
        "🌐 **TranslateWiki · {}** — {} translation updates",
        escape_discord(language),
        changes.len()
    );
    let mut included = 0;
    for change in changes {
        let title = change
            .key
            .split_once(':')
            .map_or(change.key.as_str(), |(_, title)| title);
        let author = change
            .properties
            .get("last-translator-text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Unknown contributor");
        let link = format!(
            "https://translatewiki.net/wiki/{}",
            urlencoding::encode(&title.replace(' ', "_"))
        );
        let line = format!(
            "\n• [{}]({link}) — {}",
            escape_discord(title),
            escape_discord(author)
        );
        if content.len() + line.len() > 1900 {
            break;
        }
        content.push_str(&line);
        included += 1;
    }
    if included < changes.len() {
        content.push_str(&format!("\n…and {} more", changes.len() - included));
    }
    content
}

async fn send_alert(http: &Http, channel_id: u64, content: &str) -> Result<()> {
    ChannelId::new(channel_id)
        .send_message(
            http,
            serenity::all::CreateMessage::new()
                .content(content)
                .allowed_mentions(
                    serenity::all::CreateAllowedMentions::new()
                        .everyone(false)
                        .empty_users()
                        .empty_roles(),
                ),
        )
        .await
        .context("Sending feed notification")?;
    Ok(())
}

async fn send_embed(http: &Http, channel_id: u64, embed: CreateEmbed) -> Result<()> {
    ChannelId::new(channel_id)
        .send_message(
            http,
            CreateMessage::new().embed(embed).allowed_mentions(
                serenity::all::CreateAllowedMentions::new()
                    .everyone(false)
                    .empty_users()
                    .empty_roles(),
            ),
        )
        .await
        .context("Sending Wikimedia stream embed")?;
    Ok(())
}

fn escape_discord(text: &str) -> String {
    text.replace('@', "@\u{200b}")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{StreamFilter, StreamStore};

    #[test]
    fn translatewiki_filter_accepts_only_supported_project_namespaces() {
        assert!(is_translatewiki_project_key("8:MediaWiki:Sidebar/fr"));
        assert!(is_translatewiki_project_key("1206:Wikimedia:Example"));
        assert!(!is_translatewiki_project_key("0:Main Page"));
        assert!(!is_translatewiki_project_key("8ish:MediaWiki:Sidebar"));
    }

    #[test]
    fn translatewiki_digest_includes_page_and_translator() {
        let change = TranslateWikiMessage {
            key: "8:MediaWiki:Sidebar/fr".into(),
            properties: HashMap::from([(
                "last-translator-text".into(),
                serde_json::Value::String("Contributor".into()),
            )]),
        };
        let content = format_translatewiki_changes("fr", &[&change]);
        assert!(content.contains("TranslateWiki · fr"));
        assert!(content.contains("MediaWiki:Sidebar/fr"));
        assert!(content.contains("Contributor"));
    }

    #[test]
    fn parses_translatewiki_message_collection_response() {
        let response: TranslateWikiResponse = serde_json::from_str(
            r#"{"query":{"messagecollection":[{"key":"8:MediaWiki:Sidebar/fr","properties":{"last-translator-text":"Contributor"}}]}}"#,
        )
        .unwrap();
        assert_eq!(
            response.query.messagecollection[0].key,
            "8:MediaWiki:Sidebar/fr"
        );
    }

    #[test]
    fn recent_change_embed_has_the_stream_card_fields() {
        let change: RecentChange = serde_json::from_str(
            r#"{
                "type":"edit",
                "title":"Talk:Spam blacklist",
                "comment":"Requesting additions",
                "user":"Ikan",
                "server_name":"id.wikipedia.org",
                "timestamp":"2026-12-17T07:45:00Z",
                "length":{"old":100,"new":331},
                "revision":{"old":10,"new":11}
            }"#,
        )
        .unwrap();
        let embed = recent_change_embed(
            &change,
            "https://id.wikipedia.org/wiki/Talk%3ASpam_blacklist",
        );
        let embed = serde_json::to_value(embed).unwrap();
        assert_eq!(embed["title"], "🔔 Talk:Spam blacklist");
        assert_eq!(embed["color"], 0x2ECC71);
        assert!(embed["description"].as_str().unwrap().contains("(+231)"));
        assert!(
            embed["description"]
                .as_str()
                .unwrap()
                .contains("Special:Contributions/Ikan")
        );
        assert!(
            embed["description"]
                .as_str()
                .unwrap()
                .contains("Requesting additions")
        );
        assert_eq!(embed["timestamp"], "2026-12-17T07:45:00Z");
    }

    #[test]
    fn recent_change_embed_color_matches_byte_delta() {
        for (old, new, expected_color) in [
            (100, 572, 0x2ECC71),
            (100, 91, 0xE74C3C),
            (100, 100, 0x95A5A6),
        ] {
            let change: RecentChange = serde_json::from_value(serde_json::json!({
                "server_name": "id.wikipedia.org",
                "length": { "old": old, "new": new }
            }))
            .unwrap();
            let embed =
                serde_json::to_value(recent_change_embed(&change, "https://id.wikipedia.org"))
                    .unwrap();
            assert_eq!(embed["color"], expected_color);
        }
    }

    #[test]
    fn bot_filter_includes_bot_events_without_excluding_regular_edits() {
        let bot_change: RecentChange =
            serde_json::from_str(r#"{"type":"edit","bot":true}"#).unwrap();
        let regular_change: RecentChange =
            serde_json::from_str(r#"{"type":"edit","bot":false}"#).unwrap();
        let include_bots = StreamFilter {
            bot: true,
            ..StreamFilter::default()
        };
        let exclude_bots = StreamFilter::default();
        assert!(matches_filter(&include_bots, &bot_change));
        assert!(matches_filter(&include_bots, &regular_change));
        assert!(!matches_filter(&exclude_bots, &bot_change));
        assert!(matches_filter(&exclude_bots, &regular_change));
    }

    #[test]
    fn parses_new_page_event_with_null_previous_revision_and_length() {
        let change: RecentChange = serde_json::from_str(
            r#"{
                "$schema":"/mediawiki/recentchange/1.0.0",
                "meta":{"domain":"id.wikipedia.org","stream":"mediawiki.recentchange"},
                "id":123,
                "type":"new",
                "namespace":0,
                "title":"New page",
                "comment":"",
                "timestamp":"2026-12-21T09:24:43Z",
                "user":"Example",
                "bot":false,
                "minor":false,
                "patrolled":null,
                "server_url":"https://id.wikipedia.org",
                "server_name":"id.wikipedia.org",
                "wiki":"idwiki",
                "revision":{"new":456,"old":null},
                "length":{"new":42,"old":null},
                "tags":[]
            }"#,
        )
        .unwrap();
        assert_eq!(change.revision.old, 0);
        assert_eq!(change.length.old, 0);
        assert!(!change.patrolled);
        assert_eq!(change.title, "New page");
    }

    #[test]
    fn accepts_mediawiki_api_string_flags_in_recent_change() {
        let change: RecentChange =
            serde_json::from_str(r#"{"type":"edit","minor":"","bot":"1","namespace":"0"}"#)
                .unwrap();
        assert!(!change.minor);
        assert!(change.bot);
        assert_eq!(change.namespace, 0);
    }

    #[test]
    fn normalizes_unix_timestamp_from_event_stream() {
        let change: RecentChange = serde_json::from_str(r#"{"timestamp":1797845784}"#).unwrap();
        assert_eq!(change.timestamp, "2026-12-21T09:36:24Z");
    }

    #[test]
    fn title_stream_matches_mediawiki_spaces_and_underscores() {
        let change: RecentChange = serde_json::from_str(
            r#"{
                "type":"edit",
                "title":"Wikipedia:Permintaan perhatian pengurus",
                "namespace":4,
                "server_name":"id.wikipedia.org"
            }"#,
        )
        .unwrap();
        let streams = StreamStore {
            subscriptions: HashMap::from([(
                "title:Wikipedia:Permintaan_perhatian_pengurus".into(),
                HashMap::from([(
                    "123".into(),
                    StreamFilter {
                        domain: "id.wikipedia.org".into(),
                        ..StreamFilter::default()
                    },
                )]),
            )]),
        };
        assert_eq!(matching_stream_channels(&streams, &change).unwrap(), [123]);
    }

    #[test]
    fn byte_delta_keeps_negative_changes() {
        let change: RecentChange =
            serde_json::from_str(r#"{"length":{"old":331,"new":100}}"#).unwrap();
        let byte_diff = change.length.new.saturating_sub(change.length.old);
        assert_eq!(format!("{byte_diff:+}"), "-231");
    }
}
