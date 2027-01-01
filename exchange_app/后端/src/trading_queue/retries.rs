use super::{Entry, Lane, Queue, Refusal, Ticket};
use crate::{api, auth, core::*};
use axum::http::HeaderMap;
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::sync::watch;

// Share only requests signed into the same session with exactly the same intent.
// An abandonment is a separate writer competing for the durable command number.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    session: String,
    nonce: String,
    fingerprint: String,
}

#[derive(Default)]
pub(super) struct Registry {
    active: HashMap<Key, watch::Receiver<Option<Error>>>,
    accounts: HashMap<String, usize>,
    waiting: usize,
    joined: u64,
    refused: u64,
}
impl Registry {
    pub(super) fn report(&self, stats: &mut Value) {
        stats["waitingReplays"] = json!(self.waiting);
        stats["joined"] = json!(self.joined);
        stats["replayBusy"] = json!(self.refused);
    }
    pub(super) fn remove(&mut self, leader: &Leader) {
        self.active.remove(&leader.key);
    }
}
pub(super) struct Leader {
    key: Key,
    done: watch::Sender<Option<Error>>,
}
impl Leader {
    pub(super) fn failed(&self, error: &Error) {
        self.done.send_replace(Some(error.clone()));
    }
}

struct Follower {
    queue: Queue,
    owner: String,
    done: watch::Receiver<Option<Error>>,
}
impl Follower {
    async fn wait(mut self) -> Option<Error> {
        // A successful or cancelled leader drops its sender. Failed leaders can
        // share the error, but every follower still checks its live session and ledger.
        let _ = self.done.changed().await;
        self.done.borrow().clone()
    }
}
impl Drop for Follower {
    fn drop(&mut self) {
        let mut s = self.queue.0.lock().unwrap();
        let registry = &mut s.retries;
        registry.waiting -= 1;
        let count = registry.accounts.get_mut(&self.owner).unwrap();
        *count -= 1;
        if *count == 0 {
            registry.accounts.remove(&self.owner);
        }
    }
}

enum Attempt {
    Leader(Ticket),
    Follower(Follower),
}
impl Queue {
    fn submit(
        &self,
        owner: String,
        lane: Lane,
        key: &Key,
    ) -> std::result::Result<Attempt, Refusal> {
        let mut s = self.0.lock().unwrap();
        if let Some(done) = s.retries.active.get(key).cloned() {
            if s.retries.accounts.get(&owner).copied().unwrap_or(0) >= s.account_limit {
                s.retries.refused += 1;
                s.account_refusals += 1;
                return Err(Refusal::Account);
            }
            if s.retries.waiting >= s.total_limit {
                s.retries.refused += 1;
                s.total_refusals += 1;
                return Err(Refusal::Process);
            }
            *s.retries.accounts.entry(owner.clone()).or_default() += 1;
            s.retries.waiting += 1;
            s.retries.joined += 1;
            return Ok(Attempt::Follower(Follower {
                queue: self.clone(),
                owner,
                done,
            }));
        }
        let mut ticket = self.reserve(&mut s, owner, lane, key.fingerprint.clone())?;
        let (done, signal) = watch::channel(None);
        s.retries.active.insert(key.clone(), signal);
        ticket.pending = Some(Leader {
            key: key.clone(),
            done,
        });
        Ok(Attempt::Leader(ticket))
    }
}

pub async fn enter(a: &App, h: &HeaderMap, v: &Value, lane: Lane) -> Result<Entry> {
    let key = Key {
        nonce: api::command_nonce(h)?.to_owned(),
        session: auth::secret(h)?,
        fingerprint: digest(v.to_string().as_bytes()),
    };
    let mut failed = None;
    loop {
        let (owner, stored) = auth::user_command(a, h, &key.nonce).await?;
        if let Some((old, body)) = stored {
            let value = api::stored_result(&old, &body, &key.fingerprint)?;
            a.trading_queue.0.lock().unwrap().replays += 1;
            return Ok(Entry::Stored(value));
        }
        if let Some(error) = failed {
            return Err(error);
        }
        match a.trading_queue.submit(owner, lane, &key) {
            Ok(Attempt::Leader(ticket)) => return Ok(Entry::Granted(ticket)),
            Ok(Attempt::Follower(follower)) => failed = follower.wait().await,
            Err(refused) => return Ok(Entry::Busy(refused)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_retries_have_a_process_limit_independent_of_new_orders_and_cancellations() {
        let queue = Queue::new(8, 4);
        let mut requests = Vec::new();
        let mut leaders = Vec::new();
        for account in ["one", "two", "three"] {
            let key = Key {
                session: account.into(),
                nonce: "operation".into(),
                fingerprint: "buy".into(),
            };
            let Ok(Attempt::Leader(ticket)) = queue.submit(account.into(), Lane::Ordinary, &key)
            else {
                panic!("missing leader")
            };
            requests.push((account, key));
            leaders.push(ticket);
        }
        let mut followers = Vec::new();
        for (account, key) in requests.iter().take(2) {
            for _ in 0..4 {
                let Ok(Attempt::Follower(wait)) =
                    queue.submit((*account).into(), Lane::Ordinary, key)
                else {
                    panic!("missing follower")
                };
                followers.push(wait);
            }
        }
        assert!(matches!(
            queue.submit("three".into(), Lane::Ordinary, &requests[2].1),
            Err(Refusal::Process)
        ));
        let cancel = queue
            .enter("one".into(), Lane::Reduce, "cancel".into())
            .ok()
            .unwrap();
        assert_eq!(queue.stats()["inFlight"], 4);
        assert_eq!(queue.stats()["waitingReplays"], 8);
        drop((cancel, followers, leaders));
        assert_eq!(queue.stats()["accounts"], 0);
        assert_eq!(queue.stats()["waitingReplays"], 0);
    }

    #[tokio::test]
    async fn cancelled_leader_wakes_retries_and_dropped_followers_give_back_their_own_slots() {
        let queue = Queue::new(8, 4);
        let key = Key {
            session: "test-session".into(),
            nonce: "a-unique-command".into(),
            fingerprint: "test-intent".into(),
        };
        let submit = || {
            queue
                .submit("account".into(), Lane::Ordinary, &key)
                .ok()
                .unwrap()
        };
        let Attempt::Leader(first) = submit() else {
            panic!("first is a leader")
        };
        let Attempt::Follower(waiting) = submit() else {
            panic!("expected a retry")
        };
        let Attempt::Follower(cancelled) = submit() else {
            panic!("expected a retry")
        };
        drop(cancelled);
        assert_eq!(queue.stats()["waitingReplays"], 1);
        drop(first);
        assert!(waiting.wait().await.is_none());
        let Attempt::Leader(next) = submit() else {
            panic!("cancelled leader left a reservation")
        };
        let Attempt::Follower(retry) = submit() else {
            panic!("expected a retry")
        };
        next.failed(&bad("资金不足"));
        assert_eq!(retry.wait().await.unwrap().1, "资金不足");
        drop(next);
        let stats = queue.stats();
        assert_eq!(stats["inFlight"], 0);
        assert_eq!(stats["waitingReplays"], 0);
        assert_eq!(stats["joined"], 3);
    }
}
