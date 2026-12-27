//! The Calendar tool set (FR-S14h), on the connection's one calendar.
//!
//! | Tool | Write | Google call |
//! | ---- | ----- | ----------- |
//! | `list_events` `{from, to}` | no | `GET /calendars/{id}/events` |
//! | `create_event` `{title, start, end, description?}` | yes | `POST /calendars/{id}/events` |

use chrono::{DateTime, FixedOffset, TimeDelta};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::tools::{answer, optional_text, text, Failure, Tool};
use crate::api::integration_cards::GoogleAccount;

const MAX_RANGE: TimeDelta = TimeDelta::days(31);

pub(super) static TOOLS: [Tool; 2] = [
    Tool {
        name: "list_events",
        description: "List the calendar's events between two instants, at most 31 days apart and 100 events.",
        write: false,
        input_schema: || {
            json!({"type": "object", "properties": {
                "from": {"type": "string", "description": "RFC 3339 instant with an offset"},
                "to": {"type": "string", "description": "RFC 3339 instant with an offset"},
            }, "required": ["from", "to"]})
        },
    },
    Tool {
        name: "create_event",
        description: "Add an event to the calendar. It invites nobody.",
        write: true,
        input_schema: || {
            json!({"type": "object", "properties": {
                "title": {"type": "string"},
                "start": {"type": "string", "description": "RFC 3339 instant with an offset"},
                "end": {"type": "string", "description": "RFC 3339 instant with an offset"},
                "description": {"type": "string"},
            }, "required": ["title", "start", "end"]})
        },
    },
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    next_page_token: Option<String>,
    #[serde(default)]
    items: Vec<Event>,
}

#[derive(Deserialize)]
struct Event {
    id: String,
    summary: Option<String>,
    location: Option<String>,
    start: Option<When>,
    end: Option<When>,
}

/// A timed event has `dateTime`, an all-day one `date`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct When {
    date_time: Option<String>,
    date: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Created {
    id: String,
    html_link: Option<String>,
}

/// The two instants under `from` and `to`, the second after the first.
fn span(args: &Value, from: &str, to: &str) -> Result<(DateTime<FixedOffset>, DateTime<FixedOffset>), Failure> {
    let instant = |key| DateTime::parse_from_rfc3339(text(args, key, 64)?).map_err(|_| Failure::Arguments);
    let (from, to) = (instant(from)?, instant(to)?);
    (from < to).then_some((from, to)).ok_or(Failure::Arguments)
}

pub(super) async fn call(http: &Client, google: GoogleAccount<'_>, calendar_id: &str, tool: &str, args: &Value) -> Result<Value, Failure> {
    let mut url = Url::parse(&format!("{}/calendars", google.api.calendar)).map_err(|_| Failure::Unreachable)?;
    url.path_segments_mut().map_err(|()| Failure::Unreachable)?.extend([calendar_id, "events"]);
    match tool {
        "list_events" => {
            let (from, to) = span(args, "from", "to")?;
            if to - from > MAX_RANGE {
                return Err(Failure::Arguments);
            }
            let query = [
                ("timeMin", from.to_rfc3339()),
                ("timeMax", to.to_rfc3339()),
                ("singleEvents", "true".into()),
                ("orderBy", "startTime".into()),
                ("maxResults", "100".into()),
                ("fields", "nextPageToken,items(id,summary,location,start,end)".into()),
            ];
            let page: Page = answer(google.send(http, || http.get(url.clone()).query(&query)).await?).await?;
            let at = |when: Option<When>| when.and_then(|w| w.date_time.or(w.date));
            let events: Vec<Value> = page
                .items
                .into_iter()
                .map(|e| json!({"id": e.id, "title": e.summary, "location": e.location, "start": at(e.start), "end": at(e.end)}))
                .collect();
            Ok(json!({"events": events, "more": page.next_page_token.is_some()}))
        }
        "create_event" => {
            let (start, end) = span(args, "start", "end")?;
            let body = json!({
                "summary": text(args, "title", 1024)?,
                "description": optional_text(args, "description", 8192)?,
                "start": {"dateTime": start.to_rfc3339()},
                "end": {"dateTime": end.to_rfc3339()},
            });
            let request = || http.post(url.clone()).query(&[("sendUpdates", "none"), ("fields", "id,htmlLink")]).json(&body);
            let created: Created = answer(google.send(http, request).await?).await?;
            Ok(json!({"id": created.id, "link": created.html_link}))
        }
        _ => Err(Failure::Arguments),
    }
}
