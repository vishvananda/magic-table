#![forbid(clippy::wildcard_enum_match_arm)]

use std::collections::BTreeSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use magic_table_botkit::{
    BotHandler, ChooseContext, FirstLegalBot, RejectedContext, client::first_legal_answer,
};
use magic_table_proto::{
    AnswerSpec, BotCapabilities, BotTier, CardRef, ChoiceId, DecisionAnswer, DecisionPurpose,
    DeckCardEntry, DeckDisclosure, DeckSpec, ManaMode, PromptSpec, RejectionReasonCode, SeatId,
    TerminalClassification, TerminalReason,
};
use magic_table_runner::{
    ArchiveWriter, BotDriver, InProcessBotDriver, InProcessHostDriver, MatchConfig, MatchRunner,
    MockHost, SubprocessSpec, sample_deck_blue_red, sample_deck_red_aggro, verify_archive_ndjson,
};

#[test]
fn in_process_match_exercises_staged_cancel_scry_redaction_and_archive_hash_chain() {
    struct CancelOnceThenPlayBot {
        inner: FirstLegalBot,
        canceled_once: Arc<AtomicBool>,
        saw_scry: Arc<AtomicBool>,
        saw_hidden_opponent_hand: Arc<AtomicBool>,
    }

    impl BotHandler for CancelOnceThenPlayBot {
        fn capabilities(&self) -> BotCapabilities {
            self.inner.capabilities()
        }

        fn choose(&mut self, ctx: &ChooseContext<'_>) -> DecisionAnswer {
            if let Some(obs) = ctx.observation {
                for player in &obs.players {
                    if Some(player.seat) == obs.viewer {
                        assert!(player.hand.is_some(), "own hand MUST be visible");
                    } else {
                        assert!(
                            player.hand.is_none(),
                            "opponent hand MUST be redacted (None)"
                        );
                        self.saw_hidden_opponent_hand.store(true, Ordering::SeqCst);
                    }
                }
            }
            if ctx.prompt.purpose == DecisionPurpose::Scry {
                self.saw_scry.store(true, Ordering::SeqCst);
            }
            if ctx.prompt.can_cancel
                && ctx.prompt.purpose == DecisionPurpose::AnnounceTargets
                && !self.canceled_once.swap(true, Ordering::SeqCst)
            {
                return DecisionAnswer::Cancel {
                    interaction_id: ctx.prompt.interaction_id.clone(),
                };
            }
            self.inner.choose(ctx)
        }

        fn on_action_rejected(&mut self, ctx: &RejectedContext<'_>) -> DecisionAnswer {
            self.inner.on_action_rejected(ctx)
        }
    }

    let canceled_once = Arc::new(AtomicBool::new(false));
    let saw_scry = Arc::new(AtomicBool::new(false));
    let saw_hidden = Arc::new(AtomicBool::new(false));

    let bot0 = CancelOnceThenPlayBot {
        inner: FirstLegalBot::new("seat0-cancel-tester"),
        canceled_once: Arc::clone(&canceled_once),
        saw_scry: Arc::clone(&saw_scry),
        saw_hidden_opponent_hand: Arc::clone(&saw_hidden),
    };
    let bot1 = CancelOnceThenPlayBot {
        inner: FirstLegalBot::new("seat1-scry-tester"),
        canceled_once: Arc::new(AtomicBool::new(true)), // already done
        saw_scry: Arc::clone(&saw_scry),
        saw_hidden_opponent_hand: Arc::clone(&saw_hidden),
    };

    let mut host = InProcessHostDriver::new(MockHost::new());
    let mut drivers: Vec<Box<dyn BotDriver>> = vec![
        Box::new(InProcessBotDriver::spawn(bot0)),
        Box::new(InProcessBotDriver::spawn(bot1)),
    ];

    let mut config = MatchConfig::local_default(
        "inproc-e2e-1",
        vec![sample_deck_red_aggro(), sample_deck_blue_red()],
    );
    config.deck_disclosure = DeckDisclosure::Closed;
    config.starting_life = 12;

    let mut archive_buf = Vec::new();
    let mut archive = ArchiveWriter::new(&mut archive_buf);
    let outcome =
        MatchRunner::run_with_drivers(&config, &mut host, &mut drivers, Some(&mut archive))
            .expect("in-process match should succeed");

    assert_eq!(outcome.winners.len(), 1);
    assert_eq!(
        outcome.classification,
        TerminalClassification::Gameplay {
            reason: TerminalReason::RulesOutcome
        }
    );
    assert_eq!(outcome.total_retries, 0);
    assert!(outcome.total_steps >= 6);
    assert!(
        canceled_once.load(Ordering::SeqCst),
        "must have exercised CR 601.2 Cancel rollback"
    );
    assert!(
        saw_hidden.load(Ordering::SeqCst),
        "must have observed redacted opponent hand"
    );

    let ndjson = String::from_utf8(archive_buf).expect("valid utf8 archive");
    let verified = verify_archive_ndjson(&ndjson).expect("hash chain verification must succeed");
    assert!(verified.verified_batches >= 6);
    assert!(verified.final_seq_by_viewer.contains_key(&Some(SeatId(0))));
    assert!(verified.final_seq_by_viewer.contains_key(&Some(SeatId(1))));
    assert!(verified.final_seq_by_viewer.contains_key(&None));

    // Tampering a single archived event must break StreamCursor verification!
    let tampered = ndjson.replacen("\"life_changed\"", "\"player_eliminated\"", 1);
    assert_ne!(tampered, ndjson);
    assert!(
        verify_archive_ndjson(&tampered).is_err(),
        "tampered archive MUST fail hash-chain verification"
    );
}

#[test]
fn illegal_action_retry_recovers_and_retry_exhaustion_forfeits() {
    struct BadOnceBot {
        failed_once: Arc<AtomicBool>,
        rejected_count: Arc<AtomicUsize>,
        always_fail: bool,
    }

    impl BotHandler for BadOnceBot {
        fn capabilities(&self) -> BotCapabilities {
            BotCapabilities {
                bot_name: "bad-once-bot".to_owned(),
                engine_family: "test".to_owned(),
                bot_tier: BotTier::Tier0RedactedPolicy,
                requires_open_decklist: false,
                max_seats: 4,
                preferred_mana_mode: ManaMode::EngineAutopay,
            }
        }

        fn choose(&mut self, ctx: &ChooseContext<'_>) -> DecisionAnswer {
            if self.always_fail
                || (matches!(ctx.prompt.spec, PromptSpec::SelectAction { .. })
                    && !self.failed_once.swap(true, Ordering::SeqCst))
            {
                return DecisionAnswer::Submit {
                    interaction_id: ctx.prompt.interaction_id.clone(),
                    payload: AnswerSpec::Choose {
                        choice_id: ChoiceId("definitely_illegal_choice".to_owned()),
                    },
                };
            }
            first_legal_answer(ctx.prompt, &BTreeSet::new())
        }

        fn on_action_rejected(&mut self, ctx: &RejectedContext<'_>) -> DecisionAnswer {
            self.rejected_count.fetch_add(1, Ordering::SeqCst);
            assert_eq!(ctx.reason_code, RejectionReasonCode::UnknownChoiceOrHandle);
            if self.always_fail {
                return DecisionAnswer::Submit {
                    interaction_id: ctx.prompt.interaction_id.clone(),
                    payload: AnswerSpec::Choose {
                        choice_id: ChoiceId("still_illegal".to_owned()),
                    },
                };
            }
            first_legal_answer(ctx.prompt, &BTreeSet::new())
        }
    }

    // Case 1: One illegal action followed by valid retry -> match finishes cleanly with total_retries == 1.
    let rejected_count = Arc::new(AtomicUsize::new(0));
    let mut host = InProcessHostDriver::new(MockHost::new());
    let mut bots: Vec<Box<dyn BotDriver>> = vec![
        Box::new(InProcessBotDriver::spawn(BadOnceBot {
            failed_once: Arc::new(AtomicBool::new(false)),
            rejected_count: Arc::clone(&rejected_count),
            always_fail: false,
        })),
        Box::new(InProcessBotDriver::spawn(FirstLegalBot::new("clean-bot"))),
    ];
    let mut config = MatchConfig::local_default(
        "retry-recover-1",
        vec![sample_deck_red_aggro(), sample_deck_red_aggro()],
    );
    config.starting_life = 10;
    let outcome =
        MatchRunner::run_with_drivers::<_, std::io::Sink>(&config, &mut host, &mut bots, None)
            .expect("retry recovery match");
    assert_eq!(outcome.total_retries, 1);
    assert_eq!(rejected_count.load(Ordering::SeqCst), 1);
    assert!(matches!(
        outcome.classification,
        TerminalClassification::Gameplay { .. }
    ));

    // Case 2: Always illegal -> exhausts retries and records TechnicalForfeit(illegal_action_limit).
    let mut host2 = InProcessHostDriver::new(MockHost::new());
    let mut bots2: Vec<Box<dyn BotDriver>> = vec![
        Box::new(InProcessBotDriver::spawn(BadOnceBot {
            failed_once: Arc::new(AtomicBool::new(false)),
            rejected_count: Arc::new(AtomicUsize::new(0)),
            always_fail: true,
        })),
        Box::new(InProcessBotDriver::spawn(FirstLegalBot::new("clean-bot"))),
    ];
    let outcome2 =
        MatchRunner::run_with_drivers::<_, std::io::Sink>(&config, &mut host2, &mut bots2, None)
            .expect("retry forfeit match");
    assert_eq!(outcome2.winners, vec![SeatId(1)]);
    assert_eq!(
        outcome2.classification,
        TerminalClassification::TechnicalForfeit {
            offending_seat: SeatId(0),
            cause: "illegal_action_limit".to_owned(),
        }
    );
    assert_eq!(outcome2.total_retries, 3); // initial + 2 retries = 3 rejected attempts
}

#[test]
fn validate_deck_preflight_classifies_unknown_cards_before_turn_one() {
    let bad_deck = DeckSpec {
        main: vec![DeckCardEntry {
            card: CardRef::normal("Totally Unknown Custom Spell", None),
            count: 20,
        }],
        sideboard: Vec::new(),
        commanders: Vec::new(),
        companion: None,
    };
    let config =
        MatchConfig::local_default("preflight-skip", vec![bad_deck, sample_deck_red_aggro()]);
    let mut host = InProcessHostDriver::new(MockHost::new());
    let mut bots: Vec<Box<dyn BotDriver>> = vec![
        Box::new(InProcessBotDriver::spawn(FirstLegalBot::new("b0"))),
        Box::new(InProcessBotDriver::spawn(FirstLegalBot::new("b1"))),
    ];
    let outcome =
        MatchRunner::run_with_drivers::<_, std::io::Sink>(&config, &mut host, &mut bots, None)
            .expect("preflight check should succeed cleanly");
    assert_eq!(outcome.total_steps, 0);
    assert_eq!(outcome.unsupported_deck_cards.len(), 1);
    assert_eq!(outcome.unsupported_deck_cards[0].0, SeatId(0));
}

#[test]
fn local_stdio_subprocess_end_to_end_match() {
    let bin = env!("CARGO_BIN_EXE_table-runner");
    let host_spec = SubprocessSpec {
        program: bin.to_owned(),
        args: vec!["mock-host".to_owned()],
    };
    let bot0_spec = SubprocessSpec {
        program: bin.to_owned(),
        args: vec![
            "mock-bot".to_owned(),
            "--name".to_owned(),
            "stdio-bot-0".to_owned(),
        ],
    };
    let bot1_spec = SubprocessSpec {
        program: bin.to_owned(),
        args: vec![
            "mock-bot".to_owned(),
            "--name".to_owned(),
            "stdio-bot-1".to_owned(),
        ],
    };

    let mut config = MatchConfig::local_default(
        "stdio-e2e-1",
        vec![sample_deck_red_aggro(), sample_deck_blue_red()],
    );
    config.starting_life = 10;

    let mut archive_bytes = Vec::new();
    let mut archive = ArchiveWriter::new(&mut archive_bytes);
    let outcome = MatchRunner::run_subprocesses(
        &config,
        &host_spec,
        &[bot0_spec, bot1_spec],
        Some(&mut archive),
    )
    .expect("stdio subprocess match must complete");

    assert_eq!(outcome.winners.len(), 1);
    assert_eq!(
        outcome.classification,
        TerminalClassification::Gameplay {
            reason: TerminalReason::RulesOutcome
        }
    );
    assert_eq!(outcome.total_retries, 0);
    assert!(outcome.total_steps >= 6);

    let ndjson = String::from_utf8(archive_bytes).expect("utf8");
    let verified = verify_archive_ndjson(&ndjson).expect("stdio archive hash chain must verify");
    assert!(verified.verified_batches >= 6);
}

#[test]
fn concede_classifies_as_gameplay_conceded_not_technical_forfeit() {
    struct ConcedeBot;
    impl BotHandler for ConcedeBot {
        fn capabilities(&self) -> BotCapabilities {
            FirstLegalBot::new("conceder").capabilities()
        }
        fn choose(&mut self, _ctx: &ChooseContext<'_>) -> DecisionAnswer {
            DecisionAnswer::Concede
        }
    }

    let config = MatchConfig::local_default(
        "concede-1",
        vec![sample_deck_red_aggro(), sample_deck_red_aggro()],
    );
    let mut host = InProcessHostDriver::new(MockHost::new());
    let mut drivers: Vec<Box<dyn BotDriver>> = vec![
        Box::new(InProcessBotDriver::spawn(ConcedeBot)),
        Box::new(InProcessBotDriver::spawn(FirstLegalBot::new("winner"))),
    ];
    let outcome =
        MatchRunner::run_with_drivers::<_, std::io::Sink>(&config, &mut host, &mut drivers, None)
            .expect("concede match");
    assert_eq!(outcome.winners, vec![SeatId(1)]);
    assert_eq!(
        outcome.classification,
        TerminalClassification::Gameplay {
            reason: TerminalReason::Conceded
        }
    );
}
