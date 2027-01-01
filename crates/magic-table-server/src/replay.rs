#![forbid(clippy::wildcard_enum_match_arm)]

//! Bounded per-seat redacted event ring buffer for lossless WebSocket
//! `resume_table` catchup (`design/spec.md` §3.1).
//!
//! Stores ONLY already-redacted per-seat frames — authoritative unredacted
//! game state never enters `table-server`.

use std::collections::VecDeque;

use magic_table_proto::{DecisionPrompt, RedactedEvent, SeatObservation, StreamCursor};

const GENESIS_CURSOR_DIGEST: &str = "genesis";

/// One redacted event batch retained in [`SeatCatchupBuffer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BufferedBatch {
    /// Hash-chained stream cursor after this batch.
    pub cursor: StreamCursor,
    /// Redacted events hashed into `cursor.digest`.
    pub events: Vec<RedactedEvent>,
    /// Approximate serialized byte footprint for memory bounding.
    pub approx_bytes: usize,
}

/// Recovery plan computed for an incoming `resume_table` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResumePlan {
    /// Lossless batch-by-batch replay preserving exact `StreamCursor` digest chain.
    Replay {
        /// Ordered missed batches strictly following `last_seq`.
        batches: Vec<BufferedBatch>,
        /// Active prompt to re-deliver after replay, if any.
        active_prompt: Option<DecisionPrompt>,
        /// Latest redacted observation snapshot (included on active prompt redelivery).
        latest_observation: Option<SeatObservation>,
        /// Latest cursor on the stream.
        current_cursor: Option<StreamCursor>,
    },
    /// Client fell behind the bounded ring tail; send full snapshot resync.
    FullResync {
        /// Current stream cursor anchoring the resync snapshot.
        cursor: StreamCursor,
        /// Full redacted observation snapshot.
        observation: SeatObservation,
        /// Active prompt to re-deliver after resync, if any.
        active_prompt: Option<DecisionPrompt>,
    },
    /// Supplied `last_seq` / `last_digest` failed continuity or tamper checks.
    CursorMismatch {
        /// Diagnostic detail.
        detail: String,
    },
}

/// Bounded per-seat redacted catchup ring buffer (`design/spec.md` §3.1).
#[derive(Clone, Debug)]
pub struct SeatCatchupBuffer {
    max_events: usize,
    max_bytes: usize,
    batches: VecDeque<BufferedBatch>,
    total_events: usize,
    total_bytes: usize,
    evicted_through_seq: Option<u64>,
    latest_cursor: Option<StreamCursor>,
    latest_observation: Option<SeatObservation>,
    active_prompt: Option<DecisionPrompt>,
}

impl SeatCatchupBuffer {
    /// Creates a bounded catchup buffer with explicit event and byte ceilings.
    #[must_use]
    pub fn new(max_events: usize, max_bytes: usize) -> Self {
        Self {
            max_events: max_events.max(1),
            max_bytes: max_bytes.max(256),
            batches: VecDeque::new(),
            total_events: 0,
            total_bytes: 0,
            evicted_through_seq: None,
            latest_cursor: None,
            latest_observation: None,
            active_prompt: None,
        }
    }

    /// Returns the most recently recorded [`StreamCursor`], if any.
    #[must_use]
    pub const fn latest_cursor(&self) -> Option<&StreamCursor> {
        self.latest_cursor.as_ref()
    }

    /// Returns the most recently recorded redacted [`SeatObservation`], if any.
    #[must_use]
    pub const fn latest_observation(&self) -> Option<&SeatObservation> {
        self.latest_observation.as_ref()
    }

    /// Returns the currently active [`DecisionPrompt`] for this seat, if any.
    #[must_use]
    pub const fn active_prompt(&self) -> Option<&DecisionPrompt> {
        self.active_prompt.as_ref()
    }

    /// Updates the currently open prompt for this seat.
    pub fn set_active_prompt(&mut self, prompt: Option<DecisionPrompt>) {
        self.active_prompt = prompt;
    }

    /// Records a new already-redacted step projection for this seat and evicts
    /// oldest batches if the ring exceeds `max_events` or `max_bytes`.
    pub fn record_step(
        &mut self,
        cursor: StreamCursor,
        events: Vec<RedactedEvent>,
        observation: SeatObservation,
        is_initial: bool,
    ) {
        self.latest_cursor = Some(cursor.clone());
        self.latest_observation = Some(observation);

        if is_initial || !events.is_empty() {
            let approx_bytes = serde_json::to_vec(&events)
                .map_or(0, |v| v.len())
                .saturating_add(128);
            let event_count = events.len();
            self.total_events = self.total_events.saturating_add(event_count);
            self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
            self.batches.push_back(BufferedBatch {
                cursor,
                events,
                approx_bytes,
            });

            // Always keep at least the newest batch if a single batch is huge,
            // evicting older batches until within both bounds.
            while self.batches.len() > 1
                && (self.total_events > self.max_events || self.total_bytes > self.max_bytes)
            {
                if let Some(evicted) = self.batches.pop_front() {
                    self.total_events = self.total_events.saturating_sub(evicted.events.len());
                    self.total_bytes = self.total_bytes.saturating_sub(evicted.approx_bytes);
                    self.evicted_through_seq = Some(evicted.cursor.seq);
                }
            }
        }
    }

    /// Computes how to recover a reconnecting client claiming `(last_seq, last_digest)`.
    #[must_use]
    pub fn plan_resume(&self, last_seq: u64, last_digest: &str) -> ResumePlan {
        let Some(latest_cursor) = self.latest_cursor.clone() else {
            return ResumePlan::Replay {
                batches: Vec::new(),
                active_prompt: self.active_prompt.clone(),
                latest_observation: self.latest_observation.clone(),
                current_cursor: None,
            };
        };

        if last_seq > latest_cursor.seq {
            return ResumePlan::CursorMismatch {
                detail: format!(
                    "resume last_seq ({last_seq}) exceeds server stream seq ({})",
                    latest_cursor.seq
                ),
            };
        }

        if last_seq == latest_cursor.seq {
            if last_digest == latest_cursor.digest {
                return ResumePlan::Replay {
                    batches: Vec::new(),
                    active_prompt: self.active_prompt.clone(),
                    latest_observation: self.latest_observation.clone(),
                    current_cursor: Some(latest_cursor),
                };
            }
            return ResumePlan::CursorMismatch {
                detail: format!("resume digest mismatch at latest seq={last_seq}"),
            };
        }

        // Check if `last_seq` matches an exact retained batch boundary.
        if let Some(pos) = self
            .batches
            .iter()
            .position(|batch| batch.cursor.seq == last_seq)
        {
            if self.batches[pos].cursor.digest != last_digest {
                return ResumePlan::CursorMismatch {
                    detail: format!("resume digest mismatch at seq={last_seq}"),
                };
            }
            let missed: Vec<BufferedBatch> = self.batches.iter().skip(pos + 1).cloned().collect();
            return ResumePlan::Replay {
                batches: missed,
                active_prompt: self.active_prompt.clone(),
                latest_observation: self.latest_observation.clone(),
                current_cursor: Some(latest_cursor),
            };
        }

        // Client disconnecting before receiving initial batch (genesis) when nothing evicted.
        if last_seq == 0
            && (last_digest.is_empty() || last_digest == GENESIS_CURSOR_DIGEST)
            && self.evicted_through_seq.is_none()
        {
            return ResumePlan::Replay {
                batches: self.batches.iter().cloned().collect(),
                active_prompt: self.active_prompt.clone(),
                latest_observation: self.latest_observation.clone(),
                current_cursor: Some(latest_cursor),
            };
        }

        // If older batches were evicted behind `last_seq`, fall back to full snapshot resync.
        if let Some(evicted_seq) = self.evicted_through_seq
            && last_seq <= evicted_seq
            && let Some(observation) = self.latest_observation.clone()
        {
            return ResumePlan::FullResync {
                cursor: latest_cursor,
                observation,
                active_prompt: self.active_prompt.clone(),
            };
        }

        ResumePlan::CursorMismatch {
            detail: format!("resume last_seq={last_seq} does not match any recorded cursor"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use magic_table_proto::{DayNightState, PhaseKind, SeatId, StepKind, compute_cursor_digest};

    use super::*;

    fn dummy_obs(turn: u32) -> SeatObservation {
        SeatObservation {
            viewer: Some(SeatId(0)),
            turn,
            active_seat: SeatId(0),
            priority_seat: Some(SeatId(0)),
            phase: PhaseKind::PrecombatMain,
            step: StepKind::PrecombatMain,
            passed_priority_seats: Vec::new(),
            day_night: DayNightState::Neither,
            extra_turns_queued: Vec::new(),
            in_flight: None,
            players: Vec::new(),
            stack: Vec::new(),
            lki_objects: Vec::new(),
            global_effects: Vec::new(),
            extensions: BTreeMap::new(),
        }
    }

    #[test]
    fn replay_buffer_supports_exact_replay_tamper_detection_and_eviction_resync() {
        let mut buf = SeatCatchupBuffer::new(2, 1024 * 1024);

        let e1 = vec![RedactedEvent::TurnBegan {
            turn: 1,
            active_seat: SeatId(0),
        }];
        let d1 = compute_cursor_digest(GENESIS_CURSOR_DIGEST, Some(SeatId(0)), 1, &e1).expect("d1");
        let c1 = StreamCursor {
            viewer: Some(SeatId(0)),
            prev_seq: 0,
            seq: 1,
            digest: d1.clone(),
        };
        buf.record_step(c1, e1, dummy_obs(1), true);

        let e2 = vec![RedactedEvent::TurnBegan {
            turn: 2,
            active_seat: SeatId(1),
        }];
        let d2 = compute_cursor_digest(&d1, Some(SeatId(0)), 2, &e2).expect("d2");
        let c2 = StreamCursor {
            viewer: Some(SeatId(0)),
            prev_seq: 1,
            seq: 2,
            digest: d2.clone(),
        };
        buf.record_step(c2, e2, dummy_obs(2), false);

        // Exact match at seq=1 replays batch 2 cleanly.
        match buf.plan_resume(1, &d1) {
            ResumePlan::Replay { batches, .. } => {
                assert_eq!(batches.len(), 1);
                assert_eq!(batches[0].cursor.seq, 2);
            }
            other @ (ResumePlan::FullResync { .. } | ResumePlan::CursorMismatch { .. }) => {
                panic!("expected Replay, got {other:?}")
            }
        }

        // Tampered digest at seq=1 fails with CursorMismatch!
        assert!(matches!(
            buf.plan_resume(1, "sha256:tampered"),
            ResumePlan::CursorMismatch { .. }
        ));

        // Adding batch 3 evicts batch 1 (max_events == 2) -> resuming from seq=1 triggers FullResync.
        let e3 = vec![RedactedEvent::TurnBegan {
            turn: 3,
            active_seat: SeatId(0),
        }];
        let d3 = compute_cursor_digest(&d2, Some(SeatId(0)), 3, &e3).expect("d3");
        let c3 = StreamCursor {
            viewer: Some(SeatId(0)),
            prev_seq: 2,
            seq: 3,
            digest: d3,
        };
        buf.record_step(c3, e3, dummy_obs(3), false);

        assert!(matches!(
            buf.plan_resume(1, &d1),
            ResumePlan::FullResync { cursor, .. } if cursor.seq == 3
        ));
    }
}
