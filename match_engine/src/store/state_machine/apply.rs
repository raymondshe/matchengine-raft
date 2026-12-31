//! Apply and snapshot handling for the replicated state machine.

use super::*;
use matchengine_service::Hop;

impl<C> StateMachineStore<C>
where
    C: RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    /// Builds a response only when openraft supplied a responder. Follower
    /// applies and WAL replay have `None` and discard the response unread, so
    /// allocating a sequence string and up to 512 copied events for them is
    /// pure waste on the hot apply path.
    fn response_or_none(
        respond: bool,
        build: impl FnOnce() -> MatchEngineResponse,
    ) -> MatchEngineResponse {
        if respond {
            build()
        } else {
            MatchEngineResponse::none()
        }
    }

    /// Applies one non-batch request and returns its response plus the number
    /// of events it produced. Batch callers use the count to keep ordinals
    /// continuous across sub-requests in the same Raft entry.
    ///
    /// `respond` is false for follower applies and log replay: the state change
    /// and event count still happen, but no client response is constructed.
    fn apply_one(
        &self,
        inner: &mut StateMachineStoreInner<C>,
        request: &MatchEngineRequest,
        log_index: u64,
        first_ordinal: u32,
        publishes: &mut PendingPublishes,
        respond: bool,
    ) -> (MatchEngineResponse, usize) {
        match request {
            MatchEngineRequest::Place {
                order,
                client_order_id,
            } => {
                if let Some(key) = client_order_id
                    && let Some(record) = inner.submissions.get(key.as_str()).cloned()
                {
                    return (
                        Self::response_or_none(respond, || inner.duplicate_response(&record)),
                        0,
                    );
                }
                let (events, o) = Self::apply_place(inner, order, log_index, first_ordinal);
                let submission = client_order_id.as_deref().map(|key| (key, o.sequence));
                self.finish_apply(
                    inner,
                    log_index,
                    first_ordinal,
                    o.sequence,
                    o.timestamp,
                    o.symbol_id,
                    events,
                    submission,
                    respond,
                    publishes,
                )
            }
            MatchEngineRequest::Cancel {
                order,
                client_request_id,
            } => {
                if let Some(key) = client_request_id
                    && let Some(record) = inner.submissions.get(key.as_str()).cloned()
                {
                    return (
                        Self::response_or_none(respond, || inner.duplicate_response(&record)),
                        0,
                    );
                }
                let (events, market_seq) =
                    Self::apply_cancel(inner, order, log_index, first_ordinal);
                let submission = client_request_id.as_deref().map(|key| (key, market_seq));
                self.finish_apply(
                    inner,
                    log_index,
                    first_ordinal,
                    market_seq,
                    order.timestamp,
                    order.symbol_id,
                    events,
                    submission,
                    respond,
                    publishes,
                )
            }
            MatchEngineRequest::Amend {
                order,
                price,
                volume,
                client_request_id,
            } => {
                if let Some(key) = client_request_id
                    && let Some(record) = inner.submissions.get(key.as_str()).cloned()
                {
                    return (
                        Self::response_or_none(respond, || inner.duplicate_response(&record)),
                        0,
                    );
                }
                let (events, market_seq) =
                    Self::apply_amend(inner, order, *price, *volume, log_index, first_ordinal);
                let submission = client_request_id.as_deref().map(|key| (key, market_seq));
                self.finish_apply(
                    inner,
                    log_index,
                    first_ordinal,
                    market_seq,
                    order.timestamp,
                    order.symbol_id,
                    events,
                    submission,
                    respond,
                    publishes,
                )
            }
            MatchEngineRequest::PurgeExpired {
                now_ms,
                day_close_ms,
            } => {
                let (events, market_seq) =
                    Self::apply_purge(inner, *now_ms, *day_close_ms, log_index, first_ordinal);
                let symbol_id = inner.symbol_config.symbol_id;
                self.finish_apply(
                    inner,
                    log_index,
                    first_ordinal,
                    market_seq,
                    *now_ms,
                    symbol_id,
                    events,
                    None,
                    respond,
                    publishes,
                )
            }
            MatchEngineRequest::ConfigureSymbol { config } => {
                match self.configure_symbol_locked(inner, config.clone()) {
                    Ok(()) => (
                        Self::response_or_none(respond, || {
                            MatchEngineResponse::new(format!(
                                "symbol {} configured",
                                config.symbol_id
                            ))
                        }),
                        0,
                    ),
                    Err(error) => (
                        Self::response_or_none(respond, || MatchEngineResponse::error(error)),
                        0,
                    ),
                }
            }
            MatchEngineRequest::Batch { .. } => (
                Self::response_or_none(respond, || {
                    MatchEngineResponse::error("nested batches are not supported")
                }),
                0,
            ),
        }
    }

    /// Builds the events for one `Place` and returns the effective order.
    fn apply_place(
        inner: &mut StateMachineStoreInner<C>,
        order: &Order,
        log_index: u64,
        first_ordinal: u32,
    ) -> (EventBuffer, Order) {
        let mut o = *order;
        let outcome = if inner.symbol_matches(&o) {
            let config = &inner.symbol_config;
            inner.orderbook.execute_order_with_symbol(&mut o, config)
        } else {
            inner
                .orderbook
                .reject_order(&mut o, RejectReason::UnsupportedOrder)
        };
        if outcome.rejected.is_none() {
            // One process serves one symbol: lock the provisioned
            // configuration once trading starts.
            inner.symbol_locked = true;
        }

        let mut events = EventBuffer::new();
        match outcome.rejected {
            Some(reason) => {
                events.push(MatchEvent::for_rejected(
                    log_index,
                    first_ordinal,
                    &o,
                    reason,
                ));
            }
            None => {
                for expired in &outcome.expired {
                    events.push(MatchEvent::for_expired(
                        log_index,
                        first_ordinal + events.len() as u32,
                        expired,
                    ));
                }
                let next = append_fills_and_stp(
                    log_index,
                    first_ordinal + events.len() as u32,
                    o.side,
                    o.sequence,
                    &outcome.fills,
                    &outcome.stp_cancelled,
                    &mut events,
                );
                if let Some(volume) = outcome.resting {
                    // An empty fill list emits only the `Rested` event.
                    MatchEvent::for_place_at_into(
                        log_index,
                        next,
                        &o,
                        &[],
                        Some(volume),
                        &mut events,
                    );
                }
                if let Some(volume) = outcome.cancelled {
                    events.push(MatchEvent::for_cancelled_with_reason(
                        log_index,
                        next + u32::from(outcome.resting.is_some()),
                        &o,
                        volume,
                        outcome.cancel_reason,
                    ));
                }
                for trigger in &outcome.triggers {
                    let ordinal = first_ordinal + events.len() as u32;
                    events.push(MatchEvent::for_triggered(
                        log_index,
                        ordinal,
                        &trigger.stop,
                        trigger.trigger_price,
                    ));
                    let next = append_fills_and_stp(
                        log_index,
                        ordinal + 1,
                        trigger.stop.side,
                        trigger.stop.sequence,
                        &trigger.fills,
                        &trigger.stp_cancelled,
                        &mut events,
                    );
                    if let Some(volume) = trigger.cancelled {
                        events.push(MatchEvent::for_cancelled_with_reason(
                            log_index,
                            next,
                            &trigger.stop,
                            volume,
                            trigger.cancel_reason,
                        ));
                    }
                }
            }
        }
        (events, o)
    }

    /// Builds the events for one `Cancel`.
    fn apply_cancel(
        inner: &mut StateMachineStoreInner<C>,
        order: &Order,
        log_index: u64,
        first_ordinal: u32,
    ) -> (EventBuffer, u64) {
        let market_seq = inner.orderbook.next_market_sequence();
        let mut events = EventBuffer::new();
        let expired_orders = if inner.orderbook.has_gtd_deadlines() {
            inner.orderbook.purge_due_gtd(order.timestamp)
        } else {
            Vec::new()
        };
        for expired in expired_orders {
            events.push(MatchEvent::for_expired(
                log_index,
                first_ordinal + events.len() as u32,
                &expired,
            ));
        }
        if inner.symbol_matches(order) {
            match inner.orderbook.cancel(order) {
                Some(cancelled) => events.push(MatchEvent::for_cancel_at(
                    log_index,
                    first_ordinal + events.len() as u32,
                    &cancelled,
                )),
                None => events.push(MatchEvent::for_rejected(
                    log_index,
                    first_ordinal + events.len() as u32,
                    order,
                    RejectReason::OrderNotFound,
                )),
            }
        } else {
            events.push(MatchEvent::for_rejected(
                log_index,
                first_ordinal + events.len() as u32,
                order,
                RejectReason::UnsupportedOrder,
            ));
        }
        (events, market_seq)
    }

    /// Builds the events for one `Amend`.
    fn apply_amend(
        inner: &mut StateMachineStoreInner<C>,
        order: &Order,
        price: Option<Fixed>,
        volume: Option<Fixed>,
        log_index: u64,
        first_ordinal: u32,
    ) -> (EventBuffer, u64) {
        let market_seq = inner.orderbook.next_market_sequence();
        let mut events = EventBuffer::new();
        let expired_orders = if inner.orderbook.has_gtd_deadlines() {
            inner.orderbook.purge_due_gtd(order.timestamp)
        } else {
            Vec::new()
        };
        for expired in expired_orders {
            events.push(MatchEvent::for_expired(
                log_index,
                first_ordinal + events.len() as u32,
                &expired,
            ));
        }
        match inner.validate_amend_values(order, price, volume) {
            Err(reason) => events.push(MatchEvent::for_rejected(
                log_index,
                first_ordinal + events.len() as u32,
                order,
                reason,
            )),
            Ok(_) => match inner
                .orderbook
                .amend_with_sequence(order, price, volume, market_seq)
            {
                Ok(amendment) => events.push(MatchEvent::for_amended(
                    log_index,
                    first_ordinal + events.len() as u32,
                    &amendment,
                )),
                Err(err) => events.push(MatchEvent::for_rejected(
                    log_index,
                    first_ordinal + events.len() as u32,
                    order,
                    err.reason(),
                )),
            },
        }
        (events, market_seq)
    }

    /// Builds the events for one explicit expiry purge.
    fn apply_purge(
        inner: &mut StateMachineStoreInner<C>,
        now_ms: u64,
        day_close_ms: Option<u64>,
        log_index: u64,
        first_ordinal: u32,
    ) -> (EventBuffer, u64) {
        let market_seq = inner.orderbook.next_market_sequence();
        let expired = inner.orderbook.purge_expired(now_ms, day_close_ms);
        let mut events = EventBuffer::new();
        for (ordinal, order) in expired.iter().enumerate() {
            events.push(MatchEvent::for_expired(
                log_index,
                first_ordinal + ordinal as u32,
                order,
            ));
        }
        (events, market_seq)
    }

    /// Applies the common tail of every mutating request: peg updates, event
    /// retention, submission dedupe, market-data frame and response.
    #[allow(clippy::too_many_arguments)]
    fn finish_apply(
        &self,
        inner: &mut StateMachineStoreInner<C>,
        log_index: u64,
        first_ordinal: u32,
        market_seq: u64,
        timestamp: u64,
        symbol_id: u32,
        mut events: EventBuffer,
        submission: Option<(&str, u64)>,
        respond: bool,
        publishes: &mut PendingPublishes,
    ) -> (MatchEngineResponse, usize) {
        inner.append_peg_updates(log_index, first_ordinal + events.len() as u32, &mut events);
        inner.record_events(&events);
        if let Some((key, sequence)) = submission {
            inner.record_submission(key, sequence, log_index, first_ordinal, events.len() as u32);
        }
        let market = self.take_market_frame(inner, log_index, market_seq, timestamp, symbol_id);
        let count = events.len();
        let response = Self::response_or_none(respond, || {
            MatchEngineResponse::applied(market_seq, &events)
        });
        if !events.is_empty() || market.is_some() {
            publishes.push(events, market);
        }
        (response, count)
    }
}

impl<C> RaftStateMachine<C> for StateMachineStore<C>
where
    C: RaftTypeConfig<
            D = MatchEngineRequest,
            R = MatchEngineResponse,
            Entry = Entry<CommittedLeaderIdOf<C>, EntryPayloadOf<C>>,
        >,
{
    type SnapshotData = SnapshotData;
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<(Option<LogIdOf<C>>, StoredMembershipOf<C>), io::Error> {
        let inner = self.inner.lock().await;
        Ok((
            inner.last_applied_log.clone(),
            inner.last_membership.clone(),
        ))
    }

    #[tracing::instrument(level = "trace", skip(self, entries))]
    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where
        Strm: Stream<Item = Result<EntryResponder<C>, io::Error>> + Unpin + OptionalSend,
    {
        while let Some((entry, responder)) = entries.try_next().await? {
            let entry_started = std::time::Instant::now();
            tracing::debug!(log_id = %entry.log_id, "replicate to sm");
            // Follower applies and log replay have no responder: their response
            // is discarded, so do not build one under the state-machine lock.
            let respond = responder.is_some();
            let mut publishes = PendingPublishes::new();
            let (response, last_event) = {
                // Lock per entry, not for the whole Apply range: reads and
                // snapshot capture can interleave between entries, and the log
                // reader is not called while the lock is held.
                let mut inner = self.inner.lock().await;
                inner.last_applied_log = Some(entry.log_id.clone());

                // Application code below stays deterministic: events are derived from the entry
                // alone, and publishing them is best-effort (a sink failure is logged, never
                // propagated) so replicas with different sinks still converge.
                let response = match &entry.payload {
                    EntryPayload::Blank => MatchEngineResponse::none(),
                    EntryPayload::Normal(MatchEngineRequest::Batch { requests }) => {
                        let mut responses = if respond {
                            Vec::with_capacity(requests.len())
                        } else {
                            Vec::new()
                        };
                        let mut ordinal = 0u32;
                        for request in requests {
                            let (response, event_count) = self.apply_one(
                                &mut inner,
                                request,
                                entry.log_id.index,
                                ordinal,
                                &mut publishes,
                                respond,
                            );
                            ordinal = ordinal.saturating_add(event_count as u32);
                            if respond {
                                responses.push(response);
                            }
                        }
                        if respond {
                            MatchEngineResponse::batch(responses)
                        } else {
                            MatchEngineResponse::none()
                        }
                    }
                    EntryPayload::Normal(req) => {
                        let (response, _) = self.apply_one(
                            &mut inner,
                            req,
                            entry.log_id.index,
                            0,
                            &mut publishes,
                            respond,
                        );
                        response
                    }
                    EntryPayload::Membership(mem) => {
                        inner.last_membership =
                            StoredMembership::new(Some(entry.log_id.clone()), mem.clone());
                        MatchEngineResponse::none()
                    }
                };
                (response, inner.last_event_id())
            };

            // Sink and tap work happens outside the state-machine lock.
            self.publish_pending(publishes).await;
            // Wake long-poll readers only when the retained window advanced.
            self.notify_events(last_event);
            if let Some(latency) = &self.latency {
                latency.record(Hop::SmApply, entry_started.elapsed());
            }

            if let Some(responder) = responder {
                responder.send(response);
            }
        }
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self, snapshot))]
    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<C>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let snapshot_len = match &snapshot {
            SnapshotData::Memory(data) => data.len(),
            SnapshotData::Staged(staged) => usize::try_from(staged.len()).unwrap_or(usize::MAX),
        };
        ensure_snapshot_size(snapshot_len, self.max_snapshot_bytes)?;
        let dir = self.dir.clone();
        let write_meta = meta.clone();
        // Decode and validate on the blocking pool, before touching the durable copy.
        let (content, data) = match snapshot {
            SnapshotData::Memory(data) => {
                tracing::info!({ snapshot_size = data.len() }, "installing snapshot");
                blocking(move || {
                    let content = decode_content(&data)?;
                    write_snapshot_file::<C>(&dir, &write_meta, &data)?;
                    Ok::<_, io::Error>((content, data))
                })
                .await?
            }
            SnapshotData::Staged(staged) => {
                tracing::info!(
                    { snapshot_size = staged.len(), path = %staged.path().display() },
                    "installing staged snapshot"
                );
                blocking(move || {
                    let bytes = staged.read_verified()?;
                    let content = decode_content(&bytes)?;
                    write_snapshot_file::<C>(&dir, &write_meta, &bytes)?;
                    Ok::<_, io::Error>((content, Arc::<[u8]>::from(bytes)))
                })
                .await?
            }
        };

        let last_event = {
            let mut inner = self.inner.lock().await;
            inner.last_applied_log = meta.last_log_id.clone();
            inner.last_membership = meta.last_membership.clone();
            inner.install_content(content)?;
            inner.current_snapshot = Some(StoredSnapshot {
                meta: meta.clone(),
                data,
            });
            inner.last_event_id()
        };
        self.notify_events(last_event);

        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self))]
    #[allow(clippy::type_complexity)]
    async fn get_current_snapshot(
        &mut self,
    ) -> Result<Option<SnapshotOf<C, SnapshotData>>, io::Error> {
        let inner = self.inner.lock().await;
        match &inner.current_snapshot {
            Some(snapshot) => Ok(Some(SnapshotOf::<C, SnapshotData> {
                meta: snapshot.meta.clone(),
                snapshot: SnapshotData::Memory(snapshot.data.clone()),
            })),
            None => Ok(None),
        }
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

// --- File format helpers

/// Removes staging files left by a process killed during snapshot receive.
///
/// Only the durable `current.snap` (and its atomic `.tmp`) matter on restart;
/// a staging file is never selected, so deleting stale ones is safe.
pub(super) fn remove_stale_staging_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(STAGING_FILE_PREFIX) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub(super) fn encode_content(content: &StateMachineData) -> io::Result<Vec<u8>> {
    postcard::to_allocvec(content).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Rejects a snapshot body larger than the configured transport bound.
///
/// The same limit is enforced by the builder, the sender and the receiver, so
/// a leader never installs or purges logs for a snapshot its peers must
/// discard.
pub(super) fn ensure_snapshot_size(len: usize, max_bytes: usize) -> io::Result<()> {
    if len > max_bytes {
        tracing::error!(
            snapshot_size = len,
            max_snapshot_bytes = max_bytes,
            "refusing snapshot larger than the configured size limit"
        );
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("snapshot of {len} bytes exceeds limit of {max_bytes} bytes"),
        ));
    }
    Ok(())
}

pub(super) fn decode_content(data: &[u8]) -> io::Result<StateMachineData> {
    postcard::from_bytes(data)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("corrupt snapshot: {e}")))
}

/// Decodes one snapshot from memory, validating its magic, version and CRC.
///
/// This is the pure decoder behind [`read_snapshot_file`]; it is public so fuzz
/// targets and diagnostic tools can exercise the framing without touching the
/// filesystem. The returned data is the postcard-encoded [`StateMachineData`]
/// body.
pub fn read_snapshot_bytes<C: RaftTypeConfig>(
    bytes: &[u8],
) -> io::Result<(SnapshotMetaOf<C>, Vec<u8>)> {
    decode_snapshot_bytes::<C>(bytes, "snapshot bytes")
}

fn decode_snapshot_bytes<C: RaftTypeConfig>(
    bytes: &[u8],
    source: &str,
) -> io::Result<(SnapshotMetaOf<C>, Vec<u8>)> {
    if bytes.len() < SNAPSHOT_HEADER_LEN || &bytes[0..SNAPSHOT_MAGIC.len()] != SNAPSHOT_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{source} is not a snapshot file"),
        ));
    }
    let version = u32::from_le_bytes(
        bytes[SNAPSHOT_MAGIC.len()..SNAPSHOT_MAGIC.len() + 4]
            .try_into()
            .unwrap(),
    );
    if version != SNAPSHOT_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{source} has unsupported snapshot version {version}"),
        ));
    }

    let expected_crc = u32::from_le_bytes(
        bytes[SNAPSHOT_MAGIC.len() + 4..SNAPSHOT_HEADER_LEN]
            .try_into()
            .unwrap(),
    );
    if crc32fast::hash(&bytes[SNAPSHOT_HEADER_LEN..]) != expected_crc {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{source} has a snapshot checksum mismatch"),
        ));
    }

    let payload: SnapshotPayload<C> =
        postcard::from_bytes(&bytes[SNAPSHOT_HEADER_LEN..]).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("corrupt snapshot: {e}"))
        })?;

    Ok((payload.meta, payload.data))
}

/// Reads and validates the latest snapshot file.
///
/// `current.snap` is replaced atomically, so the file present at startup is the
/// newest complete snapshot; a crash can leave only a `.tmp` file, which is
/// never selected. The returned data is the postcard-encoded
/// [`StateMachineData`] body.
pub fn read_snapshot_file<C: RaftTypeConfig>(
    dir: &Path,
) -> io::Result<Option<(SnapshotMetaOf<C>, Vec<u8>)>> {
    let path = dir.join(SNAPSHOT_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    decode_snapshot_bytes::<C>(&bytes, &path.display().to_string()).map(Some)
}

/// A writer that computes a CRC32 over exactly the bytes accepted by the
/// underlying writer. Used to stream a postcard snapshot body to disk without
/// first materializing the whole body in memory.
struct CrcWriter<W> {
    inner: W,
    hasher: crc32fast::Hasher,
}

impl<W: std::io::Write> CrcWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: crc32fast::Hasher::new(),
        }
    }

    fn finish(mut self) -> io::Result<(W, u32)> {
        use std::io::Write;
        self.flush()?;
        let crc = self.hasher.finalize();
        Ok((self.inner, crc))
    }
}

impl<W: std::io::Write> std::io::Write for CrcWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Streams one snapshot body through the CRC writer and returns the
/// underlying writer plus its CRC32.
///
/// Postcard's IO serializer emits many single-byte writes for the `&[u8]`
/// snapshot body. Buffering outside the CRC writer coalesces those into
/// chunk-sized writes (and CRC updates); writing each byte directly to the
/// file made a 17 MiB engine snapshot take tens of seconds in syscalls.
pub(super) fn write_snapshot_payload<W, C>(
    writer: W,
    meta: &SnapshotMetaOf<C>,
    data: &[u8],
) -> io::Result<(W, u32)>
where
    W: std::io::Write,
    C: RaftTypeConfig,
{
    use std::io::BufWriter;
    use std::io::Write;

    let payload = SnapshotPayloadRef::<C> { meta, data };
    let mut crc_writer = CrcWriter::new(writer);
    {
        let mut buffered = BufWriter::with_capacity(64 * 1024, &mut crc_writer);
        postcard::to_io(&payload, &mut buffered)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        buffered.flush()?;
    }
    crc_writer.finish()
}

/// Writes a snapshot atomically: temp file, fsync, rename, fsync directory.
///
/// The postcard body is streamed through [`CrcWriter`] instead of being built
/// in a second large `Vec`; only the 4-byte CRC is patched afterwards.
pub(super) fn write_snapshot_file<C: RaftTypeConfig>(
    dir: &Path,
    meta: &SnapshotMetaOf<C>,
    data: &[u8],
) -> io::Result<()> {
    use std::io::Seek;
    use std::io::SeekFrom;
    use std::io::Write;

    let tmp = dir.join(format!("{SNAPSHOT_FILE}.tmp"));
    let path = dir.join(SNAPSHOT_FILE);

    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(SNAPSHOT_MAGIC)?;
    file.write_all(&SNAPSHOT_VERSION.to_le_bytes())?;
    file.write_all(&0u32.to_le_bytes())?;

    let (mut file, crc) = write_snapshot_payload::<std::fs::File, C>(file, meta, data)?;

    file.seek(SeekFrom::Start((SNAPSHOT_MAGIC.len() + 4) as u64))?;
    file.write_all(&crc.to_le_bytes())?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&tmp, &path)?;
    sync_dir(dir)
}

/// Runs blocking storage work without stalling the async runtime.
pub(super) async fn blocking<F, T>(f: F) -> io::Result<T>
where
    F: FnOnce() -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| io::Error::other(format!("storage task panicked: {e}")))?
}

/// Builds a feed snapshot from the current in-memory state.
pub(super) fn snapshot_from_inner<C: RaftTypeConfig>(
    inner: &StateMachineStoreInner<C>,
    depth_levels: usize,
) -> SnapshotFrame {
    let log_index = inner
        .last_applied_log
        .as_ref()
        .map_or(0, |log_id| log_id.index);
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default();
    SnapshotFrame {
        log_index,
        market_seq: inner.orderbook.sequence, // next sequence: the reset boundary
        ts_ms,
        symbol_id: inner.symbol_config.symbol_id,
        bids: inner.orderbook.depth(OrderSide::Buy, depth_levels),
        asks: inner.orderbook.depth(OrderSide::Sell, depth_levels),
        last_trade: inner.orderbook.last_trade_price,
        book_sequence: inner.orderbook.sequence,
        pending_stops: inner.orderbook.stops.len() as u32,
    }
}
