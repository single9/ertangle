//! Request multiplexing of one relay link, independent of how its bytes are moved.

use std::collections::HashMap;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};

/// A request's outcome: the acknowledgement's message, or why it failed.
pub(crate) type Verdict = Result<Option<String>, String>;

/// Requests of one link that await an acknowledgement, by request id.
#[derive(Default)]
pub(crate) struct Mux {
    pending: HashMap<String, SyncSender<Verdict>>,
    next_req: u64,
}

impl Mux {
    /// Reserves a fresh request id and the slot its verdict arrives in.
    pub(crate) fn register(&mut self) -> (String, Receiver<Verdict>) {
        self.next_req = self.next_req.checked_add(1).unwrap_or(1);
        let req_id = format!("r{}", self.next_req);
        let (tx, rx) = sync_channel(1);
        self.pending.insert(req_id.clone(), tx);
        (req_id, rx)
    }

    /// Gives up on a request.
    pub(crate) fn forget(&mut self, req_id: &str) {
        self.pending.remove(req_id);
    }

    /// Delivers an acknowledgement; `false` when nothing was waiting for `req_id`.
    pub(crate) fn resolve(&mut self, req_id: &str, verdict: Verdict) -> bool {
        let Some(tx) = self.pending.remove(req_id) else {
            return false;
        };
        // The requester may have timed out already.
        let _ = tx.send(verdict);
        true
    }

    /// Fails everything in flight with `reason`.
    pub(crate) fn fail_all(&mut self, reason: &str) {
        for (_, tx) in self.pending.drain() {
            // The requester may have timed out already.
            let _ = tx.send(Err(reason.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts_reach_their_request_once_and_the_rest_fail_together() {
        let mut mux = Mux::default();
        let (a, rx_a) = mux.register();
        let (b, rx_b) = mux.register();
        let (c, rx_c) = mux.register();
        assert!(a != b && b != c);
        assert!(mux.resolve(&b, Ok(Some("hi".into()))));
        assert!(!mux.resolve(&b, Ok(None)));
        assert_eq!(rx_b.try_recv(), Ok(Ok(Some("hi".into()))));
        mux.forget(&c);
        mux.fail_all("down");
        assert_eq!(rx_a.try_recv(), Ok(Err("down".into())));
        assert!(rx_c.try_recv().is_err());
    }
}
