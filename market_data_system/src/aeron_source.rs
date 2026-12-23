//! Aeron multicast ingestion for the demo service.
//!
//! The engine publishes one wire-v6 stream per product (2001–2007). This source
//! creates one subscription per stream in a `spawn_blocking` task (rusteron
//! handles stay off the Tokio worker threads), decodes frames and feeds the
//! assembler through a bounded channel. A full instance can therefore run next to each
//! other and scale out without touching the engine.

use std::ffi::CString;
use std::io;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::time::Duration;
use std::time::Instant;

use futures_util::Stream;
use rusteron_client::Aeron;
use rusteron_client::AeronContext;
use rusteron_client::AeronExclusivePublication;
use rusteron_client::AeronFragmentAssembler;
use rusteron_client::AeronFragmentHandlerCallback;
use rusteron_client::AeronHeader;
use rusteron_client::AeronSubscription;
use rusteron_client::Handler;
use rusteron_client::Handlers;
use rusteron_media_driver::testing::EmbeddedDriver;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio_stream::wrappers::ReceiverStream;

use matchengine_raft::market_data::request;
use matchengine_raft::market_data::request::SnapshotRequest;
use matchengine_raft::market_data::wire;

use crate::config::AeronSpec;
use crate::source::BoxedSource;
use crate::source::Item;
use crate::source::SnapshotRequester;
use crate::source::SourceError;

/// Streams published by the engine: 2001 TRADE .. 2007 BAR.
const STREAM_COUNT: u16 = 7;

/// The Aero source plus the handle that asks the engine for snapshots.
pub struct AeronSource {
    /// Decoded feed frames.
    pub frames: BoxedSource,
    /// Snapshot-request sender for stream 2010.
    pub requester: SnapshotRequester,
}

/// Receiver stream for decoded frames. Dropping it closes the bounded frame
/// channel and waits for the blocking source worker to release its Aeron
/// client (and embedded driver, when owned) before returning.
struct AeronFrameStream {
    inner: Option<ReceiverStream<Item>>,
    done: Option<std::sync::mpsc::Receiver<()>>,
}

impl Stream for AeronFrameStream {
    type Item = Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.as_mut() {
            Some(inner) => Pin::new(inner).poll_next(cx),
            None => Poll::Ready(None),
        }
    }
}

impl Drop for AeronFrameStream {
    fn drop(&mut self) {
        // Drop the receiver first so the worker's next blocking_send/is_closed
        // check sees the closed channel and exits its poll loop.
        drop(self.inner.take());
        if let Some(done) = self.done.take() {
            let _ = done.recv_timeout(Duration::from_secs(6));
        }
    }
}

/// Connects to (or embeds) a media driver and subscribes to all feed streams.
pub async fn aeron_source(aeron: &AeronSpec) -> io::Result<BoxedSource> {
    Ok(aeron_source_with_requester(aeron, 0).await?.frames)
}

/// Like [`aeron_source`], also returning the stream-2010 request handle.
pub async fn aeron_source_with_requester(
    aeron: &AeronSpec,
    symbol_id: u32,
) -> io::Result<AeronSource> {
    let channel = aeron.channel.clone();
    let stream_base = aeron.stream_base;
    let dir = aeron.dir.clone();
    let embedded = aeron.embedded;
    let (requester, request_rx) = SnapshotRequester::channel(symbol_id);

    let (tx, rx) = mpsc::channel::<Item>(8_192);
    let (ready_tx, ready_rx) = oneshot::channel();
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
    // rusteron handles are `!Send`, so the blocking source owns them inside a
    // `spawn_blocking` closure instead of a Tokio task.
    tokio::task::spawn_blocking(move || {
        run(
            channel,
            stream_base,
            dir,
            embedded,
            tx,
            request_rx,
            ready_tx,
            symbol_id,
        );
        let _ = done_tx.send(());
    });

    match ready_rx.await {
        Ok(Ok(())) => Ok(AeronSource {
            frames: Box::new(AeronFrameStream {
                inner: Some(ReceiverStream::new(rx)),
                done: Some(done_rx),
            }),
            requester,
        }),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(io::Error::other("Aeron source task stopped during setup")),
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    channel: String,
    stream_base: u16,
    dir: Option<String>,
    embedded: bool,
    tx: mpsc::Sender<Item>,
    request_rx: std::sync::mpsc::Receiver<SnapshotRequest>,
    ready: oneshot::Sender<io::Result<()>>,
    symbol_id: u32,
) {
    match setup(channel, stream_base, dir.as_deref(), embedded, tx) {
        Ok((driver, aeron, subscriptions, tx, channel, request_stream, client_dir)) => {
            let _ = ready.send(Ok(()));
            poll_loop(
                driver,
                Some(aeron),
                subscriptions,
                tx,
                channel,
                stream_base,
                request_stream,
                client_dir,
                request_rx,
                embedded,
                dir,
                symbol_id,
            );
        }
        Err(error) => {
            let _ = ready.send(Err(error));
        }
    }
}

type Setup = (
    Option<EmbeddedDriver>,
    Aeron,
    Vec<AeronSubscription>,
    mpsc::Sender<Item>,
    CString,
    u16,
    Option<String>,
);

fn setup(
    channel: String,
    stream_base: u16,
    dir: Option<&str>,
    embedded: bool,
    tx: mpsc::Sender<Item>,
) -> io::Result<Setup> {
    let driver = if embedded {
        Some(match dir {
            Some(dir) => {
                let dir = CString::new(dir).map_err(|error| {
                    io::Error::new(io::ErrorKind::InvalidInput, format!("Aeron dir: {error}"))
                })?;
                EmbeddedDriver::launch_with(move |context| {
                    context.set_dir(dir.as_c_str())?;
                    Ok(())
                })
                .map_err(|error| io::Error::other(format!("start embedded driver: {error}")))?
            }
            None => EmbeddedDriver::launch()
                .map_err(|error| io::Error::other(format!("start embedded driver: {error}")))?,
        })
    } else {
        None
    };
    let effective_dir = driver
        .as_ref()
        .map(|driver| driver.dir().to_string())
        .or_else(|| dir.map(str::to_string))
        .or_else(|| std::env::var("AERON_DIR").ok());

    let aeron = new_client(effective_dir.as_deref())?;

    let channel = CString::new(channel).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Aeron channel: {error}"),
        )
    })?;
    let subscriptions = add_subscriptions(&aeron, &channel, stream_base, Duration::from_secs(5))?;
    let request_stream = stream_base
        .checked_add(request::STREAM_OFFSET)
        .ok_or_else(|| io::Error::other("Aeron request stream id overflow"))?;
    Ok((
        driver,
        aeron,
        subscriptions,
        tx,
        channel,
        request_stream,
        effective_dir,
    ))
}

fn new_client(dir: Option<&str>) -> io::Result<Aeron> {
    let context =
        AeronContext::new().map_err(|error| io::Error::other(format!("Aeron context: {error}")))?;
    // Aeron's C default error handler calls exit(EXIT_FAILURE). A driver
    // shutdown/timeout is a recoverable transport fault here: surface it to the
    // watchdog/resubscribe path instead of terminating the whole service.
    context
        .set_error_handler(Some(|error_code: i32, message: &str| {
            tracing::error!(error_code, message, "Aeron client error");
        }))
        .map_err(|error| io::Error::other(format!("Aeron error handler: {error}")))?;
    if let Some(dir) = dir {
        let dir = CString::new(dir).map_err(|error| {
            io::Error::new(io::ErrorKind::InvalidInput, format!("Aeron dir: {error}"))
        })?;
        context
            .set_dir(dir.as_c_str())
            .map_err(|error| io::Error::other(format!("Aeron dir: {error}")))?;
    }
    let aeron =
        Aeron::new(&context).map_err(|error| io::Error::other(format!("Aeron client: {error}")))?;
    aeron
        .start()
        .map_err(|error| io::Error::other(format!("Aeron start: {error}")))?;
    Ok(aeron)
}

fn add_subscriptions(
    aeron: &Aeron,
    channel: &CString,
    stream_base: u16,
    timeout: Duration,
) -> io::Result<Vec<AeronSubscription>> {
    let mut subscriptions = Vec::with_capacity(usize::from(STREAM_COUNT));
    for offset in 0..STREAM_COUNT {
        let stream = stream_base
            .checked_add(offset)
            .ok_or_else(|| io::Error::other("Aeron stream id overflow"))?;
        let subscription = aeron
            .async_add_subscription(
                channel.as_c_str(),
                i32::from(stream),
                Handlers::NONE,
                Handlers::NONE,
            )
            .and_then(|poller| poller.poll_blocking(timeout))
            .map_err(|error| io::Error::other(format!("subscribe to stream {stream}: {error}")))?;
        subscriptions.push(subscription);
    }
    Ok(subscriptions)
}

/// Decodes one complete (possibly reassembled) Aeron message.
struct FrameSink {
    stream: u16,
    symbol_id: u32,
    tx: mpsc::Sender<Item>,
}

impl AeronFragmentHandlerCallback for FrameSink {
    fn handle_aeron_fragment_handler(&mut self, buffer: &[u8], _header: AeronHeader) {
        let item = decode_aeron_frame(self.stream, self.symbol_id, buffer)
            .map_err(SourceError::into_io_error);
        // The bounded channel is the backpressure point; a slow assembler
        // slows this thread and Aeron flow control follows.
        let _ = self.tx.blocking_send(item);
    }
}

/// One fragment assembler per stream subscription. Messages larger than the
/// Aeron MTU (for example 20-level depth snapshots) arrive as multiple
/// fragments and must be reassembled before wire decoding.
struct StreamDecoder {
    assembler: Handler<AeronFragmentAssembler>,
    _delegate: Handler<FrameSink>,
}

fn build_decoders(
    stream_base: u16,
    symbol_id: u32,
    tx: mpsc::Sender<Item>,
) -> io::Result<Vec<StreamDecoder>> {
    let mut decoders = Vec::with_capacity(usize::from(STREAM_COUNT));
    for offset in 0..STREAM_COUNT {
        let stream = stream_base
            .checked_add(offset)
            .ok_or_else(|| io::Error::other("Aeron stream id overflow"))?;
        let (assembler, delegate) = Handler::with_fragment_assembler(FrameSink {
            stream,
            symbol_id,
            tx: tx.clone(),
        })
        .map_err(|error| io::Error::other(format!("create Aeron fragment assembler: {error}")))?;
        decoders.push(StreamDecoder {
            assembler,
            _delegate: delegate,
        });
    }
    Ok(decoders)
}

fn resubscribe_client(
    aeron: &mut Aeron,
    channel: &CString,
    stream_base: u16,
    dir: Option<&str>,
    subscriptions: &mut Vec<AeronSubscription>,
) -> bool {
    for subscription in subscriptions.drain(..) {
        let _ = subscription.close();
    }
    match new_client(dir) {
        Ok(fresh) => {
            *aeron = fresh;
            match add_subscriptions(aeron, channel, stream_base, Duration::from_secs(2)) {
                Ok(fresh) => {
                    *subscriptions = fresh;
                    tracing::info!(
                        stream_base,
                        channel = %channel.to_string_lossy(),
                        "Aeron client re-subscribed"
                    );
                    return true;
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        stream_base,
                        channel = %channel.to_string_lossy(),
                        "Aeron client re-subscribe failed"
                    );
                }
            }
        }
        Err(error) => {
            tracing::warn!(
                %error,
                stream_base,
                channel = %channel.to_string_lossy(),
                "Aeron client recreate failed"
            );
        }
    }
    false
}

fn decode_aeron_frame(
    stream: u16,
    symbol_id: u32,
    payload: &[u8],
) -> Result<matchengine_raft::market_data::MarketMessage, SourceError> {
    wire::decode(payload).map_err(|error| {
        SourceError::decode("aeron", format!("stream {stream}: {error}"))
            .with_symbol_id(symbol_id)
            .with_stream_id(stream)
    })
}

#[allow(clippy::too_many_arguments)]
fn poll_loop(
    mut driver: Option<EmbeddedDriver>,
    mut aeron: Option<Aeron>,
    mut subscriptions: Vec<AeronSubscription>,
    tx: mpsc::Sender<Item>,
    channel: CString,
    stream_base: u16,
    request_stream: u16,
    client_dir: Option<String>,
    request_rx: std::sync::mpsc::Receiver<SnapshotRequest>,
    embedded: bool,
    dir: Option<String>,
    symbol_id: u32,
) {
    let _ = driver.as_ref();
    let mut request_publication: Option<AeronExclusivePublication> = None;
    let mut pending_request: Option<SnapshotRequest> = None;
    let mut watchdog = IdleWatchdog::new(WATCHDOG_TIMEOUT);
    let mut decoders = match build_decoders(stream_base, symbol_id, tx.clone()) {
        Ok(decoders) => decoders,
        Err(error) => {
            let _ = tx.blocking_send(Err(SourceError::loss(
                "aeron",
                format!("create fragment assemblers: {error}"),
            )
            .with_symbol_id(symbol_id)
            .into_io_error()));
            return;
        }
    };
    loop {
        while let Ok(request) = request_rx.try_recv() {
            // Keep the newest request; a stale retry is not useful once a
            // later subscriber has asked for a snapshot.
            pending_request = Some(request);
        }

        if let Some(request) = pending_request.take() {
            if request_publication.is_none() {
                let publication = aeron.as_ref().map(|aeron| {
                    aeron
                        .async_add_exclusive_publication(
                            channel.as_c_str(),
                            i32::from(request_stream),
                        )
                        .and_then(|poller| poller.poll_blocking(Duration::from_secs(5)))
                });
                match publication {
                    Some(Ok(publication)) => request_publication = Some(publication),
                    Some(Err(error)) => {
                        tracing::warn!(%error, "create snapshot-request publication failed");
                    }
                    None => {
                        // The source is restarting; keep the request pending.
                    }
                }
            }
            if let Some(publication) = request_publication.as_ref() {
                let payload = request.encode();
                let mut offered = false;
                for _ in 0..1_000 {
                    match publication.offer(&payload) {
                        Ok(_) => {
                            offered = true;
                            break;
                        }
                        Err(error) if error.is_retryable() => std::hint::spin_loop(),
                        Err(error) => {
                            tracing::warn!(%error, "snapshot request offer failed");
                            break;
                        }
                    }
                }
                if !offered {
                    // The first request can arrive before the publication has
                    // connected. Keep it pending and retry after polling the
                    // subscriptions instead of dropping the only snapshot
                    // request a new subscriber makes.
                    tracing::debug!("snapshot request waiting for publication");
                    pending_request = Some(request);
                }
            } else {
                // The source is restarting; keep the request for the new client.
                pending_request = Some(request);
            }
        }

        let mut received = 0usize;
        for (offset, (subscription, decoder)) in
            subscriptions.iter().zip(decoders.iter()).enumerate()
        {
            let stream = stream_base.saturating_add(offset as u16);
            let result = subscription.poll(Some(&decoder.assembler), 16);
            match result {
                Ok(count) => received += usize::try_from(count).unwrap_or(0),
                Err(error) => {
                    let error =
                        SourceError::loss("aeron", format!("poll stream {stream} failed: {error}"))
                            .with_symbol_id(symbol_id)
                            .with_stream_id(stream)
                            .into_io_error();
                    let _ = tx.blocking_send(Err(error));
                }
            }
        }
        if tx.is_closed() {
            return;
        }
        if received > 0 {
            watchdog.observe_frame(Instant::now());
        } else {
            match watchdog.poll(Instant::now()) {
                WatchdogAction::Idle => {}
                WatchdogAction::RestartOnce => {
                    // A fresh subscription can miss the image-registration race
                    // and never join the stream. Make exactly one restart attempt
                    // per stall episode; a second stall without a frame keeps the
                    // feed unhealthy instead of looping.
                    tracing::warn!(
                        stream_base,
                        channel = %channel.to_string_lossy(),
                        timeout_secs = WATCHDOG_TIMEOUT.as_secs(),
                        "Aeron feed stalled; restarting media driver and client once"
                    );
                    let error =
                        SourceError::stalled("aeron", "feed stalled; one restart requested")
                            .with_symbol_id(symbol_id)
                            .into_io_error();
                    if tx.blocking_send(Err(error)).is_err() {
                        return;
                    }
                    request_publication = None;
                    if embedded {
                        for subscription in subscriptions.drain(..) {
                            let _ = subscription.close();
                        }
                        // Drop the client before its driver, then let the old
                        // embedded driver release the Aeron directory before
                        // starting a new one.
                        aeron = None;
                        driver = None;
                        let _ = driver.as_ref();
                        std::thread::sleep(Duration::from_secs(1));
                        match setup(
                            channel.to_string_lossy().into_owned(),
                            stream_base,
                            dir.as_deref(),
                            embedded,
                            tx.clone(),
                        ) {
                            Ok((
                                new_driver,
                                new_aeron,
                                new_subscriptions,
                                _tx,
                                _channel,
                                _request,
                                _dir,
                            )) => {
                                driver = new_driver;
                                let _ = driver.as_ref();
                                aeron = Some(new_aeron);
                                subscriptions = new_subscriptions;
                                match build_decoders(stream_base, symbol_id, tx.clone()) {
                                    Ok(fresh) => decoders = fresh,
                                    Err(error) => tracing::warn!(
                                        %error,
                                        "Aeron fragment assembler rebuild failed"
                                    ),
                                }
                                tracing::info!(
                                    stream_base,
                                    channel = %channel.to_string_lossy(),
                                    "Aeron source restarted after the watchdog attempt"
                                );
                            }
                            Err(error) => {
                                tracing::warn!(%error, "Aeron source restart failed");
                            }
                        }
                    } else if let Some(client) = aeron.as_mut()
                        && resubscribe_client(
                            client,
                            &channel,
                            stream_base,
                            client_dir.as_deref(),
                            &mut subscriptions,
                        )
                    {
                        match build_decoders(stream_base, symbol_id, tx.clone()) {
                            Ok(fresh) => decoders = fresh,
                            Err(error) => tracing::warn!(
                                %error,
                                "Aeron fragment assembler rebuild failed"
                            ),
                        }
                    }
                    watchdog.restart_attempted(Instant::now());
                }
                WatchdogAction::StillStalled => {
                    // Alert once; no second restart until a frame proves this
                    // episode ended.
                    tracing::warn!(
                        stream_base,
                        channel = %channel.to_string_lossy(),
                        timeout_secs = WATCHDOG_TIMEOUT.as_secs(),
                        "Aeron feed still stalled; watchdog restart already attempted"
                    );
                }
            }
        }
        if received == 0 {
            // Blocking poll backoff: this function runs inside `spawn_blocking`,
            // so a Tokio timer cannot be awaited here.
            std::thread::sleep(Duration::from_micros(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::SourceErrorKind;

    #[test]
    fn malformed_aeron_frame_is_an_explicit_decode_error() {
        let error = decode_aeron_frame(2003, 7, &[1, 2, 3]).expect_err("malformed wire frame");
        assert_eq!(SourceErrorKind::Decode, error.kind());
        assert_eq!(Some(7), error.symbol_id());
        assert_eq!(Some(2003), error.stream_id());
    }
}

/// Stall timeout for the Aeron source. It sits inside the documented 5–30 s
/// watchdog window and is intentionally longer than one heartbeat interval.
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchdogAction {
    Idle,
    RestartOnce,
    StillStalled,
}

/// One restart attempt per continuous stall. Receiving any frame starts a new
/// episode, so a later stall may restart once again; a restart that never
/// produces a frame never loops.
struct IdleWatchdog {
    timeout: Duration,
    last_activity: Instant,
    restart_attempted: bool,
    still_stalled_logged: bool,
}

impl IdleWatchdog {
    fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            last_activity: Instant::now(),
            restart_attempted: false,
            still_stalled_logged: false,
        }
    }

    fn observe_frame(&mut self, now: Instant) {
        self.last_activity = now;
        self.restart_attempted = false;
        self.still_stalled_logged = false;
    }

    fn restart_attempted(&mut self, now: Instant) {
        self.last_activity = now;
        self.restart_attempted = true;
        self.still_stalled_logged = false;
    }

    fn poll(&mut self, now: Instant) -> WatchdogAction {
        if now.saturating_duration_since(self.last_activity) < self.timeout {
            return WatchdogAction::Idle;
        }
        if !self.restart_attempted {
            self.restart_attempted = true;
            self.last_activity = now;
            return WatchdogAction::RestartOnce;
        }
        if !self.still_stalled_logged {
            self.still_stalled_logged = true;
            return WatchdogAction::StillStalled;
        }
        WatchdogAction::Idle
    }
}

#[cfg(test)]
mod watchdog_tests {
    use super::IdleWatchdog;
    use super::WatchdogAction;
    use std::time::Duration;
    use std::time::Instant;

    #[test]
    fn one_restart_per_stall_episode() {
        let mut watchdog = IdleWatchdog::new(Duration::from_millis(10));
        let start = Instant::now();
        assert_eq!(WatchdogAction::Idle, watchdog.poll(start));
        assert_eq!(
            WatchdogAction::RestartOnce,
            watchdog.poll(start + Duration::from_millis(11))
        );
        assert_eq!(
            WatchdogAction::StillStalled,
            watchdog.poll(start + Duration::from_millis(23))
        );
        assert_eq!(
            WatchdogAction::Idle,
            watchdog.poll(start + Duration::from_millis(35)),
            "a restart that never recovers must not loop"
        );

        // A frame ends the episode; a later stall is eligible for one new
        // restart.
        watchdog.observe_frame(start + Duration::from_millis(40));
        assert_eq!(
            WatchdogAction::RestartOnce,
            watchdog.poll(start + Duration::from_millis(51))
        );
    }

    #[test]
    fn restart_attempt_does_not_restart_again_before_frames() {
        let mut watchdog = IdleWatchdog::new(Duration::from_millis(5));
        let start = Instant::now();
        assert_eq!(
            WatchdogAction::RestartOnce,
            watchdog.poll(start + Duration::from_millis(6))
        );
        watchdog.restart_attempted(start + Duration::from_millis(6));
        assert_eq!(
            WatchdogAction::StillStalled,
            watchdog.poll(start + Duration::from_millis(12))
        );
        assert_eq!(
            WatchdogAction::Idle,
            watchdog.poll(start + Duration::from_millis(18))
        );
    }
}
