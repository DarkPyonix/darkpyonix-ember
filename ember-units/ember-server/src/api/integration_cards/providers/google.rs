//! Google access tokens for the Calendar and Gmail connections (SPEC FR-S14f).
//!
//! An access token lasts about an hour, so a connection holds what Google renews it with: an OAuth
//! client and a refresh token. The access token is asked for when a call needs one, kept in memory
//! until a minute before it ends, and never written anywhere.

use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio::time::Instant;
use zeroize::Zeroizing;

use super::{read_body, ProviderToken, State};

/// A token is renewed this long before Google ends it, so one does not end on its way.
const RENEW_BEFORE: Duration = Duration::from_secs(60);

/// Where Google's token endpoint, Calendar API and Gmail API are.
pub(in crate::api) struct GoogleApi {
    token: String,
    pub(in crate::api) calendar: String,
    pub(in crate::api) gmail: String,
}

impl Default for GoogleApi {
    fn default() -> Self {
        Self {
            token: "https://oauth2.googleapis.com/token".into(),
            calendar: "https://www.googleapis.com/calendar/v3".into(),
            gmail: "https://gmail.googleapis.com/gmail/v1".into(),
        }
    }
}

impl GoogleApi {
    /// All three under one address, for a mock server.
    pub(in crate::api) fn at(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            token: format!("{base}/token"),
            calendar: format!("{base}/calendar/v3"),
            gmail: format!("{base}/gmail/v1"),
        }
    }
}

/// The `refresh` of a Google connection in the provisioning file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    client_id: String,
    client_secret: ProviderToken,
    refresh_token: ProviderToken,
}

struct AccessToken {
    value: Zeroizing<String>,
    renew_at: Instant,
}

/// A Google connection's credential: the grant, and the access token it last gave.
#[derive(Deserialize)]
#[serde(from = "Grant")]
pub(in crate::api) struct GoogleAuth {
    grant: Grant,
    held: Mutex<Option<AccessToken>>,
}

impl From<Grant> for GoogleAuth {
    fn from(grant: Grant) -> Self {
        Self { grant, held: Mutex::new(None) }
    }
}

#[derive(Deserialize)]
struct Granted {
    access_token: ProviderToken,
    expires_in: u64,
}

#[derive(Deserialize)]
struct Refused {
    error: String,
}

/// The state a refusal of the token endpoint leaves the connection in. A grant that was withdrawn or
/// ended, a client that is gone, or an administrator's block needs the owner; anything else may pass.
fn refusal(status: StatusCode, body: &[u8]) -> State {
    let error = serde_json::from_slice::<Refused>(body).map(|r| r.error).unwrap_or_default();
    match error.as_str() {
        "invalid_grant" | "invalid_client" | "unauthorized_client" | "admin_policy_enforced" => State::ReauthRequired,
        _ if status == StatusCode::UNAUTHORIZED => State::ReauthRequired,
        _ => State::Unavailable,
    }
}

impl GoogleAuth {
    /// The access token to use now. `refused` is one Google just answered 401 to: it is not given
    /// again. Calls that need a new token at the same time wait for one request.
    async fn access_token(&self, client: &Client, api: &GoogleApi, refused: Option<&str>) -> Result<Zeroizing<String>, State> {
        let mut held = self.held.lock().await;
        let usable = |token: &&AccessToken| Instant::now() < token.renew_at && refused != Some(token.value.as_str());
        if let Some(token) = held.as_ref().filter(usable) {
            return Ok(token.value.clone());
        }
        *held = None;
        let mut response = client
            .post(&api.token)
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", self.grant.client_id.as_str()),
                ("client_secret", self.grant.client_secret.as_str()),
                ("refresh_token", self.grant.refresh_token.as_str()),
            ])
            .send()
            .await
            .map_err(|_| State::Unavailable)?;
        let status = response.status();
        let body = Zeroizing::new(read_body(&mut response).await.ok_or(State::Unavailable)?);
        if !status.is_success() {
            return Err(refusal(status, &body));
        }
        let granted: Granted = serde_json::from_slice(&body).map_err(|_| State::Unavailable)?;
        let value = Zeroizing::new(granted.access_token.as_str().to_owned());
        let lasts = Duration::from_secs(granted.expires_in).saturating_sub(RENEW_BEFORE);
        *held = Some(AccessToken { value: value.clone(), renew_at: Instant::now() + lasts });
        Ok(value)
    }

    /// Sends what `request` builds, with the access token. A 401 renews the token and sends it once
    /// more: Google did nothing for a request it answered 401 to.
    pub(in crate::api) async fn send(
        &self,
        client: &Client,
        api: &GoogleApi,
        request: impl Fn() -> RequestBuilder,
    ) -> Result<Response, State> {
        let token = self.access_token(client, api, None).await?;
        let response = request().bearer_auth(token.as_str()).send().await.map_err(|_| State::Unavailable)?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let token = self.access_token(client, api, Some(&token)).await?;
        request().bearer_auth(token.as_str()).send().await.map_err(|_| State::Unavailable)
    }
}
