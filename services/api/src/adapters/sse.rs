//! Server-sent events, read as the providers' SDKs read them: `event:` and `data:` lines (one
//! space after the colon dropped), several `data:` lines joined with `\n`, a blank line ending
//! the event, `:` comments and other fields ignored, LF, CRLF or CR line ends (also split across
//! network chunks), and an event without its blank line at the end of the body dropped.

use std::collections::VecDeque;

use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt};

use super::http_client::transport_error;
use crate::domain::llm::ProviderError;

/// One event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// The events of a response body. A body that breaks off is a connection error (or a timeout)
/// naming `base_url`.
pub fn sse_events(
    body: impl Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
    base_url: String,
) -> BoxStream<'static, Result<SseEvent, ProviderError>> {
    let state = Reader {
        body: body.boxed(),
        base_url,
        buffer: Vec::new(),
        decoder: Decoder::default(),
        ready: VecDeque::new(),
        ended: false,
    };
    futures::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(event) = state.ready.pop_front() {
                return Some((Ok(event), state));
            }
            if state.ended {
                return None;
            }
            match state.body.next().await {
                Some(Ok(bytes)) => {
                    state.buffer.extend_from_slice(&bytes);
                    state.lines(false);
                }
                Some(Err(error)) => {
                    state.ended = true;
                    state.ready.clear();
                    let error = transport_error(&error, &state.base_url);
                    return Some((Err(error), state));
                }
                None => {
                    state.ended = true;
                    state.lines(true);
                }
            }
        }
    })
    .boxed()
}

struct Reader {
    body: BoxStream<'static, reqwest::Result<Bytes>>,
    base_url: String,
    /// Bytes not yet ended by a line end.
    buffer: Vec<u8>,
    decoder: Decoder,
    ready: VecDeque<SseEvent>,
    ended: bool,
}

impl Reader {
    /// Decodes every complete line. A CR at the end of the buffer waits for the next bytes (it
    /// may be the first half of a CRLF), unless the body has ended.
    fn lines(&mut self, at_end: bool) {
        let mut start = 0;
        let mut index = 0;
        while index < self.buffer.len() {
            let end_length = match self.buffer[index] {
                b'\n' => 1,
                b'\r' => match self.buffer.get(index + 1) {
                    Some(b'\n') => 2,
                    Some(_) => 1,
                    None if at_end => 1,
                    None => break,
                },
                _ => {
                    index += 1;
                    continue;
                }
            };
            let line = String::from_utf8_lossy(&self.buffer[start..index]).into_owned();
            if let Some(event) = self.decoder.line(&line) {
                self.ready.push_back(event);
            }
            index += end_length;
            start = index;
        }
        self.buffer.drain(..start);
        // What is left at the end of the body has no line end: its fields are read, but no
        // blank line dispatches them.
        if at_end && !self.buffer.is_empty() {
            let line = String::from_utf8_lossy(&self.buffer).into_owned();
            self.buffer.clear();
            let _ = self.decoder.line(&line);
        }
    }
}

/// The SDKs' `SSEDecoder`: fields gathered line by line, an event made at a blank line.
#[derive(Default)]
struct Decoder {
    event: Option<String>,
    data: Vec<String>,
    /// Kept across events, as the SDKs keep it.
    last_event_id: Option<String>,
    retry: Option<i64>,
}

impl Decoder {
    fn line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            let nothing = self.event.as_deref().is_none_or(str::is_empty)
                && self.data.is_empty()
                && self.last_event_id.as_deref().is_none_or(str::is_empty)
                && self.retry.is_none();
            if nothing {
                return None;
            }
            let event = SseEvent {
                // `event:` with no name is no event name, as the SDKs' `event or None`.
                event: self.event.take().filter(|name| !name.is_empty()),
                data: self.data.join("\n"),
            };
            self.data.clear();
            self.retry = None;
            return Some(event);
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => self.data.push(value.to_owned()),
            "id" if !value.contains('\0') => self.last_event_id = Some(value.to_owned()),
            "retry" => {
                if let Ok(retry) = value.parse() {
                    self.retry = Some(retry);
                }
            }
            _ => {}
        }
        None
    }
}

/// What a protocol makes of one event: the texts it carries, then whether to go on.
pub(crate) struct Step {
    pub(crate) texts: Vec<String>,
    pub(crate) then: Then,
}

pub(crate) enum Then {
    Continue,
    /// The reply is complete (`[DONE]`): the rest of the body is not read.
    Done,
    /// The provider reported an error in the stream: after it, the stream ends.
    Fail(ProviderError),
}

impl Step {
    pub(crate) fn texts(texts: Vec<String>) -> Self {
        Self {
            texts,
            then: Then::Continue,
        }
    }

    pub(crate) fn skip() -> Self {
        Self::texts(Vec::new())
    }
}

/// A reply's text chunks: `start` sends the request (an error ends the stream at once), then
/// each event of the answer goes through `handle`. After an error the stream ends.
pub(crate) fn text_stream(
    start: futures::future::BoxFuture<'static, Result<reqwest::Response, ProviderError>>,
    base_url: String,
    handle: impl FnMut(SseEvent) -> Step + Send + 'static,
) -> BoxStream<'static, Result<String, ProviderError>> {
    enum Phase {
        Start(futures::future::BoxFuture<'static, Result<reqwest::Response, ProviderError>>),
        Events(BoxStream<'static, Result<SseEvent, ProviderError>>),
        Finished,
    }
    struct State<H> {
        phase: Phase,
        base_url: String,
        handle: H,
        texts: VecDeque<String>,
        failure: Option<ProviderError>,
    }
    let state = State {
        phase: Phase::Start(start),
        base_url,
        handle,
        texts: VecDeque::new(),
        failure: None,
    };
    futures::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(text) = state.texts.pop_front() {
                return Some((Ok(text), state));
            }
            if let Some(error) = state.failure.take() {
                return Some((Err(error), state));
            }
            match std::mem::replace(&mut state.phase, Phase::Finished) {
                Phase::Finished => return None,
                Phase::Start(start) => match start.await {
                    Ok(response) => {
                        let events = sse_events(response.bytes_stream(), state.base_url.clone());
                        state.phase = Phase::Events(events);
                    }
                    Err(error) => state.failure = Some(error),
                },
                Phase::Events(mut events) => match events.next().await {
                    None => {}
                    Some(Err(error)) => state.failure = Some(error),
                    Some(Ok(event)) => {
                        let step = (state.handle)(event);
                        state
                            .texts
                            .extend(step.texts.into_iter().filter(|text| !text.is_empty()));
                        match step.then {
                            Then::Continue => state.phase = Phase::Events(events),
                            Then::Done => {}
                            Then::Fail(error) => state.failure = Some(error),
                        }
                    }
                },
            }
        }
    })
    .boxed()
}
