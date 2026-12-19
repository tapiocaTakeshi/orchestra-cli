//! Remote control of Orchestra through the Division relay (`/api/remote-control`).
//!
//! The CLI registers a session and gets a pairing URL. Whoever opens that URL (a phone, another
//! PC) sees what the CLI shows and can send it requests. The relay is plain HTTP polling, so it
//! works through Division's serverless API:
//!
//! - what the CLI shows goes up as [`RemoteEvent`]s, batched by a sender thread;
//! - [`RemoteCommand`]s come down through a long poll on a poller thread.
//!
//! [`RemoteLink`] owns both threads; dropping it turns remote control off on the server.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::Sender;
use std::time::Duration;
use std::time::Instant;

use serde::Deserialize;
use serde::Serialize;

use crate::orchestrate::DivisionRunError;
use crate::orchestrate::error_for_response;

/// How long the server holds a command poll open when nothing is waiting.
const POLL_WAIT_SECONDS: u64 = 20;
const POLL_TIMEOUT: Duration = Duration::from_secs(POLL_WAIT_SECONDS + 30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Events are sent in batches: whatever arrived within this window goes in one request.
const BATCH_WINDOW: Duration = Duration::from_millis(250);
const MAX_BATCH: usize = 400;
/// Events kept while the relay cannot be reached; the oldest are dropped past this.
const MAX_BUFFERED_EVENTS: usize = 5_000;
const RETRY_DELAY: Duration = Duration::from_secs(3);

/// Something the CLI shows, mirrored on the control page.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RemoteEvent {
    /// A finished log line. `kind` is text / info / heading / command / error / user.
    Line { kind: String, text: String },
    /// Text appended to the open log line.
    Stream { text: String },
    /// The plan.
    Steps { steps: Vec<RemoteStep> },
    /// Footer state, and the command awaiting approval, if any.
    Status {
        status: String,
        running: bool,
        #[serde(rename = "applyChanges")]
        apply_changes: bool,
        project: String,
        approval: Option<String>,
    },
    /// The log was cleared.
    Clear {},
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteStep {
    pub role: String,
    pub title: String,
    /// pending / running / done / failed
    pub status: String,
}

/// Something the controller asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCommand {
    /// Run this request, as if it had been typed and Enter pressed.
    Request(String),
    /// The answer to the command approval on screen.
    Approve(bool),
    /// The relay ended this session (turned off elsewhere, or the sign-in is no longer accepted).
    Ended(String),
}

#[derive(Deserialize)]
struct WireCommand {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    data: serde_json::Value,
}

fn parse_command(wire: WireCommand) -> Option<RemoteCommand> {
    match wire.kind.as_str() {
        "request" => {
            let text = wire.data.get("text")?.as_str()?.trim();
            (!text.is_empty()).then(|| RemoteCommand::Request(text.to_string()))
        }
        "approve" => Some(RemoteCommand::Approve(wire.data.get("approve")?.as_bool()?)),
        _ => None,
    }
}

/// Returns a current Division bearer token (refreshed when needed), or `None` when signed out.
pub type TokenSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// What the CLI tells the relay about itself when it registers.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RemoteSessionInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(rename = "projectName", skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
}

/// One registered session on the relay.
#[derive(Clone)]
pub struct RemoteClient {
    client: reqwest::blocking::Client,
    session_url: String,
    tokens: TokenSource,
}

#[derive(Deserialize)]
struct Created {
    id: String,
    url: String,
    /// The URL as QR code rows of '1' (dark) and '0', without the quiet zone.
    #[serde(default)]
    qr: Vec<String>,
}

/// What registering returns: the pairing URL and its QR code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pairing {
    pub url: String,
    /// Rows of dark (`true`) and light modules, without the quiet zone; empty if the server sent none.
    pub qr: Vec<Vec<bool>>,
}

fn parse_qr(rows: &[String]) -> Vec<Vec<bool>> {
    let size = rows.len();
    let square = size >= 21
        && rows
            .iter()
            .all(|row| row.len() == size && row.bytes().all(|b| b == b'0' || b == b'1'));
    if !square {
        return Vec::new();
    }
    rows.iter()
        .map(|row| row.bytes().map(|b| b == b'1').collect())
        .collect()
}

impl RemoteClient {
    /// Registers a session; returns the client and the pairing URL with its QR code.
    pub fn register(
        api_base_url: &str,
        tokens: TokenSource,
        info: &RemoteSessionInfo,
    ) -> Result<(Self, Pairing), DivisionRunError> {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(POLL_TIMEOUT)
            .user_agent(concat!("orchestra-cli/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let base = format!(
            "{}/api/remote-control/sessions",
            api_base_url.trim_end_matches('/')
        );
        let token = tokens().ok_or(DivisionRunError::Unauthorized)?;
        let response = client.post(&base).bearer_auth(token).json(info).send()?;
        let created: Created = error_for_response(response)?.json()?;
        let me = Self {
            client,
            session_url: format!("{base}/{}", created.id),
            tokens,
        };
        let pairing = Pairing {
            qr: parse_qr(&created.qr),
            url: created.url,
        };
        Ok((me, pairing))
    }

    fn token(&self) -> Result<String, DivisionRunError> {
        (self.tokens)().ok_or(DivisionRunError::Unauthorized)
    }

    pub fn post_events(&self, events: &[RemoteEvent]) -> Result<(), DivisionRunError> {
        let response = self
            .client
            .post(format!("{}/events", self.session_url))
            .bearer_auth(self.token()?)
            .json(&serde_json::json!({ "events": events }))
            .send()?;
        error_for_response(response)?;
        Ok(())
    }

    /// Waits up to `wait_seconds` for commands.
    pub fn poll_commands(&self, wait_seconds: u64) -> Result<Vec<RemoteCommand>, DivisionRunError> {
        #[derive(Deserialize)]
        struct Polled {
            #[serde(default)]
            commands: Vec<WireCommand>,
        }
        let response = self
            .client
            .get(format!("{}/commands?wait={wait_seconds}", self.session_url))
            .bearer_auth(self.token()?)
            .send()?;
        let polled: Polled = error_for_response(response)?.json()?;
        Ok(polled
            .commands
            .into_iter()
            .filter_map(parse_command)
            .collect())
    }

    /// Turns remote control off: the pairing URL stops working.
    pub fn close(&self) -> Result<(), DivisionRunError> {
        let response = self
            .client
            .delete(&self.session_url)
            .bearer_auth(self.token()?)
            .timeout(Duration::from_secs(5))
            .send()?;
        error_for_response(response)?;
        Ok(())
    }
}

/// A live remote control session: send events with [`RemoteLink::send`], read commands with
/// [`RemoteLink::try_command`]. Dropping it stops both threads and closes the session.
pub struct RemoteLink {
    pub url: String,
    /// The URL as a QR code (see [`Pairing::qr`]).
    pub qr: Vec<Vec<bool>>,
    client: RemoteClient,
    events: Option<Sender<RemoteEvent>>,
    commands: Receiver<RemoteCommand>,
    stop: Arc<AtomicBool>,
}

impl RemoteLink {
    pub fn start(
        api_base_url: &str,
        tokens: TokenSource,
        info: &RemoteSessionInfo,
    ) -> Result<Self, DivisionRunError> {
        let (client, pairing) = RemoteClient::register(api_base_url, tokens, info)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (events_tx, events_rx) = mpsc::channel();
        let (commands_tx, commands_rx) = mpsc::channel();

        let sender = client.clone();
        let sender_stop = stop.clone();
        std::thread::spawn(move || send_events(&sender, &events_rx, &sender_stop));

        let poller = client.clone();
        let poller_stop = stop.clone();
        std::thread::spawn(move || poll_commands(&poller, &commands_tx, &poller_stop));

        Ok(Self {
            url: pairing.url,
            qr: pairing.qr,
            client,
            events: Some(events_tx),
            commands: commands_rx,
            stop,
        })
    }

    pub fn send(&self, event: RemoteEvent) {
        if let Some(events) = &self.events {
            let _ = events.send(event);
        }
    }

    pub fn try_command(&self) -> Option<RemoteCommand> {
        self.commands.try_recv().ok()
    }
}

impl Drop for RemoteLink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Closing the channel lets the sender flush what is left and exit.
        self.events.take();
        let _ = self.client.close();
    }
}

fn send_events(client: &RemoteClient, events: &Receiver<RemoteEvent>, stop: &AtomicBool) {
    let mut buffer: Vec<RemoteEvent> = Vec::new();
    let mut retry_at: Option<Instant> = None;
    let mut open = true;
    loop {
        if open {
            let wait = if buffer.is_empty() {
                Duration::from_secs(3600)
            } else {
                retry_at.map_or(Duration::ZERO, |at| {
                    at.saturating_duration_since(Instant::now())
                })
            };
            match events.recv_timeout(wait) {
                Ok(event) => {
                    // Take whatever else arrives within the window, so events go in batches.
                    buffer.push(event);
                    let window_end = Instant::now() + BATCH_WINDOW;
                    loop {
                        let left = window_end.saturating_duration_since(Instant::now());
                        match events.recv_timeout(left) {
                            Ok(event) => buffer.push(event),
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => {
                                open = false;
                                break;
                            }
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => open = false,
            }
        }
        if buffer.is_empty() {
            if open {
                continue;
            }
            return;
        }
        if open && retry_at.is_some_and(|at| Instant::now() < at) {
            continue;
        }
        if buffer.len() > MAX_BUFFERED_EVENTS {
            buffer.drain(..buffer.len() - MAX_BUFFERED_EVENTS);
        }
        while !buffer.is_empty() {
            let take = buffer.len().min(MAX_BATCH);
            match client.post_events(&buffer[..take]) {
                Ok(()) => {
                    buffer.drain(..take);
                    retry_at = None;
                }
                // Shutting down: do not hold the program open retrying.
                Err(_) if !open || stop.load(Ordering::SeqCst) => return,
                Err(_) => {
                    retry_at = Some(Instant::now() + RETRY_DELAY);
                    break;
                }
            }
        }
    }
}

fn poll_commands(client: &RemoteClient, commands: &Sender<RemoteCommand>, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        match client.poll_commands(POLL_WAIT_SECONDS) {
            Ok(list) => {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                for command in list {
                    if commands.send(command).is_err() {
                        return;
                    }
                }
            }
            Err(DivisionRunError::Unauthorized) => {
                let _ = commands.send(RemoteCommand::Ended(
                    "Division のサインインが無効になりました。`orchestra login` をやり直してください。"
                        .to_string(),
                ));
                return;
            }
            Err(DivisionRunError::Api {
                status: 404 | 410, ..
            }) => {
                let _ = commands.send(RemoteCommand::Ended(
                    "リモート操作のセッションが終了しました。".to_string(),
                ));
                return;
            }
            Err(_) => std::thread::sleep(RETRY_DELAY),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn events_serialize_as_type_and_data() {
        let line = RemoteEvent::Line {
            kind: "user".to_string(),
            text: "› hi".to_string(),
        };
        assert_eq!(
            serde_json::to_value(&line).unwrap(),
            serde_json::json!({ "type": "line", "data": { "kind": "user", "text": "› hi" } })
        );
        let status = RemoteEvent::Status {
            status: "実行中…".to_string(),
            running: true,
            apply_changes: false,
            project: "site".to_string(),
            approval: None,
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::json!({ "type": "status", "data": {
                "status": "実行中…", "running": true, "applyChanges": false, "project": "site", "approval": null
            } })
        );
        assert_eq!(
            serde_json::to_value(RemoteEvent::Clear {}).unwrap(),
            serde_json::json!({ "type": "clear", "data": {} })
        );
    }

    #[test]
    fn qr_rows_must_be_a_square_of_bits() {
        let row = "1".repeat(21);
        let good: Vec<String> = (0..21).map(|_| row.clone()).collect();
        assert_eq!(parse_qr(&good).len(), 21);
        assert!(parse_qr(&good)[0][0]);
        assert_eq!(parse_qr(&good[..20]), Vec::<Vec<bool>>::new());
        let mut bad = good;
        bad[3] = "2".repeat(21);
        assert_eq!(parse_qr(&bad), Vec::<Vec<bool>>::new());
        assert_eq!(parse_qr(&[]), Vec::<Vec<bool>>::new());
    }

    #[test]
    fn commands_parse_and_unknown_ones_are_skipped() {
        let wire: Vec<WireCommand> = serde_json::from_value(serde_json::json!([
            { "id": "1", "type": "request", "data": { "text": "  build it " } },
            { "id": "2", "type": "request", "data": { "text": "   " } },
            { "id": "3", "type": "approve", "data": { "approve": true } },
            { "id": "4", "type": "something-new", "data": {} },
        ]))
        .unwrap();
        let parsed: Vec<_> = wire.into_iter().filter_map(parse_command).collect();
        assert_eq!(
            parsed,
            vec![
                RemoteCommand::Request("build it".to_string()),
                RemoteCommand::Approve(true)
            ]
        );
    }
}
