# Lenabot

A Rust Discord bot inspired by [DiscordWikiBot](https://github.com/stjohann/DiscordWikiBot). It expands MediaWiki-style `[[page]]` and `{{template}}` syntax, and can send Wikimedia EventStreams and TranslateWiki change notifications. It is a single Rust executable binary, on first launch it creates the JSON configuration and state files in the current directory.

## Build and first run

You need Rust or Cargo to build the executable and a Discord application bot token. The bot needs the `Message Content` privileged gateway intent enabled in the Discord Developer Portal, plus permission to view and send messages in the channels where it will be used.

```sh
cargo build --release
./target/release/lenabot
```

The first launch writes `config.json`, `overrides.json`, `eventStreams.json`, and `translatewiki.json`, then exits with instructions. Add your private token to `config.json`:

```json
{
  "token": "DISCORD_BOT_TOKEN",
  "prefix": "!",
  "user_agent": "Lenabot/0.1.0 (https://github.com/idwikipediaorg/lenabot)",
  "repo": "https://github.com/idwikipediaorg/lenabot",
  "answer_bots": false,
  "domain": "id.wikipedia.org",
  "lang": "id",
  "wiki": "https://id.wikipedia.org/wiki/$1",
  "interwiki": {},
  "translatewiki_channel": null,
  "translatewiki_lang": null
}
```

Keep the token private. The bot uses the configured User-Agent for MediaWiki services. `wiki` must contain `$1`, which is replaced with the URL-encoded page title. Optional `interwiki` entries map a prefix to another URL template, for example `"en": "https://en.wikipedia.org/wiki/$1"`.

## Features and commands

- Messages containing `[[Page title]]` or `[[Page title|label]]` are followed by `URL: <clickable label>` links. `{{Template name}}` uses the same format and links to the `Template:` namespace.
- Inline and fenced code, and escaped link openers (`\[[...]]` / `\{{...}}`), are left as written. Bot responses are updated or removed when the source message is edited or deleted.
- Wikimedia stream alerts use a teal Discord embed with the page/revision links, byte delta, editor talk/contributions links, edit summary, and event timestamp.
- Server managers can set per-server `wiki`, `domain`, `prefix`, and `answer_bots` values. `lang` is retained in configuration for future localization but does not currently change the English command text. Available commands use the configured prefix:

```text
!wiki help
!wiki config set wiki https://en.wikipedia.org/wiki/$1
!wiki config reset wiki
!wiki stream open title Main Page
!wiki stream open namespace 0
!wiki stream list
!wiki stream close title Main Page
!wiki ping subscribe iptv role:123456789012345678
!wiki ping subscribe ips user:123456789012345678
!wiki ping list
!wiki ping unsubscribe iptv
!wiki tw watch fr
!wiki tw stop fr
```

Stream and TranslateWiki subscriptions are configured for the channel where the command is run. `!wiki stream ...` and `!wiki tw ...` require Manage Server permission. Stream title/namespace subscriptions match edits on the server's `domain` setting; it must be a Wikimedia project. A namespace subscription is still limited to that namespace (`0` is article/content pages; `4` is Wikipedia pages). `bot=true` includes bot edits alongside regular edits; it does not widen the page or namespace scope. Stream filters accept either `--key=value` or `-- key=value`, for example `!wiki stream open title Main Page --bot=true --type=edit --in_title=Main`. Supported keys are `bot`, `minor`, `in_title`, `in_comment`, `diff_length`, `patrolled` (`any`, `patrolled`, or `unpatrolled`), and `type` (`any`, `edit`, or `new`). `!wiki stream list` shows the saved domain and main filter values for each channel subscription. TranslateWiki notifications poll the language-specific message collection once per minute. Set both `translatewiki_channel` and `translatewiki_lang` in `config.json` to add a default subscription at startup.

Bot command/help text is currently English; localized strings from the original bot have not been ported yet. The `lang` setting is retained in configuration for compatibility and future localization.

Report pings are managed per channel by a server manager and stored in `pingSubscriptions.json`. Subscribe with a role or user ID, such as `!wiki ping subscribe iptv role:123456789012345678` or `!wiki ping subscribe ips user:123456789012345678`; repeating subscribe updates the mention target without resetting its revision cursor. `iptv` watches the ongoing sockpuppet-investigation page for added `* {{Vandal-m|` lines; `ips` watches the vandalism-intervention page for added `{{IPSstatusentry|` lines. Each new subscription starts from the page's current revision so it does not alert for earlier reports. Matching additions mention only the configured role or user, with links to the page and edit. The bot needs permission to mention the configured role, and the role/user ID must belong to the server.

`overrides.json`, `eventStreams.json`, `translatewiki.json`, and `pingSubscriptions.json` are created automatically and persist server settings, stream subscriptions, and per-channel notification cursors. Keep these files in the bot's working directory and back them up with the config.
