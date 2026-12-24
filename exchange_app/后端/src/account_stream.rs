// Private read subscriptions use a fresh server challenge for every socket. The
// authenticated HTTP request may hit another replica sharing the ledger key.
mod projection;
use crate::{auth, candle_stream, core::*};
use axum::{
    Json,
    extract::{
        ConnectInfo, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
pub(crate) use projection::snapshot;
use projection::{Cursor, Head};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{MissedTickBehavior, interval, timeout},
};

type Publisher = watch::Sender<Option<Head>>;
pub struct Hub {
    viewers: Mutex<HashMap<String, Publisher>>,
    authenticating: Mutex<HashMap<IpAddr, usize>>,
    pending: Arc<Semaphore>,
    active: Arc<Semaphore>,
}
impl Default for Hub {
    fn default() -> Self {
        Self {
            viewers: Default::default(),
            authenticating: Default::default(),
            pending: Arc::new(Semaphore::new(128)),
            active: Arc::new(Semaphore::new(2048)),
        }
    }
}
struct Handshake {
    hub: Arc<Hub>,
    ip: IpAddr,
    _permit: OwnedSemaphorePermit,
}
impl Drop for Handshake {
    fn drop(&mut self) {
        let mut peers = self.hub.authenticating.lock().unwrap();
        if let Some(count) = peers.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                peers.remove(&self.ip);
            }
        }
    }
}
struct Viewer {
    hub: Arc<Hub>,
    uid: String,
    rx: Option<watch::Receiver<Option<Head>>>,
    _permit: OwnedSemaphorePermit,
}
impl Drop for Viewer {
    fn drop(&mut self) {
        let mut viewers = self.hub.viewers.lock().unwrap();
        self.rx.take();
        if viewers
            .get(&self.uid)
            .is_some_and(|v| v.receiver_count() == 0)
        {
            viewers.remove(&self.uid);
        }
    }
}
impl Hub {
    fn handshake(self: &Arc<Self>, ip: IpAddr) -> Result<Handshake> {
        let permit = self
            .pending
            .clone()
            .try_acquire_owned()
            .map_err(|_| unavailable("账户订阅正在连接，请稍后重试"))?;
        let mut peers = self.authenticating.lock().unwrap();
        let count = peers.entry(ip).or_default();
        if *count >= 32 {
            return Err(Error(StatusCode::TOO_MANY_REQUESTS, "连接过于频繁".into()));
        }
        *count += 1;
        Ok(Handshake {
            hub: self.clone(),
            ip,
            _permit: permit,
        })
    }
    fn join(self: &Arc<Self>, uid: &str) -> Result<Viewer> {
        let permit = self
            .active
            .clone()
            .try_acquire_owned()
            .map_err(|_| unavailable("账户订阅已满"))?;
        let mut viewers = self.viewers.lock().unwrap();
        let tx = viewers
            .entry(uid.to_owned())
            .or_insert_with(|| watch::channel(None).0);
        if tx.receiver_count() >= 4 {
            return Err(Error(
                StatusCode::TOO_MANY_REQUESTS,
                "当前账户已打开四个交易订阅".into(),
            ));
        }
        Ok(Viewer {
            hub: self.clone(),
            uid: uid.to_owned(),
            rx: Some(tx.subscribe()),
            _permit: permit,
        })
    }
}
// A single indexed, read-only query checks up to 128 active accounts, including
// revocations and commits from other server processes. Idle sockets do not each poll SQLite.
pub async fn monitor(app: App) {
    let mut ticks = interval(Duration::from_millis(350));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let members: Vec<_> = app
            .account_streams
            .viewers
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for group in members.chunks(128) {
            let ids: Vec<_> = group.iter().map(|(k, _)| k.as_str()).collect();
            let result =
                async { projection::heads(&mut *app.db.acquire().await?, &ids).await }.await;
            // SQLite comparisons in the same snapshot bind both the cursor and the session.
            let heads: HashMap<_, _> = result.unwrap_or_default().into_iter().collect();
            for (uid, tx) in group {
                if let Some(head) = heads.get(uid) {
                    tx.send_if_modified(|old| {
                        if old.as_ref() == Some(head) {
                            false
                        } else {
                            *old = Some(head.clone());
                            true
                        }
                    });
                } else {
                    tx.send_replace(None);
                }
            }
        }
    }
}
fn revoked() -> Error {
    Error(StatusCode::UNAUTHORIZED, "账户订阅的设备会话已失效".into())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    challenge: String,
}
fn signed(challenge: &uuid::Uuid, uid: &str, binding: &str, device: &str) -> String {
    format!("account-stream-v1\0{challenge}\0{uid}\0{binding}\0{device}")
}
pub async fn authorize(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Challenge>,
) -> Result<Response> {
    let challenge = uuid::Uuid::parse_str(&q.challenge).map_err(|_| bad("账户连接校验码无效"))?;
    let user = auth::user(&mut *app.db.acquire().await?, &h).await?;
    auth::rate(&app, format!("account-stream/{}", user.id), 180)?;
    let terms = signed(&challenge, &user.id, &auth::secret(&h)?, &auth::device(&h)?);
    let proof = hex::encode(hmac::sign(&app.market_cursor_key, terms.as_bytes()).as_ref());
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"owner":user.id,"proof":proof})),
    )
        .into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subscribe {
    owner: String,
    proof: String,
    cursor: Cursor,
}
pub async fn connect(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let handshake = app.account_streams.handshake(peer.ip())?;
    Ok(ws
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |mut socket| async move {
            if let Err(e) = serve(&app, &mut socket, handshake).await {
                candle_stream::send(&mut socket, candle_stream::failure(&e)).await;
            }
        }))
}
async fn write(socket: &mut WebSocket, v: Value) -> bool {
    candle_stream::send(socket, v.to_string().into()).await
}
async fn serve(app: &App, socket: &mut WebSocket, handshake: Handshake) -> Result<()> {
    let challenge = uuid::Uuid::new_v4();
    if !write(
        socket,
        json!({"event":"challenge","challenge":challenge.to_string()}),
    )
    .await
    {
        return Ok(());
    }
    let Ok(Some(Ok(Message::Text(first)))) = timeout(Duration::from_secs(10), socket.recv()).await
    else {
        return Ok(());
    };
    let q: Subscribe = serde_json::from_str(&first).map_err(|_| bad("账户订阅格式无效"))?;
    ensure(
        q.owner.len() <= 64 && q.proof.len() == 64,
        "账户订阅格式无效",
    )?;
    let tag = hex::decode(&q.proof).map_err(|_| revoked())?;
    let first = projection::head(&mut *app.db.acquire().await?, &q.owner).await?;
    let binding = first.binding.ok_or_else(revoked)?;
    let device = first.device.ok_or_else(revoked)?;
    hmac::verify(
        &app.market_cursor_key,
        signed(&challenge, &q.owner, &binding, &device).as_bytes(),
        &tag,
    )
    .map_err(|_| revoked())?;
    let mut viewer = app.account_streams.join(&q.owner)?;
    drop(handshake);
    let rx = viewer.rx.as_mut().expect("active private subscriber");
    let mut cursor = q.cursor;
    let mut initial = true;
    let mut heartbeat = interval(Duration::from_secs(10));
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
    heartbeat.reset();
    loop {
        let mut tx = app.db.begin().await?;
        let head = projection::head(&mut tx, &q.owner).await?;
        if head.binding.as_ref() != Some(&binding) || head.device.as_ref() != Some(&device) {
            return Err(revoked());
        }
        let latest = head.cursor.negotiated(cursor);
        let data = if cursor != latest {
            Some(projection::changes(app, &mut tx, &q.owner, cursor, latest).await?)
        } else if initial {
            Some(json!({"event":"ready","owner":q.owner,"cursor":cursor}))
        } else {
            None
        };
        tx.commit().await?;
        if let Some(data) = data {
            let reset = data["event"] == "reset";
            if !write(socket, data).await || reset {
                return Ok(());
            }
            cursor = latest;
        }
        initial = false;
        loop {
            tokio::select! {
                changed=rx.changed()=>{
                    if changed.is_err() {return Ok(());}
                    if rx.borrow_and_update().is_none() {return Err(unavailable("账户推送暂时不可用"));}
                    break;
                },
                _=heartbeat.tick()=>{
                    initial=true;
                    break;
                },
                msg=socket.recv()=>match msg{
                    Some(Ok(Message::Ping(_)|Message::Pong(_)))=>{},
                    _=>return Ok(()),
                }
            }
        }
    }
}
