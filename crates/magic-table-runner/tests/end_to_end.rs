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
    AnswerSpec, BotCapabilities, BotTier, CardRef, ChoiceId, CombatDamageMode, DecisionAnswer,
    DecisionPurpose, DeckCardEntry, DeckDisclosure, DeckSpec, ManaMode, PromptSpec,
    RejectionReasonCode, SeatId, TerminalClassification, TerminalReason, TimeControl,
};
use magic_table_runner::{
    ArchiveWriter, Bo3Config, BotDriver, InProcessBotDriver, InProcessHostDriver,
    LoopShortcutProposal, LoopShortcutReply, MatchConfig, MatchRunner, MockHost, NamedBotSpec,
    NamedHostSpec, SubprocessSpec, TournamentConfig, build_loop_shortcut_reply_prompt,
    run_best_of_three, run_round_robin_tournament, sample_deck_blue_red, sample_deck_commander,
    sample_deck_mechanics_torture, sample_deck_red_aggro, verify_archive_ndjson,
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

#[test]
fn phase3_interactive_tap_mindslaver_modifiers_and_four_player_commander() {
    struct Phase3InspectorBot {
        inner: FirstLegalBot,
        saw_pay_mana: Arc<AtomicBool>,
        saw_mindslaver_redirect: Arc<AtomicBool>,
        saw_modifier_fact: Arc<AtomicBool>,
    }

    impl BotHandler for Phase3InspectorBot {
        fn capabilities(&self) -> BotCapabilities {
            let mut caps = self.inner.capabilities();
            caps.preferred_mana_mode = ManaMode::InteractiveTap;
            caps
        }

        fn choose(&mut self, ctx: &ChooseContext<'_>) -> DecisionAnswer {
            if matches!(ctx.prompt.spec, PromptSpec::PayMana { .. }) {
                self.saw_pay_mana.store(true, Ordering::SeqCst);
            }
            if ctx.prompt.controller_seat != ctx.prompt.affected_seat {
                self.saw_mindslaver_redirect.store(true, Ordering::SeqCst);
                // Under CR 720.4, controller MUST see affected player's hand!
                if let Some(obs) = ctx.observation
                    && let Some(affected) = obs
                        .players
                        .iter()
                        .find(|p| p.seat == ctx.prompt.affected_seat)
                {
                    assert!(
                        affected.hand.is_some(),
                        "Mindslaver controller must see controlled player's hand"
                    );
                }
            }
            if let Some(obs) = ctx.observation {
                for p in &obs.players {
                    for perm in &p.battlefield {
                        if !perm.modifiers_summary.is_empty() {
                            self.saw_modifier_fact.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
            self.inner.choose(ctx)
        }
    }

    // 1. InteractiveTap + Mindslaver + ActiveModifierFact match
    let saw_pay = Arc::new(AtomicBool::new(false));
    let saw_slaver = Arc::new(AtomicBool::new(false));
    let saw_mod = Arc::new(AtomicBool::new(false));
    let mut cfg = MatchConfig::local_default(
        "phase3-mechanics",
        vec![
            sample_deck_mechanics_torture(),
            sample_deck_mechanics_torture(),
        ],
    );
    cfg.mana_mode = ManaMode::InteractiveTap;
    cfg.starting_life = 14;

    let mut host = InProcessHostDriver::new(MockHost::new());
    let mut drivers: Vec<Box<dyn BotDriver>> = vec![
        Box::new(InProcessBotDriver::spawn(Phase3InspectorBot {
            inner: FirstLegalBot::new("p3-s0"),
            saw_pay_mana: Arc::clone(&saw_pay),
            saw_mindslaver_redirect: Arc::clone(&saw_slaver),
            saw_modifier_fact: Arc::clone(&saw_mod),
        })),
        Box::new(InProcessBotDriver::spawn(Phase3InspectorBot {
            inner: FirstLegalBot::new("p3-s1"),
            saw_pay_mana: Arc::clone(&saw_pay),
            saw_mindslaver_redirect: Arc::clone(&saw_slaver),
            saw_modifier_fact: Arc::clone(&saw_mod),
        })),
    ];
    let outcome =
        MatchRunner::run_with_drivers::<_, std::io::Sink>(&cfg, &mut host, &mut drivers, None)
            .expect("phase 3 mechanics match");
    assert_eq!(outcome.winners.len(), 1);
    assert!(
        saw_pay.load(Ordering::SeqCst),
        "InteractiveTap must pose PromptSpec::PayMana"
    );
    assert!(
        saw_slaver.load(Ordering::SeqCst),
        "Mindslaver must trigger controller_seat != affected_seat redirection"
    );
    assert!(
        saw_mod.load(Ordering::SeqCst),
        "Giant Growth must emit ActiveModifierFact"
    );

    // 2. 4-Player Commander Multiplayer Match
    let mut cmdr_cfg = MatchConfig::local_default(
        "phase3-commander-4p",
        vec![
            sample_deck_commander(),
            sample_deck_commander(),
            sample_deck_commander(),
            sample_deck_commander(),
        ],
    );
    cmdr_cfg.format = "commander".to_owned();
    cmdr_cfg.starting_life = 12;
    cmdr_cfg.deck_disclosure = DeckDisclosure::Closed;
    let mut host4 = InProcessHostDriver::new(MockHost::new());
    let mut bots4: Vec<Box<dyn BotDriver>> = (0..4)
        .map(|i| {
            Box::new(InProcessBotDriver::spawn(FirstLegalBot::new(format!(
                "cmdr-bot-{i}"
            )))) as Box<dyn BotDriver>
        })
        .collect();
    let outcome4 =
        MatchRunner::run_with_drivers::<_, std::io::Sink>(&cmdr_cfg, &mut host4, &mut bots4, None)
            .expect("4-player commander match must complete");
    assert_eq!(outcome4.winners.len(), 1);
    assert_eq!(outcome4.bot_capabilities.len(), 4);
}

#[test]
fn phase3_bo3_sideboarding_loop_shortcut_and_round_robin_tournament() {
    // 1. Bo3 Sideboarding flow
    let mut base = MatchConfig::local_default(
        "bo3-test",
        vec![sample_deck_red_aggro(), sample_deck_blue_red()],
    );
    base.starting_life = 10;
    let bo3_cfg = Bo3Config {
        base_config: base,
        min_main_cards: 20,
        wins_needed: 2,
    };
    let sideboard_calls = Arc::new(AtomicUsize::new(0));
    let sb_counter = Arc::clone(&sideboard_calls);
    let bo3 = run_best_of_three(
        &bo3_cfg,
        || Ok(Box::new(InProcessHostDriver::new(MockHost::new()))),
        || {
            Ok(vec![
                Box::new(InProcessBotDriver::spawn(FirstLegalBot::new("bo3-0"))),
                Box::new(InProcessBotDriver::spawn(FirstLegalBot::new("bo3-1"))),
            ])
        },
        move |_seat, prompt, _deck| {
            sb_counter.fetch_add(1, Ordering::SeqCst);
            first_legal_answer(prompt, &BTreeSet::new())
        },
    )
    .expect("Bo3 match must complete");
    assert!(bo3.match_winner.is_some());
    assert!(bo3.games.len() >= 2 && bo3.games.len() <= 3);
    assert!(sideboard_calls.load(Ordering::SeqCst) >= 2);

    // 2. CR 733.2 LoopShortcut prompt/reply negotiation
    let proposal = LoopShortcutProposal {
        proposer: SeatId(0),
        iterations: 100,
        loop_tag: "infinite_mana_loop".to_owned(),
    };
    let loop_prompt =
        build_loop_shortcut_reply_prompt(50, SeatId(1), &proposal).expect("loop prompt");
    let loop_ans = first_legal_answer(&loop_prompt, &BTreeSet::new());
    if let DecisionAnswer::Submit {
        payload: AnswerSpec::MatchControl { details },
        ..
    } = loop_ans
    {
        let parsed: LoopShortcutReply = serde_json::from_value(details).expect("loop reply");
        assert!(parsed.accepted);
    } else {
        panic!("expected MatchControl answer for loop shortcut");
    }

    // 3. Round-Robin Tournament over real stdio subprocesses
    let bin = env!("CARGO_BIN_EXE_table-runner");
    let tourney_cfg = TournamentConfig {
        hosts: vec![NamedHostSpec {
            name: "mock".to_owned(),
            spec: SubprocessSpec {
                program: bin.to_owned(),
                args: vec!["mock-host".to_owned()],
            },
        }],
        bots: vec![
            NamedBotSpec {
                name: "bot-a".to_owned(),
                spec: SubprocessSpec {
                    program: bin.to_owned(),
                    args: vec![
                        "mock-bot".to_owned(),
                        "--name".to_owned(),
                        "bot-a".to_owned(),
                    ],
                },
            },
            NamedBotSpec {
                name: "bot-b".to_owned(),
                spec: SubprocessSpec {
                    program: bin.to_owned(),
                    args: vec![
                        "mock-bot".to_owned(),
                        "--name".to_owned(),
                        "bot-b".to_owned(),
                    ],
                },
            },
        ],
        decks: [sample_deck_red_aggro(), sample_deck_blue_red()],
        games_per_pair: 1,
        format: "freeform".to_owned(),
        starting_life: 10,
        deck_disclosure: DeckDisclosure::Open,
        mana_mode: ManaMode::EngineAutopay,
        combat_damage_mode: CombatDamageMode::Manual,
        time_control: TimeControl {
            bank_ms: 30_000,
            increment_ms: 250,
            max_decision_ms: 5_000,
            network_grace_ms: 0,
            reconnect_grace_ms: 0,
        },
        max_retries_per_decision: 2,
        base_seed: 900,
    };
    let report = run_round_robin_tournament(&tourney_cfg).expect("tournament");
    assert_eq!(report.total_games, 2);
    assert_eq!(report.total_skipped, 0);
    let cell_a = report.cell("mock", "bot-a").expect("cell a");
    assert_eq!(cell_a.games_played, 2);
    assert_eq!(cell_a.technical_forfeits, 0);
    assert!(report.render_markdown_table().contains("| mock | bot-a |"));
}
