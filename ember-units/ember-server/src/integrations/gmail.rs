//! The Gmail tool set (FR-S14h).
//!
//! | Tool | Write | Gmail call |
//! | ---- | ----- | ---------- |
//! | `list_messages` `{query?, limit?}` | no | `GET /users/me/messages`, then each message's headers |
//! | `get_message` `{id}` | no | `GET /users/me/messages/{id}` |
//! | `send_message` `{to, subject, body}` | yes | `POST /users/me/messages/send` |

use base64::alphabet::URL_SAFE;
use base64::engine::general_purpose::{GeneralPurpose, URL_SAFE_NO_PAD};
use base64::engine::{DecodePaddingMode, GeneralPurposeConfig};
use base64::Engine as _;
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use super::tools::{answer, limit, limit_schema, optional_text, text, Failure, Tool};
use crate::api::integration_cards::{plain_mail, GoogleAccount};

/// The most text of one message an agent is given.
const MAX_TEXT_BYTES: usize = 64 * 1024;
/// How many messages' headers are asked for at a time.
const HEADERS_AT_ONCE: usize = 10;
/// Gmail's parts are base64url, with or without padding.
const PART: GeneralPurpose =
    GeneralPurpose::new(&URL_SAFE, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent));

pub(super) static TOOLS: [Tool; 3] = [
    Tool {
        name: "list_messages",
        description: "List mail, newest first: id, sender, subject, date and a snippet.",
        write: false,
        input_schema: || {
            json!({"type": "object", "properties": {
                "query": {"type": "string", "description": "A Gmail search, such as from:ann is:unread"},
                "limit": limit_schema(),
            }})
        },
    },
    Tool {
        name: "get_message",
        description: "Read one mail: its headers and its plain text, without attachments.",
        write: false,
        input_schema: || {
            json!({"type": "object", "properties": {
                "id": {"type": "string", "description": "Message id, from list_messages"},
            }, "required": ["id"]})
        },
    },
    Tool {
        name: "send_message",
        description: "Send a plain text mail to one address.",
        write: true,
        input_schema: || {
            json!({"type": "object", "properties": {
                "to": {"type": "string", "description": "One mail address"},
                "subject": {"type": "string"},
                "body": {"type": "string"},
            }, "required": ["to", "subject", "body"]})
        },
    },
];

#[derive(Deserialize)]
struct Ids {
    #[serde(default)]
    messages: Vec<Id>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct Message {
    id: String,
    #[serde(default)]
    snippet: String,
    #[serde(default)]
    payload: Part,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Part {
    mime_type: String,
    filename: String,
    headers: Vec<Header>,
    body: PartBody,
    parts: Vec<Part>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PartBody {
    data: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    name: String,
    value: String,
}

impl Part {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.name.eq_ignore_ascii_case(name)).map(|h| h.value.as_str())
    }

    /// The first plain text part that is not an attachment.
    fn plain_text(&self) -> Option<String> {
        if self.mime_type == "text/plain" && self.filename.is_empty() {
            let bytes = PART.decode(self.body.data.as_deref()?).ok()?;
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        self.parts.iter().find_map(Part::plain_text)
    }
}

/// `text` cut at [`MAX_TEXT_BYTES`], and whether it was.
fn cut(mut text: String) -> (String, bool) {
    if text.len() <= MAX_TEXT_BYTES {
        return (text, false);
    }
    let end = (0..=MAX_TEXT_BYTES).rev().find(|i| text.is_char_boundary(*i)).unwrap_or_default();
    text.truncate(end);
    (text, true)
}

struct Mailbox<'a> {
    http: &'a Client,
    google: GoogleAccount<'a>,
}

impl Mailbox<'_> {
    async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T, Failure> {
        let url = format!("{}/users/me/messages{path}", self.google.api.gmail);
        answer(self.google.send(self.http, || self.http.get(&url).query(query)).await?).await
    }

    async fn headers(&self, id: &str) -> Result<Value, Failure> {
        let query = [
            ("format", "metadata"),
            ("metadataHeaders", "From"),
            ("metadataHeaders", "Subject"),
            ("metadataHeaders", "Date"),
            ("fields", "id,snippet,payload/headers"),
        ];
        let m: Message = self.get(&format!("/{id}"), &query).await?;
        let header = |name| m.payload.header(name);
        Ok(json!({"id": m.id, "from": header("From"), "subject": header("Subject"), "date": header("Date"), "snippet": m.snippet}))
    }
}

pub(super) async fn call(http: &Client, google: GoogleAccount<'_>, tool: &str, args: &Value) -> Result<Value, Failure> {
    let mailbox = Mailbox { http, google };
    match tool {
        "list_messages" => {
            let limit = limit(args)?.to_string();
            let mut query = vec![("maxResults", limit.as_str()), ("fields", "messages/id")];
            query.extend(optional_text(args, "query", 1024)?.map(|q| ("q", q)));
            let ids: Ids = mailbox.get("", &query).await?;
            let mut messages = Vec::with_capacity(ids.messages.len());
            for some in ids.messages.chunks(HEADERS_AT_ONCE) {
                let reads: Vec<_> = some.iter().map(|m| mailbox.headers(&m.id)).collect();
                messages.extend(futures::future::try_join_all(reads).await?);
            }
            Ok(json!({"messages": messages}))
        }
        "get_message" => {
            let id = text(args, "id", 64)?;
            if !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(Failure::Arguments);
            }
            let m: Message = mailbox.get(&format!("/{id}"), &[("format", "full"), ("fields", "id,snippet,payload")]).await?;
            let header = |name| m.payload.header(name);
            // A mail with no plain text part has its snippet only.
            let (body, truncated) = m.payload.plain_text().map(cut).map_or((None, false), |(text, cut)| (Some(text), cut));
            Ok(json!({
                "id": m.id, "from": header("From"), "to": header("To"), "subject": header("Subject"), "date": header("Date"),
                "snippet": m.snippet, "text": body, "truncated": truncated,
            }))
        }
        "send_message" => {
            let mail = plain_mail(text(args, "to", 254)?, text(args, "subject", 998)?, text(args, "body", MAX_TEXT_BYTES)?)
                .ok_or(Failure::Arguments)?;
            let url = format!("{}/users/me/messages/send", google.api.gmail);
            let body = json!({"raw": URL_SAFE_NO_PAD.encode(mail)});
            let sent: Id = answer(google.send(http, || http.post(&url).json(&body)).await?).await?;
            Ok(json!({"id": sent.id}))
        }
        _ => Err(Failure::Arguments),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_s14h_a_mail_gives_its_first_plain_text_and_no_attachment() {
        let part: Part = serde_json::from_value(json!({"mimeType": "multipart/mixed", "parts": [
            {"mimeType": "text/plain", "filename": "notes.txt", "body": {"data": "YXR0YWNoZWQ"}},
            {"mimeType": "multipart/alternative", "parts": [
                {"mimeType": "text/plain", "filename": "", "body": {"data": "7JWI64WVIQ=="}},
                {"mimeType": "text/html", "filename": "", "body": {"data": "PGI-"}}
            ]}
        ]}))
        .unwrap();
        assert_eq!(part.plain_text().as_deref(), Some("안녕!"));
        let html: Part = serde_json::from_value(json!({"mimeType": "text/html", "body": {"data": "PGI-"}})).unwrap();
        assert_eq!(html.plain_text(), None);
    }

    #[test]
    fn fr_s14h_a_long_mail_is_cut_between_characters() {
        let (text, truncated) = cut("가".repeat(MAX_TEXT_BYTES));
        assert!(truncated && text.len() <= MAX_TEXT_BYTES && text.chars().all(|c| c == '가'));
        assert_eq!(cut("short".into()), ("short".to_string(), false));
    }
}
