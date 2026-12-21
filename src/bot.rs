use std::sync::Arc;

use anyhow::{Context as _, Result};
use async_trait::async_trait;
use serenity::{
    Client,
    all::{
        ChannelId, Context, CreateAllowedMentions, CreateMessage, EditMessage, EventHandler,
        GatewayIntents, GuildId, Message, MessageId, MessageUpdateEvent, Permissions, Ready,
    },
    http::Http,
};
use tokio::sync::RwLock;
use tracing::{error, info};

use crate::{
    config::{Config, StreamFilter},
    links, ping,
    state::{BotState, SharedState},
};

pub struct Handler {
    pub state: SharedState,
}

#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, _: Context, ready: Ready) {
        info!("Connected to Discord as {}", ready.user.name);
    }

    async fn message(&self, ctx: Context, message: Message) {
        let guild_id = message.guild_id.map(GuildId::get);
        let config = self.state.read().await.effective_config(guild_id);
        if message.author.bot && !config.answer_bots {
            return;
        }

        let command = format!("{}wiki", config.prefix);
        if message.content.starts_with(&command)
            && message.content[command.len()..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
        {
            if let Err(error) = process_command(&ctx, &self.state, &message, &config).await {
                error!(%error, "Command processing failed");
                let _ = send_text(&ctx.http, message.channel_id, &format!("Error: {error}")).await;
            }
            return;
        }

        if let Some(guild_id) = guild_id {
            if let Some(output) = self.transform(&message.content, Some(guild_id)).await {
                match send_text(&ctx.http, message.channel_id, &output).await {
                    Ok(response) => {
                        self.state
                            .write()
                            .await
                            .responses
                            .insert(message.id.get(), response.id.get());
                    }
                    Err(error) => error!(%error, "Could not send transformed wiki links"),
                }
            }
        } else if let Some(output) = self.transform(&message.content, None).await
            && let Err(error) = send_text(&ctx.http, message.channel_id, &output).await
        {
            error!(%error, "Could not send transformed wiki links");
        }
    }

    async fn message_update(
        &self,
        ctx: Context,
        _: Option<Message>,
        new: Option<Message>,
        event: MessageUpdateEvent,
    ) {
        let source_id = event.id.get();
        let response_id = self.state.read().await.responses.get(&source_id).copied();
        let Some(response_id) = response_id else {
            return;
        };
        let Some(message) = new else {
            return;
        };
        let guild_id = message.guild_id.map(GuildId::get);
        let replacement = self.transform(&message.content, guild_id).await;
        let response_id = MessageId::new(response_id);

        match replacement {
            Some(content) => {
                let edit = EditMessage::new().content(content).allowed_mentions(
                    CreateAllowedMentions::new()
                        .everyone(false)
                        .empty_users()
                        .empty_roles(),
                );
                if let Err(error) = message
                    .channel_id
                    .edit_message(&ctx.http, response_id, edit)
                    .await
                {
                    error!(%error, "Could not update transformed wiki links");
                }
            }
            None => {
                if let Err(error) = message
                    .channel_id
                    .delete_message(&ctx.http, response_id)
                    .await
                {
                    error!(%error, "Could not remove stale wiki-link response");
                } else {
                    self.state.write().await.responses.remove(&source_id);
                }
            }
        }
    }

    async fn message_delete(
        &self,
        ctx: Context,
        channel_id: ChannelId,
        deleted_message_id: MessageId,
        _: Option<GuildId>,
    ) {
        let response_id = self
            .state
            .write()
            .await
            .responses
            .remove(&deleted_message_id.get());
        if let Some(response_id) = response_id
            && let Err(error) = channel_id
                .delete_message(&ctx.http, MessageId::new(response_id))
                .await
        {
            error!(%error, "Could not remove deleted message's wiki-link response");
        }
    }
}

impl Handler {
    async fn transform(&self, content: &str, guild_id: Option<u64>) -> Option<String> {
        let state = self.state.read().await;
        let config = state.effective_config(guild_id);
        let result = links::transform(content, &config.wiki, &config.interwiki);
        (result != content).then_some(result)
    }
}

pub async fn start_client(config: &Config, state: SharedState) -> Result<Client> {
    let intents = GatewayIntents::GUILDS
        | GatewayIntents::GUILD_MESSAGES
        | GatewayIntents::DIRECT_MESSAGES
        | GatewayIntents::MESSAGE_CONTENT;
    Client::builder(&config.token, intents)
        .event_handler(Handler { state })
        .await
        .context("Creating Discord client")
}

pub fn shared_state(state: BotState) -> SharedState {
    Arc::new(RwLock::new(state))
}

async fn process_command(
    ctx: &Context,
    state: &SharedState,
    message: &Message,
    config: &Config,
) -> Result<()> {
    let remainder = message.content[format!("{}wiki", config.prefix).len()..].trim();
    let args: Vec<&str> = remainder.split_whitespace().collect();
    let Some(command) = args.first().copied() else {
        send_text(&ctx.http, message.channel_id, &help(config)).await?;
        return Ok(());
    };

    match command {
        "help" => {
            send_text(&ctx.http, message.channel_id, &help(config)).await?;
        }
        "config" => {
            let Some(guild_id) = message.guild_id else {
                send_text(
                    &ctx.http,
                    message.channel_id,
                    "Server settings are only available in a server.",
                )
                .await?;
                return Ok(());
            };
            if !can_manage_guild(ctx, message, guild_id).await {
                send_text(
                    &ctx.http,
                    message.channel_id,
                    "You need Manage Server permission to change settings.",
                )
                .await?;
                return Ok(());
            }
            match args.get(1).copied() {
                Some("set") if args.len() >= 4 => {
                    let value = args[3..].join(" ");
                    state
                        .write()
                        .await
                        .set_override(guild_id.get(), args[2], &value)?;
                    send_text(&ctx.http, message.channel_id, "Server setting saved.").await?;
                }
                Some("reset") if args.len() == 3 => {
                    state
                        .write()
                        .await
                        .reset_override(guild_id.get(), args[2])?;
                    send_text(
                        &ctx.http,
                        message.channel_id,
                        "Server setting reset to the default.",
                    )
                    .await?;
                }
                _ => {
                    send_text(
                        &ctx.http,
                        message.channel_id,
                        "Usage: `!wiki config set <wiki|lang|domain|prefix|answer_bots> <value>` or `!wiki config reset <key>`",
                    )
                    .await?;
                }
            }
        }
        "stream" => {
            let Some(guild_id) = message.guild_id else {
                send_text(
                    &ctx.http,
                    message.channel_id,
                    "Streams can only be managed in a server.",
                )
                .await?;
                return Ok(());
            };
            if !can_manage_guild(ctx, message, guild_id).await {
                send_text(
                    &ctx.http,
                    message.channel_id,
                    "You need Manage Server permission to manage streams.",
                )
                .await?;
                return Ok(());
            }
            handle_stream_command(ctx, state, message, &args).await?;
        }
        "ping" => handle_ping_command(ctx, state, message, &args).await?,
        "tw" => {
            let Some(guild_id) = message.guild_id else {
                send_text(
                    &ctx.http,
                    message.channel_id,
                    "TranslateWiki notifications can only be managed in a server.",
                )
                .await?;
                return Ok(());
            };
            if !can_manage_guild(ctx, message, guild_id).await {
                send_text(
                    &ctx.http,
                    message.channel_id,
                    "You need Manage Server permission to manage notifications.",
                )
                .await?;
                return Ok(());
            }
            match (args.get(1).copied(), args.get(2).copied()) {
                (Some("watch"), Some(language)) => {
                    state
                        .write()
                        .await
                        .subscribe_translatewiki(message.channel_id.get(), language)?;
                    send_text(
                        &ctx.http,
                        message.channel_id,
                        &format!(
                            "Watching TranslateWiki changes for `{}` in this channel.",
                            language.to_ascii_lowercase()
                        ),
                    )
                    .await?;
                }
                (Some("stop"), Some(language)) => {
                    let removed = state
                        .write()
                        .await
                        .unsubscribe_translatewiki(message.channel_id.get(), language)?;
                    let response = if removed {
                        format!(
                            "Stopped TranslateWiki notifications for `{}`.",
                            language.to_ascii_lowercase()
                        )
                    } else {
                        "There was no TranslateWiki subscription for this channel and language."
                            .into()
                    };
                    send_text(&ctx.http, message.channel_id, &response).await?;
                }
                _ => {
                    send_text(
                        &ctx.http,
                        message.channel_id,
                        "Usage: `!wiki tw watch <language>` or `!wiki tw stop <language>`",
                    )
                    .await?;
                }
            }
        }
        _ => {
            send_text(&ctx.http, message.channel_id, &help(config)).await?;
        }
    }
    Ok(())
}

async fn handle_stream_command(
    ctx: &Context,
    state: &SharedState,
    message: &Message,
    args: &[&str],
) -> Result<()> {
    match (args.get(1).copied(), args.get(2).copied()) {
        (Some("open"), Some("title")) if args.len() >= 4 => {
            let (target, filters) = split_stream_target_and_filters(&args[3..]);
            let title = target.join(" ");
            if title.is_empty() {
                anyhow::bail!("A page title is required");
            }
            let filter = parse_stream_filter(filters)?;
            let mut filter = filter;
            filter.domain = state
                .read()
                .await
                .effective_config(message.guild_id.map(GuildId::get))
                .domain;
            let key = format!("title:{title}");
            state
                .write()
                .await
                .open_stream(key, message.channel_id.get(), filter)?;
            send_text(
                &ctx.http,
                message.channel_id,
                &format!("Watching Wikimedia edits to `{title}` in this channel."),
            )
            .await?;
        }
        (Some("open"), Some("namespace")) if args.len() >= 4 => {
            let (target, filters) = split_stream_target_and_filters(&args[3..]);
            if target.len() != 1 {
                anyhow::bail!("A namespace stream takes one numeric namespace ID");
            }
            let namespace = target[0]
                .parse::<i64>()
                .context("Namespace must be a numeric MediaWiki namespace ID")?;
            let filter = parse_stream_filter(filters)?;
            let mut filter = filter;
            filter.domain = state
                .read()
                .await
                .effective_config(message.guild_id.map(GuildId::get))
                .domain;
            let key = format!("namespace:{namespace}");
            state
                .write()
                .await
                .open_stream(key, message.channel_id.get(), filter)?;
            send_text(
                &ctx.http,
                message.channel_id,
                &format!("Watching Wikimedia namespace `{namespace}` in this channel."),
            )
            .await?;
        }
        (Some("close"), Some("title")) if args.len() >= 4 => {
            let key = format!("title:{}", args[3..].join(" "));
            let removed = state
                .write()
                .await
                .close_stream(&key, message.channel_id.get())?;
            let result = if removed {
                "Stream closed."
            } else {
                "No matching stream was open in this channel."
            };
            send_text(&ctx.http, message.channel_id, result).await?;
        }
        (Some("close"), Some("namespace")) if args.len() == 4 => {
            let key = format!("namespace:{}", args[3]);
            let removed = state
                .write()
                .await
                .close_stream(&key, message.channel_id.get())?;
            let result = if removed {
                "Stream closed."
            } else {
                "No matching stream was open in this channel."
            };
            send_text(&ctx.http, message.channel_id, result).await?;
        }
        (Some("list"), _) => {
            let state = state.read().await;
            let mut entries = Vec::new();
            for (key, channels) in &state.streams.subscriptions {
                if let Some(filter) = channels.get(&message.channel_id.get().to_string()) {
                    entries.push(format!(
                        "{key} (domain={}, bot={}, minor={}, type={})",
                        filter.domain, filter.bot, filter.minor, filter.change_type
                    ));
                }
            }
            entries.sort();
            let result = if entries.is_empty() {
                "There are no Wikimedia change streams in this channel.".to_owned()
            } else {
                format!("Streams in this channel:\n{}", entries.join("\n"))
            };
            send_text(&ctx.http, message.channel_id, &result).await?;
        }
        _ => {
            send_text(
                &ctx.http,
                message.channel_id,
                "Usage: `!wiki stream open title <page> --key=value ...`, `!wiki stream open namespace <id> --key=value ...` (or `-- key=value`), `!wiki stream close title <page>`, `!wiki stream close namespace <id>`, or `!wiki stream list`",
            )
            .await?;
        }
    }
    Ok(())
}

async fn handle_ping_command(
    ctx: &Context,
    state: &SharedState,
    message: &Message,
    args: &[&str],
) -> Result<()> {
    let Some(guild_id) = message.guild_id else {
        send_text(
            &ctx.http,
            message.channel_id,
            "Report pings can only be managed in a server.",
        )
        .await?;
        return Ok(());
    };
    if !can_manage_guild(ctx, message, guild_id).await {
        send_text(
            &ctx.http,
            message.channel_id,
            "You need Manage Server permission to manage report pings.",
        )
        .await?;
        return Ok(());
    }

    match (args.get(1).copied(), args.get(2).copied()) {
        (Some("subscribe"), Some(alias)) if args.len() == 4 => {
            if !ping::supported_pages().contains(&alias) {
                anyhow::bail!("Unknown ping page `{alias}`. Supported pages: iptv, ips");
            }
            let target = ping::parse_target(args[3])?;
            let user_agent = state.read().await.config.user_agent.clone();
            let client = reqwest::Client::builder()
                .user_agent(&user_agent)
                .build()
                .context("Creating Wiki API client for report subscription")?;
            ping::subscribe(
                &client,
                &user_agent,
                state,
                message.channel_id.get(),
                alias,
                target,
            )
            .await?;
            send_text(
                &ctx.http,
                message.channel_id,
                &format!("Subscribed this channel to `{alias}` reports with the configured mention target."),
            )
            .await?;
        }
        (Some("unsubscribe"), Some(alias)) => {
            if !ping::supported_pages().contains(&alias) {
                anyhow::bail!("Unknown ping page `{alias}`. Supported pages: iptv, ips");
            }
            let removed = state
                .write()
                .await
                .pings
                .unsubscribe(alias, message.channel_id.get())?;
            let response = if removed {
                format!("Unsubscribed this channel from `{alias}` reports.")
            } else {
                format!("This channel was not subscribed to `{alias}` reports.")
            };
            send_text(&ctx.http, message.channel_id, &response).await?;
        }
        (Some("list"), _) => {
            let aliases = state
                .read()
                .await
                .pings
                .list_for_channel(message.channel_id.get());
            let response = if aliases.is_empty() {
                "This channel has no report-ping subscriptions. Supported pages: `iptv`, `ips`."
                    .to_owned()
            } else {
                format!(
                    "Report-ping subscriptions in this channel: {}",
                    aliases.join(", ")
                )
            };
            send_text(&ctx.http, message.channel_id, &response).await?;
        }
        _ => {
            send_text(
                &ctx.http,
                message.channel_id,
                "Usage: `!wiki ping subscribe <iptv|ips> <role|user>:<ID>`, `!wiki ping unsubscribe <iptv|ips>`, or `!wiki ping list`",
            )
            .await?;
        }
    }
    Ok(())
}

fn split_stream_target_and_filters<'a>(arguments: &'a [&'a str]) -> (&'a [&'a str], &'a [&'a str]) {
    let Some(separator) = arguments
        .iter()
        .position(|argument| argument.starts_with("--"))
    else {
        return (arguments, &[]);
    };

    let filter_start = if arguments[separator] == "--" {
        separator + 1
    } else {
        separator
    };
    (&arguments[..separator], &arguments[filter_start..])
}

fn parse_stream_filter(arguments: &[&str]) -> Result<StreamFilter> {
    let mut filter = StreamFilter::default();
    for argument in arguments {
        let argument = argument.strip_prefix("--").unwrap_or(argument);
        if argument.is_empty() {
            continue;
        }
        let (key, value) = argument.split_once('=').with_context(|| {
            format!("Expected a stream filter as `key=value`, got `{argument}`")
        })?;
        match key {
            "bot" => filter.bot = value.parse().context("`bot` must be true or false")?,
            "minor" => filter.minor = value.parse().context("`minor` must be true or false")?,
            "in_title" => filter.in_title = value.to_owned(),
            "in_comment" => filter.in_comment = value.to_owned(),
            "diff_length" => {
                filter.diff_length = value
                    .parse()
                    .context("`diff_length` must be a non-negative number of bytes")?;
                anyhow::ensure!(filter.diff_length >= 0, "`diff_length` cannot be negative");
            }
            "patrolled" if matches!(value, "any" | "patrolled" | "unpatrolled") => {
                filter.patrolled = value.to_owned();
            }
            "type" if matches!(value, "any" | "edit" | "new") => {
                filter.change_type = value.to_owned();
            }
            "patrolled" => anyhow::bail!("`patrolled` must be any, patrolled, or unpatrolled"),
            "type" => anyhow::bail!("`type` must be any, edit, or new"),
            _ => anyhow::bail!("Unknown stream filter `{key}`"),
        }
    }
    Ok(filter)
}

async fn can_manage_guild(ctx: &Context, message: &Message, guild_id: GuildId) -> bool {
    let Ok(member) = guild_id.member(&ctx.http, message.author.id).await else {
        return false;
    };
    let Ok(guild) = guild_id.to_partial_guild(&ctx.http).await else {
        return false;
    };
    let Ok(channel) = message.channel_id.to_channel(&ctx.http).await else {
        return false;
    };
    let Some(channel) = channel.guild() else {
        return false;
    };
    guild
        .user_permissions_in(&channel, &member)
        .contains(Permissions::MANAGE_GUILD)
}

pub async fn send_text(http: &Http, channel_id: ChannelId, content: &str) -> Result<Message> {
    channel_id
        .send_message(
            http,
            CreateMessage::new().content(content).allowed_mentions(
                CreateAllowedMentions::new()
                    .everyone(false)
                    .empty_users()
                    .empty_roles(),
            ),
        )
        .await
        .context("Sending Discord message")
}

fn help(config: &Config) -> String {
    format!(
        "I turn `[[wiki links]]` and `{{{{templates}}}}` into links.\n\
         Commands use `{}` as the prefix:\n\
         `{}wiki config set <key> <value>` / `{}wiki config reset <key>` (Manage Server)\n\
         `{}wiki stream open|close title <page>` or `namespace <id>`; `{}wiki stream list`\n\
         `{}wiki ping subscribe <iptv|ips> <role|user>:<ID>`; `{}wiki ping unsubscribe|list`\n\
         `{}wiki tw watch|stop <language>` (Manage Server)",
        config.prefix,
        config.prefix,
        config.prefix,
        config.prefix,
        config.prefix,
        config.prefix,
        config.prefix,
        config.prefix,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_stream_filters() {
        let filter = parse_stream_filter(&[
            "bot=true",
            "minor=false",
            "in_title=example",
            "in_comment=typo",
            "diff_length=10",
            "patrolled=unpatrolled",
            "type=edit",
        ])
        .unwrap();
        assert!(filter.bot);
        assert!(!filter.minor);
        assert_eq!(filter.in_title, "example");
        assert_eq!(filter.in_comment, "typo");
        assert_eq!(filter.diff_length, 10);
        assert_eq!(filter.patrolled, "unpatrolled");
        assert_eq!(filter.change_type, "edit");
    }

    #[test]
    fn parses_double_dash_key_value_filter_tokens() {
        let args = ["Main", "Page", "--bot=true", "--type=edit"];
        let (target, filters) = split_stream_target_and_filters(&args);
        assert_eq!(target.join(" "), "Main Page");
        let filter = parse_stream_filter(filters).unwrap();
        assert!(filter.bot);
        assert_eq!(filter.change_type, "edit");
    }

    #[test]
    fn parses_legacy_separated_stream_filter_tokens() {
        let args = ["Main", "Page", "--", "bot=true", "type=edit"];
        let (target, filters) = split_stream_target_and_filters(&args);
        assert_eq!(target.join(" "), "Main Page");
        let filter = parse_stream_filter(filters).unwrap();
        assert!(filter.bot);
        assert_eq!(filter.change_type, "edit");
    }

    #[test]
    fn rejects_invalid_stream_filters() {
        assert!(parse_stream_filter(&["type=move"]).is_err());
        assert!(parse_stream_filter(&["diff_length=-2"]).is_err());
        assert!(parse_stream_filter(&["unknown=value"]).is_err());
    }
}
