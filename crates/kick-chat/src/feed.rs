//! Deterministic chat feed reconciliation for instant optimistic local echo,
//! server ID deduplication, out-of-order HTTP/WebSocket ACK handling, and error rollback.

use std::collections::VecDeque;

/// Delivery status of a chat message in the feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryState {
    /// Optimistically displayed immediately after pressing Enter, awaiting Kick HTTP 200 OK.
    Pending,
    /// Confirmed by Kick HTTP API or received directly from Pusher WebSocket.
    Confirmed,
}

#[derive(Debug, Clone)]
pub struct FeedRecord {
    pub local_id: Option<u64>,
    pub server_id: Option<String>,
    pub sender: String,
    pub content: String,
    pub state: DeliveryState,
}

/// Action returned by `ChatFeedReconciler` telling the UI whether to insert, update, or skip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileAction {
    /// Append a brand-new message at the end of the feed.
    Append,
    /// Update an existing message in place (at index `idx`) — prevents duplicates!
    UpdateInPlace(usize),
    /// Duplicate message already present — ignore completely.
    IgnoreDuplicate,
}

/// Pure, UI-agnostic reconciler guaranteeing Contract C3 (Exactly-Once delivery)
/// and Contract C4 (clean rollback on send failure).
#[derive(Debug)]
pub struct ChatFeedReconciler {
    capacity: usize,
    next_local_id: u64,
    records: VecDeque<FeedRecord>,
}

impl ChatFeedReconciler {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_local_id: 1,
            records: VecDeque::with_capacity(capacity.max(1)),
        }
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Inserts an optimistic local message immediately upon send (< 1ms) and returns its `local_id`.
    pub fn push_optimistic(&mut self, sender: String, content: String) -> u64 {
        let local_id = self.next_local_id;
        self.next_local_id = self.next_local_id.wrapping_add(1).max(1);
        if self.records.len() >= self.capacity {
            self.records.pop_front();
        }
        self.records.push_back(FeedRecord {
            local_id: Some(local_id),
            server_id: None,
            sender,
            content,
            state: DeliveryState::Pending,
        });
        local_id
    }

    /// Marks an optimistic message as confirmed when Kick's HTTP POST returns 200 OK.
    /// Returns the index of the confirmed message (or `None` if it was already reconciled/evicted).
    pub fn confirm_optimistic(
        &mut self,
        local_id: u64,
        server_id: Option<String>,
    ) -> Option<usize> {
        // If Pusher already delivered this exact `server_id` before HTTP 200 returned,
        // remove the duplicate pending local row if it somehow still existed.
        if let Some(ref sid) = server_id
            && let Some(existing_idx) = self
                .records
                .iter()
                .position(|r| r.server_id.as_deref() == Some(sid.as_str()))
        {
            if let Some(pending_idx) = self
                .records
                .iter()
                .position(|r| r.local_id == Some(local_id) && r.state == DeliveryState::Pending)
                && pending_idx != existing_idx
            {
                self.records.remove(pending_idx);
                return None;
            }
            return Some(existing_idx);
        }

        let idx = self
            .records
            .iter()
            .position(|r| r.local_id == Some(local_id))?;
        if let Some(rec) = self.records.get_mut(idx) {
            rec.state = DeliveryState::Confirmed;
            if server_id.is_some() {
                rec.server_id = server_id;
            }
        }
        Some(idx)
    }

    /// Removes a pending optimistic message when the HTTP send fails.
    /// Returns the removed index so the UI can remove the corresponding rendered row.
    pub fn rollback_optimistic(&mut self, local_id: u64) -> Option<usize> {
        let idx = self
            .records
            .iter()
            .position(|r| r.local_id == Some(local_id))?;
        self.records.remove(idx);
        Some(idx)
    }

    /// Reconciles an incoming message from Pusher WebSocket against the feed.
    pub fn reconcile_incoming(
        &mut self,
        server_id: &str,
        sender: &str,
        content: &str,
    ) -> ReconcileAction {
        // 1. Exact server_id deduplication (handles Pusher retries or already-ACKed messages)
        if !server_id.is_empty()
            && let Some(idx) = self
                .records
                .iter()
                .position(|r| r.server_id.as_deref() == Some(server_id))
        {
            if let Some(rec) = self.records.get_mut(idx) {
                rec.state = DeliveryState::Confirmed;
            }
            return ReconcileAction::IgnoreDuplicate;
        }

        // 2. Match against a recent local optimistic message (same sender + normalized content)
        //    Handles both cases: Pusher arriving BEFORE HTTP 200 OK (Pending) or AFTER HTTP 200 OK
        //    when Kick omitted `message_id` (Confirmed with server_id == None).
        let norm_in = content.trim();
        if let Some(idx) = self.records.iter().rposition(|r| {
            r.local_id.is_some()
                && r.server_id.is_none()
                && r.sender.eq_ignore_ascii_case(sender)
                && r.content.trim() == norm_in
        }) {
            if let Some(rec) = self.records.get_mut(idx) {
                rec.server_id = if server_id.is_empty() {
                    None
                } else {
                    Some(server_id.to_string())
                };
                rec.state = DeliveryState::Confirmed;
            }
            return ReconcileAction::UpdateInPlace(idx);
        }

        // 3. Brand-new message from another viewer (or a separate message)
        if self.records.len() >= self.capacity {
            self.records.pop_front();
        }
        self.records.push_back(FeedRecord {
            local_id: None,
            server_id: if server_id.is_empty() {
                None
            } else {
                Some(server_id.to_string())
            },
            sender: sender.to_string(),
            content: content.to_string(),
            state: DeliveryState::Confirmed,
        });
        ReconcileAction::Append
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c3_optimistic_echo_reconciles_with_pusher_without_duplicates() {
        let mut feed = ChatFeedReconciler::new(150);
        let lid = feed.push_optimistic("flitzfa".into(), "hola KEKW".into());
        assert_eq!(feed.len(), 1);

        // Pusher arrives BEFORE HTTP 200 OK
        let act = feed.reconcile_incoming("srv-1", "Flitzfa", "hola KEKW");
        assert_eq!(act, ReconcileAction::UpdateInPlace(0));
        assert_eq!(feed.len(), 1);

        // Then HTTP 200 OK arrives with the same message_id -> still 1 message!
        feed.confirm_optimistic(lid, Some("srv-1".into()));
        assert_eq!(feed.len(), 1);

        // Duplicate Pusher delivery of srv-1 -> ignored!
        let dup = feed.reconcile_incoming("srv-1", "Flitzfa", "hola KEKW");
        assert_eq!(dup, ReconcileAction::IgnoreDuplicate);
        assert_eq!(feed.len(), 1);
    }

    #[test]
    fn c3_http_ack_before_pusher_echo_deduplicates_by_server_id() {
        let mut feed = ChatFeedReconciler::new(150);
        let lid = feed.push_optimistic("flitzfa".into(), "gg".into());

        // HTTP 200 OK arrives FIRST with message_id
        assert_eq!(feed.confirm_optimistic(lid, Some("srv-99".into())), Some(0));

        // Pusher arrives later with srv-99 -> ignored, zero duplicates!
        assert_eq!(
            feed.reconcile_incoming("srv-99", "flitzfa", "gg"),
            ReconcileAction::IgnoreDuplicate
        );
        assert_eq!(feed.len(), 1);
    }

    #[test]
    fn c4_rollback_removes_only_failed_pending_message() {
        let mut feed = ChatFeedReconciler::new(150);
        assert_eq!(
            feed.reconcile_incoming("other-1", "viewer1", "hola"),
            ReconcileAction::Append
        );
        let lid = feed.push_optimistic("flitzfa".into(), "mensaje fallido".into());
        assert_eq!(feed.len(), 2);

        // Send fails -> rollback removes index 1, preserves viewer1's message
        assert_eq!(feed.rollback_optimistic(lid), Some(1));
        assert_eq!(feed.len(), 1);
    }
}
