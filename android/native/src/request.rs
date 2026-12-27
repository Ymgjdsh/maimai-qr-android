use std::{collections::VecDeque, future::Future, time::Duration};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use wechat_protocol::{
    NativeRequestNotSubmitted, ServiceRejected, SyncBatch, wire::decode_add_message,
};

const ADD_MESSAGE: i32 = 5;
const IMAGE_MESSAGE: i32 = 3;
pub const WINDOW: u32 = 30;
const MAX_SEEN: usize = 256;
const MAX_CANDIDATES: usize = 4;
const MAX_IMAGE_METADATA: usize = 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub metadata: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Window {
    publisher: String,
    started_at: u32,
    expires_at: u32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Inbox {
    pub cursor: Vec<u8>,
    seen: VecDeque<String>,
    pub candidates: Vec<Candidate>,
    pending: Option<Window>,
}

impl Inbox {
    /// Persist the returned checkpoint, including its existing cursor, before submitting.
    pub fn arm(&mut self, publisher: String, now: u32) -> Result<()> {
        ensure!(self.pending.is_none(), "request_pending");
        self.pending = Some(Window {
            publisher,
            started_at: now,
            expires_at: now.saturating_add(WINDOW),
        });
        self.candidates.clear();
        Ok(())
    }

    pub fn reject(&mut self) {
        self.pending = None;
    }

    pub fn is_waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn apply(&mut self, batch: SyncBatch, own: &str, now: u32) -> bool {
        // Move the opaque protocol cursor without projecting backlog outside an operation.
        self.cursor = batch.cursor;
        let Some(window) = &self.pending else {
            return false;
        };
        if now >= window.expires_at {
            return false;
        }
        for command in batch
            .commands
            .iter()
            .filter(|command| command.id == ADD_MESSAGE)
        {
            let Ok(message) = decode_add_message(&command.payload, own) else {
                continue;
            };
            let Some(id) = message.server_message_id else {
                continue;
            };
            if message.outgoing
                || message.to != own
                || message.from != window.publisher
                || message.peer != window.publisher
                || message.created_at < window.started_at
                || message.created_at > now
                || self.seen.contains(&id)
            {
                continue;
            }
            if self.seen.len() >= MAX_SEEN {
                self.seen.pop_front();
            }
            self.seen.push_back(id.clone());
            // Known chat replies: text, voice, video, stickers, contacts and app cards/links.
            // System/control messages are not replies. Do not inspect or open any authorization link.
            if matches!(message.message_type, 1 | 34 | 42 | 43 | 47 | 49 | 66 | 67) {
                self.reject();
                self.candidates.clear();
                return true;
            }
            if message.message_type != IMAGE_MESSAGE
                || self.candidates.len() >= MAX_CANDIDATES
                || self.candidates.iter().any(|candidate| candidate.id == id)
            {
                continue;
            }
            let Some(metadata) = message
                .content_text
                .filter(|value| value.len() <= MAX_IMAGE_METADATA)
            else {
                continue;
            };
            if crate::media::discover(&metadata).is_ok() {
                self.candidates.push(Candidate { id, metadata });
            }
        }
        false
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Submission {
    Accepted,
    Rejected,
    SessionRejected(ServiceRejected),
    Unknown,
}

/// The click is consumed once. A client timeout can occur after server acceptance.
pub async fn submit_once(call: impl Future<Output = Result<()>>, budget: Duration) -> Submission {
    match tokio::time::timeout(budget, call).await {
        Ok(Ok(())) => Submission::Accepted,
        Ok(Err(error)) => match ServiceRejected::find(&error) {
            Some(rejection) if rejection.is_session_rejected() => {
                Submission::SessionRejected(*rejection)
            }
            Some(_) => Submission::Rejected,
            None if error
                .chain()
                .any(|cause| cause.is::<NativeRequestNotSubmitted>()) =>
            {
                Submission::Rejected
            }
            None => Submission::Unknown,
        },
        Err(_) => Submission::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wechat_protocol::{SyncCommand, protobuf as p};

    // Same decoded AddMsg shape used by the upstream simulator's image fixture.
    fn message(id: u64, sender: &str, recipient: &str, kind: u64, time: u64) -> SyncCommand {
        let xml = b"<msg><img aeskey='00112233445566778899aabbccddeeff' cdnmidimgurl='synthetic-media-reference' length='100'/></msg>";
        let field = |n, value| p::bytes(n, &p::bytes(1, value));
        SyncCommand {
            id: ADD_MESSAGE,
            payload: p::message(&[
                p::uint(1, id),
                field(2, sender.as_bytes()),
                field(3, recipient.as_bytes()),
                p::uint(4, kind),
                field(5, xml),
                p::uint(6, 0),
                p::uint(7, 0),
                p::bytes(8, &p::buffer(&[])),
                p::uint(9, time),
                p::uint(12, id),
            ])
            .unwrap(),
        }
    }

    fn batch(cursor: u8, commands: Vec<SyncCommand>) -> SyncBatch {
        SyncBatch {
            code: 0,
            flags: 0,
            cursor: vec![cursor],
            commands,
            continuation: false,
        }
    }

    #[test]
    fn checkpoint_replay_requires_new_inbound_image_from_target() {
        let mut inbox = Inbox::default();
        inbox.apply(
            batch(1, vec![message(1, "gh_demo", "own", 3, 98)]),
            "own",
            99,
        );
        inbox.arm("gh_demo".into(), 100).unwrap();
        let bytes = serde_json::to_vec(&inbox).unwrap();
        let mut restored: Inbox = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored.cursor, vec![1]);
        restored.apply(
            batch(
                2,
                vec![
                    message(1, "gh_demo", "own", 3, 98),
                    message(2, "gh_other", "own", 3, 101),
                    message(3, "gh_other", "own", 1, 102),
                    message(4, "own", "gh_demo", 3, 103),
                    message(5, "gh_demo", "own", 3, 12),
                    message(6, "gh_demo", "own", 3, 104),
                    message(6, "gh_demo", "own", 3, 104),
                ],
            ),
            "own",
            105,
        );
        assert_eq!(restored.cursor, vec![2]);
        assert_eq!(restored.candidates.len(), 1);
        assert_eq!(restored.candidates[0].id, "6");
    }

    #[tokio::test]
    async fn timeout_does_not_resubmit_or_stop_waiting_for_images() {
        let mut inbox = Inbox::default();
        inbox.arm("gh_demo".into(), 100).unwrap();
        let count = AtomicUsize::new(0);
        let result = submit_once(
            async {
                count.fetch_add(1, Ordering::Relaxed);
                std::future::pending().await
            },
            Duration::from_millis(5),
        )
        .await;
        assert_eq!(result, Submission::Unknown);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(inbox.is_waiting());
        assert!(inbox.arm("gh_demo".into(), 110).is_err());
        inbox.apply(
            batch(1, vec![message(8, "gh_demo", "own", 3, 112)]),
            "own",
            113,
        );
        assert_eq!(inbox.candidates.len(), 1);
        inbox.reject();
        assert!(!inbox.is_waiting());
    }
}
