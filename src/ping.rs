use std::collections::HashMap;

use anyhow::{Context as _, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serenity::{
    all::{ChannelId, CreateAllowedMentions, CreateMessage, RoleId, UserId},
    http::Http,
};
use tracing::warn;

use crate::{config, feeds::RecentChange, state::SharedState};

const PAGES: [PingPage; 2] = [
    PingPage {
        alias: "ips",
        title: "Wikipedia:Investigasi pengguna siluman/Kasus/Sedang berjalan",
        marker: "{{IPSstatusentry|",
    },
    PingPage {
        alias: "iptv",
        title: "Wikipedia:Intervensi pengurus terhadap vandalisme",
        marker: "* {{Vandal-m|",
    },
];

#[derive(Clone, Copy)]
struct PingPage {
    alias: &'static str,
    title: &'static str,
    marker: &'static str,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PingStore {
    #[serde(deserialize_with = "deserialize_subscriptions")]
    pub subscriptions: HashMap<String, HashMap<String, PingSubscription>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "lowercase")]
pub enum PingTarget {
    Role(u64),
    User(u64),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PingSubscription {
    pub cursor: i64,
    pub target: Option<PingTarget>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredSubscription {
    Cursor(i64),
    Subscription(PingSubscription),
}

fn deserialize_subscriptions<'de, D>(
    deserializer: D,
) -> std::result::Result<HashMap<String, HashMap<String, PingSubscription>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let stored = HashMap::<String, HashMap<String, StoredSubscription>>::deserialize(deserializer)?;
    Ok(stored
        .into_iter()
        .map(|(alias, channels)| {
            let channels = channels
                .into_iter()
                .map(|(channel, subscription)| {
                    let subscription = match subscription {
                        StoredSubscription::Cursor(cursor) => PingSubscription {
                            cursor,
                            target: None,
                        },
                        StoredSubscription::Subscription(subscription) => subscription,
                    };
                    (channel, subscription)
                })
                .collect();
            (alias, channels)
        })
        .collect())
}

pub fn parse_target(value: &str) -> Result<PingTarget> {
    let (kind, raw_id) = value
        .split_once(':')
        .context("Target must use `role:<ID>` or `user:<ID>`")?;
    let id = raw_id
        .parse::<u64>()
        .context("Mention target ID must be a numeric Discord ID")?;
    anyhow::ensure!(id > 0, "Mention target ID must be greater than zero");
    match kind {
        "role" => Ok(PingTarget::Role(id)),
        "user" => Ok(PingTarget::User(id)),
        _ => anyhow::bail!("Target must use `role:<ID>` or `user:<ID>`"),
    }
}

impl PingStore {
    pub fn unsubscribe(&mut self, alias: &str, channel_id: u64) -> Result<bool> {
        let Some(channels) = self.subscriptions.get_mut(alias) else {
            return Ok(false);
        };
        let removed = channels.remove(&channel_id.to_string()).is_some();
        if channels.is_empty() {
            self.subscriptions.remove(alias);
        }
        config::save(config::PING_PATH, self)?;
        Ok(removed)
    }

    pub fn list_for_channel(&self, channel_id: u64) -> Vec<String> {
        let channel_id = channel_id.to_string();
        let mut aliases: Vec<_> = self
            .subscriptions
            .iter()
            .filter_map(|(alias, channels)| {
                channels.contains_key(&channel_id).then_some(alias.clone())
            })
            .collect();
        aliases.sort();
        aliases
    }
}

pub async fn subscribe(
    client: &Client,
    user_agent: &str,
    state: &SharedState,
    channel_id: u64,
    alias: &str,
    target: PingTarget,
) -> Result<()> {
    let page = page_for_alias(alias).with_context(|| format!("Unknown ping page `{alias}`"))?;
    let channel_id = channel_id.to_string();

    {
        let mut state = state.write().await;
        if let Some(subscription) = state
            .pings
            .subscriptions
            .get_mut(page.alias)
            .and_then(|channels| channels.get_mut(&channel_id))
        {
            subscription.target = Some(target);
            config::save(config::PING_PATH, &state.pings)?;
            return Ok(());
        }
    }

    let latest_revision = fetch_latest_revision(client, user_agent, page).await?;
    let mut state = state.write().await;
    state
        .pings
        .subscriptions
        .entry(page.alias.to_owned())
        .or_default()
        .entry(channel_id)
        .or_insert(PingSubscription {
            cursor: latest_revision,
            target: Some(target),
        });
    config::save(config::PING_PATH, &state.pings)?;
    Ok(())
}

async fn fetch_latest_revision(client: &Client, user_agent: &str, page: PingPage) -> Result<i64> {
    let response: serde_json::Value = client
        .get("https://id.wikipedia.org/w/api.php")
        .query(&[
            ("action", "query"),
            ("prop", "revisions"),
            ("titles", page.title),
            ("rvprop", "ids"),
            ("rvlimit", "1"),
            ("format", "json"),
        ])
        .header("User-Agent", user_agent)
        .send()
        .await
        .context("Requesting current page revision for ping subscription")?
        .error_for_status()
        .context("Wiki API returned an unsuccessful status")?
        .json()
        .await
        .context("Parsing current page revision")?;
    response["query"]["pages"]
        .as_object()
        .and_then(|pages| pages.values().next())
        .and_then(|page| page["revisions"].as_array())
        .and_then(|revisions| revisions.first())
        .and_then(|revision| revision["revid"].as_i64())
        .context("Wiki API response did not contain the page's latest revision ID")
}

pub async fn process_change(
    client: &Client,
    state: &SharedState,
    http: &Http,
    change: &RecentChange,
) -> Result<()> {
    if !change.server_name.eq_ignore_ascii_case("id.wikipedia.org") || change.revision.new <= 0 {
        return Ok(());
    }
    let Some(page) = page_for_title(&change.title) else {
        return Ok(());
    };

    let subscriptions = {
        let state = state.read().await;
        state
            .pings
            .subscriptions
            .get(page.alias)
            .cloned()
            .unwrap_or_default()
    };
    for (channel, subscription) in subscriptions {
        if change.revision.new <= subscription.cursor {
            continue;
        }
        let channel_id = channel
            .parse::<u64>()
            .with_context(|| format!("Invalid ping channel ID `{channel}`"))?;
        let has_report = compare_has_added_marker(
            client,
            &change.server_name,
            subscription.cursor,
            change.revision.new,
            page.marker,
        )
        .await?;
        if has_report {
            let Some(target) = subscription.target else {
                warn!(
                    channel_id,
                    "Report ping subscription has no mention target; resubscribe with role:<ID> or user:<ID>"
                );
                advance_cursor(state, page.alias, &channel, change.revision.new).await?;
                continue;
            };
            if let Err(error) = send_ping(http, channel_id, page, change.revision.new, target).await
            {
                warn!(channel_id, %error, "Could not deliver report ping");
                continue;
            }
        }
        advance_cursor(state, page.alias, &channel, change.revision.new).await?;
    }
    Ok(())
}

async fn compare_has_added_marker(
    client: &Client,
    domain: &str,
    from_revision: i64,
    to_revision: i64,
    marker: &str,
) -> Result<bool> {
    if from_revision <= 0 {
        return Ok(false);
    }
    let response: serde_json::Value = client
        .get(format!("https://{domain}/w/api.php"))
        .query(&[
            ("action", "compare"),
            ("fromrev", &from_revision.to_string()),
            ("torev", &to_revision.to_string()),
            ("prop", "diff"),
            ("format", "json"),
        ])
        .send()
        .await
        .context("Requesting revision comparison for report ping")?
        .error_for_status()
        .context("Wiki API returned an unsuccessful revision comparison status")?
        .json()
        .await
        .context("Parsing revision comparison")?;
    let diff = response["compare"]["*"]
        .as_str()
        .or_else(|| response["compare"]["body"].as_str())
        .context("Revision comparison response did not contain diff HTML")?;
    Ok(added_diff_cells(diff).any(|cell| cell.contains(marker)))
}

fn added_diff_cells(diff: &str) -> impl Iterator<Item = &str> {
    diff.split("<td").filter_map(|cell| {
        let (attributes, content) = cell.split_once('>')?;
        if !attributes.contains("diff-addedline") {
            return None;
        }
        content.split("</td>").next()
    })
}

async fn advance_cursor(
    state: &SharedState,
    alias: &str,
    channel: &str,
    revision: i64,
) -> Result<()> {
    let mut state = state.write().await;
    if let Some(cursor) = state
        .pings
        .subscriptions
        .get_mut(alias)
        .and_then(|channels| channels.get_mut(channel))
    {
        cursor.cursor = revision;
        config::save(config::PING_PATH, &state.pings)?;
    }
    Ok(())
}

async fn send_ping(
    http: &Http,
    channel_id: u64,
    page: PingPage,
    revision: i64,
    target: PingTarget,
) -> Result<()> {
    let page_url = format!(
        "https://id.wikipedia.org/wiki/{}",
        urlencoding::encode(&page.title.replace(' ', "_"))
    );
    let diff_url = format!("https://id.wikipedia.org/w/index.php?diff={revision}&oldid=prev");
    let (mention, allowed_mentions) = match target {
        PingTarget::Role(id) => (
            format!("<@&{id}>"),
            CreateAllowedMentions::new()
                .everyone(false)
                .empty_users()
                .roles([RoleId::new(id)]),
        ),
        PingTarget::User(id) => (
            format!("<@{id}>"),
            CreateAllowedMentions::new()
                .everyone(false)
                .users([UserId::new(id)])
                .empty_roles(),
        ),
    };
    let content = format!(
        "{mention} New report added to [{}]({page_url}). [View the edit]({diff_url})",
        page.title
    );
    ChannelId::new(channel_id)
        .send_message(
            http,
            CreateMessage::new()
                .content(content)
                .allowed_mentions(allowed_mentions),
        )
        .await
        .context("Sending report ping")?;
    Ok(())
}

fn page_for_alias(alias: &str) -> Option<PingPage> {
    PAGES.iter().copied().find(|page| page.alias == alias)
}

fn page_for_title(title: &str) -> Option<PingPage> {
    PAGES
        .iter()
        .copied()
        .find(|page| same_title(page.title, title))
}

fn same_title(left: &str, right: &str) -> bool {
    left.replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        == right
            .replace('_', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
}

pub fn supported_pages() -> &'static [&'static str] {
    &["iptv", "ips"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_added_diff_cells_only() {
        let diff = r#"
          <td class="diff-deletedline"><div>* {{Vandal-m|old}}</div></td>
          <td class="diff-addedline diff-side-added"><div>* {{Vandal-m|new}}</div></td>
          <td class="diff-context"><div>{{IPSstatusentry|context}}</div></td>
        "#;
        assert!(added_diff_cells(diff).any(|cell| cell.contains("* {{Vandal-m|")));
        assert!(!added_diff_cells(diff).any(|cell| cell.contains("IPSstatusentry")));
    }

    #[test]
    fn added_ips_template_matches_its_page_rule() {
        let diff = r#"<td class="diff-addedline diff-side-added"><div>{{IPSstatusentry|Example}}</div></td>"#;
        let page = page_for_alias("ips").unwrap();
        assert!(added_diff_cells(diff).any(|cell| cell.contains(page.marker)));
    }

    #[test]
    fn maps_only_the_two_configured_pages() {
        assert_eq!(
            page_for_title("Wikipedia:Investigasi_pengguna_siluman/Kasus/Sedang_berjalan")
                .unwrap()
                .alias,
            "iptv"
        );
        assert_eq!(
            page_for_title("Wikipedia:Intervensi pengurus terhadap vandalisme")
                .unwrap()
                .alias,
            "ips"
        );
        assert!(page_for_alias("other").is_none());
    }

    #[test]
    fn parses_explicit_user_and_role_targets() {
        assert!(matches!(
            parse_target("role:123").unwrap(),
            PingTarget::Role(123)
        ));
        assert!(matches!(
            parse_target("user:456").unwrap(),
            PingTarget::User(456)
        ));
        assert!(parse_target("here").is_err());
        assert!(parse_target("role:nope").is_err());
        assert!(parse_target("role:0").is_err());
    }

    #[test]
    fn migrates_existing_cursor_only_subscriptions() {
        let store: PingStore =
            serde_json::from_str(r#"{"subscriptions":{"iptv":{"123":42}}}"#).unwrap();
        let subscription = &store.subscriptions["iptv"]["123"];
        assert_eq!(subscription.cursor, 42);
        assert!(subscription.target.is_none());
    }

    #[test]
    fn persists_explicit_ping_targets() {
        let store = PingStore {
            subscriptions: HashMap::from([(
                "iptv".into(),
                HashMap::from([(
                    "123".into(),
                    PingSubscription {
                        cursor: 42,
                        target: Some(PingTarget::Role(456)),
                    },
                )]),
            )]),
        };
        let serialized = serde_json::to_string(&store).unwrap();
        let restored: PingStore = serde_json::from_str(&serialized).unwrap();
        assert!(matches!(
            restored.subscriptions["iptv"]["123"].target,
            Some(PingTarget::Role(456))
        ));
    }
}
