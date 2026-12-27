use std::time::Duration;

use chrono::{DateTime, NaiveDate, SecondsFormat, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;
use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::{Client, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const READ_DEADLINE: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_CALENDAR_PAGES: usize = 8;

pub(super) mod gmail_summary;
pub(super) mod google;

use google::{GoogleApi, GoogleAuth};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Provider {
    Calendar,
    Slack,
    Discord,
    Gmail,
    /// The server-held GitHub connection of an agent tool set (FR-S14c, INTENT D68).
    Github,
}

impl Provider {
    /// Whether an agent reads private text that others wrote through this provider, a calendar, a
    /// chat or a mailbox. Its tools, reads included, stay closed until the owner opens them at the
    /// project, agent or session level (FR-S14h).
    pub(crate) const fn closed_by_default(self) -> bool {
        !matches!(self, Self::Github)
    }

    /// The provider's name in a sentence for the agent.
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Calendar => "Google Calendar",
            Self::Slack => "Slack",
            Self::Discord => "Discord",
            Self::Gmail => "Gmail",
            Self::Github => "GitHub",
        }
    }

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Calendar => "calendar",
            Self::Slack => "slack",
            Self::Discord => "discord",
            Self::Gmail => "gmail",
            Self::Github => "github",
        }
    }
}

// This configuration belongs to the server. Only Metrics represents provider data sent to clients.
#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum ProvisionedConnection {
    Calendar {
        refresh: GoogleAuth,
        calendar_id: String,
        #[serde(deserialize_with = "parse_time_zone")]
        time_zone: Tz,
    },
    Slack {
        token: ProviderToken,
        #[serde(default)]
        channels: Vec<String>,
        /// Where approvals are posted and who may answer them (FR-S14d); without it the
        /// connection posts no approvals.
        #[serde(default)]
        approvals: Option<SlackApprovals>,
    },
    Discord {
        token: ProviderToken,
        guild_id: String,
        #[serde(default)]
        channel_ids: Vec<String>,
    },
    Gmail {
        refresh: GoogleAuth,
        #[serde(default)]
        weekly_summary: Option<gmail_summary::WeeklySummary>,
    },
    Github {
        token: ProviderToken,
        /// The REST API root, `https://api.github.com` unless the operator names a GitHub
        /// Enterprise Server's (`https://<host>/api/v3`).
        #[serde(default = "github_api_url", deserialize_with = "parse_api_url")]
        api_url: String,
    },
}

/// What the server calls a provider with for an agent's tool (FR-S14c, FR-S14h).
pub(crate) enum AgentConnection<'a> {
    Github { api_url: &'a str, token: &'a str },
    Calendar { google: GoogleAccount<'a>, calendar_id: &'a str },
    Slack { api: &'a Url, token: &'a str },
    Discord { api: &'a str, auth: HeaderValue, guild_id: &'a str, channel_ids: &'a [String] },
    Gmail { google: GoogleAccount<'a> },
}

/// A Google connection's credential with the addresses it is used at.
#[derive(Clone, Copy)]
pub(crate) struct GoogleAccount<'a> {
    auth: &'a GoogleAuth,
    pub(crate) api: &'a GoogleApi,
}

impl GoogleAccount<'_> {
    /// [`GoogleAuth::send`] at this account's addresses.
    pub(crate) async fn send(&self, client: &Client, request: impl Fn() -> RequestBuilder) -> Result<reqwest::Response, State> {
        self.auth.send(client, self.api, request).await
    }
}

/// GitHub's REST API root.
pub(crate) const GITHUB_API_URL: &str = "https://api.github.com";

fn github_api_url() -> String {
    GITHUB_API_URL.to_owned()
}

/// An http or https URL with no user, query or fragment, kept without its trailing slash.
fn parse_api_url<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    let url = Url::parse(&text).map_err(|_| serde::de::Error::custom("invalid GitHub API URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(serde::de::Error::custom("invalid GitHub API URL"));
    }
    Ok(text.trim_end_matches('/').to_owned())
}

/// A GitHub REST request with the server-held token (FR-S14c): the credential goes in the
/// `Authorization` header, marked sensitive, and nowhere else.
pub(crate) fn github_request(
    client: &Client,
    method: reqwest::Method,
    api_url: &str,
    path: &str,
    token: &str,
) -> Option<RequestBuilder> {
    let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    auth.set_sensitive(true);
    Some(client
        .request(method, format!("{api_url}{path}"))
        .header(USER_AGENT, concat!("darkpyonix-ember/", env!("CARGO_PKG_VERSION")))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header(AUTHORIZATION, auth))
}

/// The approval part of a Slack connection (FR-S14d): a Socket Mode app-level token (`xapp-`,
/// scope `connections:write`), the channel ID approvals are posted to, and the Slack user IDs that
/// may answer them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SlackApprovals {
    pub(super) app_token: ProviderToken,
    pub(super) channel: String,
    pub(super) approvers: Vec<String>,
}

#[derive(Deserialize)]
#[serde(try_from = "String")]
pub(super) struct ProviderToken(Zeroizing<String>);

impl TryFrom<String> for ProviderToken {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let value = Zeroizing::new(value);
        if value.is_empty() || value.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return Err("invalid provider token");
        }
        Ok(Self(value))
    }
}

impl ProviderToken {
    pub(super) fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

fn parse_time_zone<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Tz, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(|_| serde::de::Error::custom("invalid calendar time zone"))
}

impl ProvisionedConnection {
    /// The bot token and the provisioned channel ids of a Discord connection.
    pub(super) fn discord(&self) -> Option<(&ProviderToken, &[String])> {
        match self {
            Self::Discord { token, channel_ids, .. } => Some((token, channel_ids)),
            _ => None,
        }
    }

    pub(super) fn provider(&self) -> Provider {
        match self {
            Self::Calendar { .. } => Provider::Calendar,
            Self::Slack { .. } => Provider::Slack,
            Self::Discord { .. } => Provider::Discord,
            Self::Gmail { .. } => Provider::Gmail,
            Self::Github { .. } => Provider::Github,
        }
    }

    /// The connection as an agent's tools use it. `None` for a Discord token that is no header value.
    pub(super) fn agent<'a>(&'a self, slack_api: &'a Url, discord_api: &'a str, google: &'a GoogleApi) -> Option<AgentConnection<'a>> {
        Some(match self {
            Self::Github { token, api_url } => AgentConnection::Github { api_url, token: token.as_str() },
            Self::Calendar { refresh, calendar_id, .. } => {
                AgentConnection::Calendar { google: GoogleAccount { auth: refresh, api: google }, calendar_id }
            }
            Self::Slack { token, .. } => AgentConnection::Slack { api: slack_api, token: token.as_str() },
            Self::Discord { token, guild_id, channel_ids } => {
                AgentConnection::Discord { api: discord_api, auth: discord_auth(token.as_str())?, guild_id, channel_ids }
            }
            Self::Gmail { refresh, .. } => AgentConnection::Gmail { google: GoogleAccount { auth: refresh, api: google } },
        })
    }

    /// The API root and token of a GitHub connection; `None` for any other provider.
    pub(super) fn github(&self) -> Option<(&str, &str)> {
        match self {
            Self::Github { token, api_url } => Some((api_url.as_str(), token.as_str())),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Connected,
    Disconnected,
    ReauthRequired,
    Unavailable,
}

#[derive(Serialize)]
pub(in crate::api) struct Metrics {
    provider: Provider,
    state: State,
    checked_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channels: Option<Vec<String>>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    calendar: Option<CalendarMetrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<gmail_summary::SummaryCard>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    slack: Option<SlackActivity>,
}

/// What Ember recorded doing through a Slack connection (FR-S14d), never read from Slack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(in crate::api) struct SlackActivity {
    pub(in crate::api) notifications_delivered: u64,
    pub(in crate::api) approvals_completed: u64,
}

impl Metrics {
    fn status(provider: Provider, state: State, checked_at: DateTime<Utc>) -> Self {
        Self {
            provider,
            state,
            checked_at: checked_at.timestamp_millis(),
            account: None,
            channels: None,
            calendar: None,
            summary: None,
            slack: None,
        }
    }

    pub(in crate::api) fn with_slack_activity(self, activity: SlackActivity) -> Self {
        Self {
            slack: Some(activity),
            ..self
        }
    }

    /// Adds the Gmail weekly summary's schedule and history (FR-S14g), read from Ember's records.
    pub(in crate::api) fn with_summary(self, summary: Option<gmail_summary::SummaryCard>) -> Self {
        Self { summary, ..self }
    }

    pub(super) fn disconnected(provider: Provider) -> Self {
        Self::status(provider, State::Disconnected, Utc::now())
    }

    fn account(provider: Provider, account: String, channels: Option<Vec<String>>) -> Self {
        Self {
            account: Some(account),
            channels,
            ..Self::status(provider, State::Connected, Utc::now())
        }
    }
}

pub(super) async fn metrics(
    client: &Client,
    slack_api: &Url,
    discord_api: &str,
    google: &GoogleApi,
    connection: &ProvisionedConnection,
) -> Metrics {
    let result = tokio::time::timeout(
        READ_DEADLINE,
        read_connection(client, slack_api, discord_api, google, connection),
    )
    .await;
    match result {
        Ok(Ok(metrics)) => metrics,
        Ok(Err(state)) => Metrics::status(connection.provider(), state, Utc::now()),
        Err(_) => Metrics::status(connection.provider(), State::Unavailable, Utc::now()),
    }
}

async fn read_connection(
    client: &Client,
    slack_api: &Url,
    discord_api: &str,
    google: &GoogleApi,
    connection: &ProvisionedConnection,
) -> Result<Metrics, State> {
    match connection {
        ProvisionedConnection::Calendar {
            refresh,
            calendar_id,
            time_zone,
        } => calendar_metrics(client, google, refresh, calendar_id, *time_zone).await,
        ProvisionedConnection::Slack {
            token, channels, ..
        } => {
            let url = slack_api.join("auth.test").map_err(|_| State::Unavailable)?;
            let auth: SlackAuth = read_json(client.post(url).bearer_auth(token.as_str())).await?;
            Ok(Metrics::account(
                Provider::Slack,
                auth.workspace()?,
                Some(channels.clone()),
            ))
        }
        ProvisionedConnection::Discord {
            token,
            guild_id,
            channel_ids,
        } => discord_metrics(client, discord_api, token.as_str(), guild_id, channel_ids).await,
        ProvisionedConnection::Gmail { refresh, .. } => {
            let request = || {
                client
                    .get(format!("{}/users/me/profile", google.gmail))
                    .query(&[("fields", "emailAddress")])
            };
            let profile: GmailProfile = read_answer(refresh.send(client, google, request).await?).await?;
            Ok(Metrics::account(
                Provider::Gmail,
                profile.email_address,
                None,
            ))
        }
        ProvisionedConnection::Github { token, api_url } => {
            let user: GithubUser = read_json(
                github_request(client, reqwest::Method::GET, api_url, "/user", token.as_str())
                    .ok_or(State::Unavailable)?,
            )
            .await?;
            Ok(Metrics::account(Provider::Github, user.login, None))
        }
    }
}

#[derive(Deserialize)]
struct GithubUser {
    login: String,
}

/// The body of a successful answer, at most [`MAX_RESPONSE_BYTES`]; `None` when it is longer or
/// the connection broke. Shared by the cards and the GitHub tool set (FR-S14c).
pub(crate) async fn read_body(response: &mut reqwest::Response) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

pub(super) async fn read_json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, State> {
    read_answer(request.send().await.map_err(|_| State::Unavailable)?).await
}

/// The JSON of a provider's answer, or the state its failure leaves the connection in.
async fn read_answer<T: DeserializeOwned>(mut response: reqwest::Response) -> Result<T, State> {
    match response.status() {
        StatusCode::UNAUTHORIZED => return Err(State::ReauthRequired),
        status if !status.is_success() => return Err(State::Unavailable),
        _ => {}
    }
    let body = read_body(&mut response).await.ok_or(State::Unavailable)?;
    serde_json::from_slice(&body).map_err(|_| State::Unavailable)
}

#[derive(Deserialize)]
struct SlackAuth {
    ok: bool,
    team: Option<String>,
    error: Option<String>,
}

impl SlackAuth {
    fn workspace(self) -> Result<String, State> {
        if self.ok {
            return self.team.ok_or(State::Unavailable);
        }
        match self.error.as_deref() {
            Some(error) => Err(slack_error_state(error)),
            None => Err(State::Unavailable),
        }
    }
}

/// The state a Slack Web API error leaves the connection in.
pub(crate) fn slack_error_state(error: &str) -> State {
    match error {
        "invalid_auth" | "account_inactive" | "token_revoked" | "token_expired" => {
            State::ReauthRequired
        }
        _ => State::Unavailable,
    }
}

#[derive(Deserialize)]
struct DiscordGuild {
    name: String,
}

#[derive(Deserialize)]
struct DiscordChannel {
    id: String,
    name: String,
}

async fn discord_metrics(
    client: &Client,
    discord_api: &str,
    token: &str,
    guild_id: &str,
    channel_ids: &[String],
) -> Result<Metrics, State> {
    if guild_id.is_empty() || !guild_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(State::Unavailable);
    }
    let url = format!("{discord_api}/guilds/{guild_id}");
    let auth = discord_auth(token).ok_or(State::Unavailable)?;
    let request = |url: &str| discord_request(client.get(url), &auth);
    let guild: DiscordGuild = read_json(request(&url)).await?;
    let channels = if channel_ids.is_empty() {
        Vec::new()
    } else {
        let channels = read_json(request(&format!("{url}/channels"))).await?;
        configured_channels(channel_ids, channels)
    };
    Ok(Metrics::account(
        Provider::Discord,
        guild.name,
        Some(channels),
    ))
}

/// The `Authorization: Bot <token>` header, marked sensitive so it is never logged.
pub(super) fn discord_auth(token: &str) -> Option<HeaderValue> {
    let mut auth = HeaderValue::from_str(&format!("Bot {token}")).ok()?;
    auth.set_sensitive(true);
    Some(auth)
}

/// The headers Discord asks every bot request to carry (User-Agent `DiscordBot (url, version)`).
pub(crate) fn discord_request(request: RequestBuilder, auth: &HeaderValue) -> RequestBuilder {
    request
        .header(
            USER_AGENT,
            concat!(
                "DiscordBot (https://github.com/DarkPyonix/darkpyonix-ember, ",
                env!("CARGO_PKG_VERSION"),
                ")"
            ),
        )
        .header(CONTENT_TYPE, "application/json")
        .header(AUTHORIZATION, auth.clone())
}

fn configured_channels(configured: &[String], channels: Vec<DiscordChannel>) -> Vec<String> {
    let names: std::collections::HashMap<_, _> = channels
        .into_iter()
        .map(|channel| (channel.id, channel.name))
        .collect();
    configured
        .iter()
        .filter_map(|id| names.get(id).cloned())
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GmailProfile {
    email_address: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CalendarPage {
    summary: Option<String>,
    next_page_token: Option<String>,
    #[serde(default)]
    items: Vec<CalendarEvent>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CalendarEvent {
    summary: Option<String>,
    status: Option<String>,
    event_type: Option<String>,
    transparency: Option<String>,
    start: Option<EventTime>,
    end: Option<EventTime>,
    #[serde(default)]
    attendees: Vec<Attendee>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventTime {
    date_time: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attendee {
    #[serde(rename = "self", default)]
    this_calendar: bool,
    #[serde(default)]
    resource: bool,
    response_status: Option<String>,
}

impl CalendarEvent {
    fn kind(&self) -> Option<BlockKind> {
        if self.status.as_deref() == Some("cancelled")
            || self.transparency.as_deref() == Some("transparent")
            || self.attendees.iter().any(|attendee| {
                attendee.this_calendar && attendee.response_status.as_deref() == Some("declined")
            })
        {
            return None;
        }
        match self.event_type.as_deref() {
            Some("focusTime") => Some(BlockKind::Focus),
            None | Some("default")
                if self
                    .attendees
                    .iter()
                    .any(|attendee| !attendee.this_calendar && !attendee.resource) =>
            {
                Some(BlockKind::Meeting)
            }
            _ => None,
        }
    }

    fn block(self, day: &CalendarDay) -> Result<Option<CalendarBlock>, State> {
        let Some(kind) = self.kind() else {
            return Ok(None);
        };
        let start = self.start.and_then(|time| time.date_time);
        let end = self.end.and_then(|time| time.date_time);
        let (Some(start), Some(end)) = (start, end) else {
            return Ok(None);
        };
        let time_zone = day.start.timezone();
        let start = DateTime::parse_from_rfc3339(&start)
            .map_err(|_| State::Unavailable)?
            .with_timezone(&time_zone)
            .max(day.start);
        let end = DateTime::parse_from_rfc3339(&end)
            .map_err(|_| State::Unavailable)?
            .with_timezone(&time_zone)
            .min(day.end);
        if end <= start {
            return Ok(None);
        }
        let title = self.summary.unwrap_or_else(|| match kind {
            BlockKind::Focus => "Focus time".to_owned(),
            BlockKind::Meeting => "Meeting".to_owned(),
        });
        Ok(Some(CalendarBlock {
            start,
            end,
            kind,
            title,
        }))
    }
}

struct CalendarDay {
    date: NaiveDate,
    start: DateTime<Tz>,
    end: DateTime<Tz>,
}

impl CalendarDay {
    fn at(now: DateTime<Utc>, time_zone: Tz) -> Option<Self> {
        let date = now.with_timezone(&time_zone).date_naive();
        Some(Self {
            date,
            start: day_start(date, time_zone)?,
            end: day_start(date.succ_opt()?, time_zone)?,
        })
    }

    fn metrics(
        self,
        account: Option<String>,
        events: Vec<CalendarEvent>,
        checked_at: DateTime<Utc>,
    ) -> Result<Metrics, State> {
        let mut blocks = Vec::new();
        for event in events {
            if let Some(block) = event.block(&self)? {
                blocks.push(block);
            }
        }
        blocks.sort_by_key(|block| block.start);
        let meeting_count = blocks
            .iter()
            .filter(|block| block.kind == BlockKind::Meeting)
            .count();

        // Concurrent focus blocks describe the same time. Count their union once.
        let mut focus_seconds = 0;
        let mut focus_end = self.start;
        for block in blocks.iter().filter(|block| block.kind == BlockKind::Focus) {
            if block.end > focus_end {
                focus_seconds += (block.end - block.start.max(focus_end)).num_seconds();
                focus_end = block.end;
            }
        }
        let calendar = CalendarMetrics {
            time_zone: self.start.timezone().to_string(),
            day: self.date.to_string(),
            meeting_count,
            focus_minutes: focus_seconds / 60,
            timeline: blocks
                .into_iter()
                .map(|block| TimelineEntry {
                    start: timestamp(block.start),
                    end: timestamp(block.end),
                    kind: block.kind,
                    title: block.title,
                })
                .collect(),
        };
        Ok(Metrics {
            account,
            calendar: Some(calendar),
            ..Metrics::status(Provider::Calendar, State::Connected, checked_at)
        })
    }
}

pub(super) fn day_start(date: NaiveDate, time_zone: Tz) -> Option<DateTime<Tz>> {
    let midnight = date.and_hms_opt(0, 0, 0)?;
    // A calendar's civil day starts at its first valid local instant, even if DST skips midnight.
    (0..=24 * 60).find_map(|minute| {
        let local = midnight.checked_add_signed(TimeDelta::minutes(minute))?;
        time_zone.from_local_datetime(&local).earliest()
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum BlockKind {
    Meeting,
    Focus,
}

struct CalendarBlock {
    start: DateTime<Tz>,
    end: DateTime<Tz>,
    kind: BlockKind,
    title: String,
}

#[derive(Serialize)]
struct CalendarMetrics {
    time_zone: String,
    day: String,
    meeting_count: usize,
    focus_minutes: i64,
    timeline: Vec<TimelineEntry>,
}

#[derive(Serialize)]
struct TimelineEntry {
    start: String,
    end: String,
    kind: BlockKind,
    title: String,
}

fn timestamp(date_time: DateTime<Tz>) -> String {
    date_time.to_rfc3339_opts(SecondsFormat::AutoSi, false)
}

async fn calendar_metrics(
    client: &Client,
    google: &GoogleApi,
    refresh: &GoogleAuth,
    calendar_id: &str,
    time_zone: Tz,
) -> Result<Metrics, State> {
    let mut url = Url::parse(&format!("{}/calendars", google.calendar))
        .map_err(|_| State::Unavailable)?;
    url.path_segments_mut()
        .map_err(|_| State::Unavailable)?
        .extend([calendar_id, "events"]);

    let day = CalendarDay::at(Utc::now(), time_zone).ok_or(State::Unavailable)?;
    let start = timestamp(day.start);
    let end = timestamp(day.end);
    let query = [
        ("timeMin", start.as_str()),
        ("timeMax", end.as_str()),
        ("timeZone", time_zone.name()),
        ("singleEvents", "true"),
        ("eventTypes", "default"),
        ("eventTypes", "focusTime"),
        ("maxResults", "250"),
        ("fields", "nextPageToken,summary,items(summary,status,eventType,transparency,start(dateTime),end(dateTime),attendees(self,resource,responseStatus))"),
    ];
    let mut page_token = None;
    let mut account = None;
    let mut events = Vec::new();
    for _ in 0..MAX_CALENDAR_PAGES {
        let request = || {
            let request = client.get(url.clone()).query(&query);
            match &page_token {
                Some(token) => request.query(&[("pageToken", token)]),
                None => request,
            }
        };
        let page: CalendarPage = read_answer(refresh.send(client, google, request).await?).await?;
        account = account.or(page.summary);
        events.extend(page.items);
        page_token = page.next_page_token;
        if page_token.is_none() {
            return day.metrics(account, events, Utc::now());
        }
    }
    // A partial page sequence cannot produce accurate counts.
    Err(State::Unavailable)
}

#[cfg(test)]
mod tests;
