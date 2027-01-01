#![forbid(clippy::wildcard_enum_match_arm)]

//! Archival NDJSON match & `StreamCursor` hash-chain recorder and verifier.

use std::collections::BTreeMap;
use std::io::Write;

use magic_table_botkit::BeliefTracker;
use magic_table_proto::{
    BotCapabilities, CombatDamageMode, DecisionAnswer, DeckDisclosure, HostCapabilities, ManaMode,
    RedactedEvent, RejectionReasonCode, SeatId, StreamCursor, TerminalClassification, TimeControl,
};
use serde::{Deserialize, Serialize};

use crate::error::RunnerError;

/// One archived NDJSON record written by [`ArchiveWriter`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record_kind", rename_all = "snake_case")]
pub enum ArchiveRecord {
    /// Match setup header written before turn 1.
    MatchHeader {
        /// Game identifier.
        game_id: String,
        /// Format identifier.
        format: String,
        /// Number of player seats.
        num_seats: u8,
        /// Match seed (never raw host seed).
        match_seed: u64,
        /// Deck disclosure policy.
        deck_disclosure: DeckDisclosure,
        /// Negotiated mana mode.
        mana_mode: ManaMode,
        /// Negotiated combat damage mode.
        combat_damage_mode: CombatDamageMode,
        /// Time control configuration.
        time_control: TimeControl,
        /// Host capabilities.
        host_capabilities: Box<HostCapabilities>,
        /// Per-seat bot capabilities.
        bot_capabilities: BTreeMap<SeatId, BotCapabilities>,
    },
    /// Per-viewer redacted event batch & hash-chained cursor emitted on a host step.
    StreamBatch {
        /// Game identifier.
        game_id: String,
        /// Zero-based step ordinal.
        step_index: usize,
        /// Viewer cursor (`viewer == None` for public spectator stream).
        cursor: StreamCursor,
        /// Redacted events hashed into `cursor.digest`.
        events: Vec<RedactedEvent>,
    },
    /// Seat decision submission (accepted or rejected).
    ActionAttempt {
        /// Game identifier.
        game_id: String,
        /// Step ordinal.
        step_index: usize,
        /// Acting seat.
        seat: SeatId,
        /// Decision sequence number.
        decision_seq: u64,
        /// Elapsed wall time in milliseconds.
        elapsed_ms: u64,
        /// Submitted answer.
        answer: DecisionAnswer,
        /// `None` if accepted, or rejection reason code if refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rejected: Option<RejectionReasonCode>,
    },
    /// Final outcome summary record.
    MatchSummary {
        /// Game identifier.
        game_id: String,
        /// Winning seats.
        winners: Vec<SeatId>,
        /// Gameplay vs technical forfeit classification.
        classification: TerminalClassification,
        /// Total host steps executed.
        total_steps: usize,
        /// Total rejected action retries.
        total_retries: usize,
        /// Final remaining clock banks in milliseconds.
        final_clocks_ms: BTreeMap<SeatId, u64>,
    },
}

/// Compact NDJSON writer recording match archives line-by-line.
pub struct ArchiveWriter<W: Write> {
    writer: W,
    buf: Vec<u8>,
}

impl<W: Write> ArchiveWriter<W> {
    /// Wraps `writer` in an NDJSON archive recorder.
    #[must_use]
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            buf: Vec::with_capacity(4096),
        }
    }

    /// Writes one [`ArchiveRecord`] as a single compact NDJSON line and flushes.
    ///
    /// # Errors
    /// Returns [`RunnerError::Json`] or [`RunnerError::Io`] on failure.
    pub fn write_record(&mut self, record: &ArchiveRecord) -> Result<(), RunnerError> {
        self.buf.clear();
        serde_json::to_writer(&mut self.buf, record)?;
        self.buf.push(b'\n');
        self.writer.write_all(&self.buf)?;
        self.writer.flush()?;
        Ok(())
    }

    /// Returns the underlying writer.
    #[must_use]
    pub fn into_inner(self) -> W {
        self.writer
    }
}

/// Summary produced by [`verify_archive_ndjson`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveVerificationSummary {
    /// Total records parsed.
    pub record_count: usize,
    /// Total verified `StreamBatch` records across all viewers.
    pub verified_batches: usize,
    /// Final verified sequence number per viewer (`None` = public stream).
    pub final_seq_by_viewer: BTreeMap<Option<SeatId>, u64>,
    /// Final verified digest per viewer.
    pub final_digest_by_viewer: BTreeMap<Option<SeatId>, String>,
}

/// Parses an archival NDJSON log and cryptographically verifies every seat's
/// and public spectator stream's `StreamCursor` SHA-256 hash chain from genesis.
///
/// # Errors
/// Returns [`RunnerError::Json`] on malformed lines or
/// [`RunnerError::ArchiveVerification`] if any cursor hash-chain link is broken
/// or tampered.
pub fn verify_archive_ndjson(ndjson: &str) -> Result<ArchiveVerificationSummary, RunnerError> {
    let mut trackers: BTreeMap<Option<SeatId>, BeliefTracker> = BTreeMap::new();
    let mut num_seats: u8 = 2;
    let mut record_count = 0usize;
    let mut verified_batches = 0usize;

    for line in ndjson.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let record: ArchiveRecord = serde_json::from_str(trimmed)?;
        record_count += 1;
        match record {
            ArchiveRecord::MatchHeader {
                num_seats: seats, ..
            } => {
                num_seats = seats;
            }
            ArchiveRecord::StreamBatch { cursor, events, .. } => {
                let tracker = trackers
                    .entry(cursor.viewer)
                    .or_insert_with(|| BeliefTracker::new(cursor.viewer, num_seats));
                tracker.verify_and_apply_batch(&cursor, &events, None)?;
                verified_batches += 1;
            }
            ArchiveRecord::ActionAttempt { .. } | ArchiveRecord::MatchSummary { .. } => {}
        }
    }

    let mut final_seq_by_viewer = BTreeMap::new();
    let mut final_digest_by_viewer = BTreeMap::new();
    for (viewer, tracker) in trackers {
        if let Some(cursor) = tracker.last_cursor() {
            final_seq_by_viewer.insert(viewer, cursor.seq);
            final_digest_by_viewer.insert(viewer, cursor.digest.clone());
        }
    }

    Ok(ArchiveVerificationSummary {
        record_count,
        verified_batches,
        final_seq_by_viewer,
        final_digest_by_viewer,
    })
}
