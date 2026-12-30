//! Replays of both lost-answer cases through the injector, hook helper and daemon routes.

use super::quiet_depth::Replay;
use super::*;
use crate::agent_reply::{self, FinalDelivery};
use crate::agents::{self, Agent, Origin, Route};
use serde_json::json;

impl Replay {
    async fn note(&self, from: &Agent, to: &Agent, text: &str, hop: u32) -> i64 {
        let out = agents::Outgoing {
            agent: to.name.clone(), agent_id: Some(to.id), text: text.into(),
            from: from.name.clone(), from_session: from.session_id,
            route: Route { origin: Origin::Human, hop, reply_to: None },
        };
        agents::quiet(&self.hub, out).await.unwrap().msg_id
    }

    async fn final_delivery(&self, question: i64) -> FinalDelivery {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let row = self.hub.store.agent_message(question).unwrap().unwrap();
                if let Some(outcome) = row.final_delivery && outcome != FinalDelivery::Pending {
                    return outcome;
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("final message delivery never settled")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_human_session_send_shows_a_deep_note_and_wakes_the_next_agent_at_hop_one() {
    let replay = Replay::new().await;
    let [alpha, beta] = ["alpha", "beta"].map(|name| replay.hub.agents.get(name).unwrap());
    replay.note(&beta, &alpha, "Earlier report", 8).await;

    let send = crate::rpc::dispatch(&replay.hub, &crate::devices::Principal::Local, "session.send",
        json!({"id": alpha.session_id, "text": "Continue"}));
    let (sent, context) = tokio::join!(send, replay.submitted_turn(&alpha));
    assert_eq!(sent.map_err(|e| e.0).unwrap()["delivered"], true);
    assert!(String::from_utf8_lossy(&context).contains("Earlier report"));
    assert_eq!(replay.hub.agents.prov(alpha.session_id.unwrap()).unwrap().hop, 0);

    let (sent, _) = tokio::join!(replay.send(&alpha, &beta), replay.submitted_turn(&beta));
    assert_eq!(sent.unwrap().1.hop, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chain_prompt_still_takes_the_depth_of_the_note_it_shows() {
    let replay = Replay::new().await;
    let [alpha, beta] = ["alpha", "beta"].map(|name| replay.hub.agents.get(name).unwrap());
    let id = alpha.session_id.unwrap();
    replay.note(&beta, &alpha, "Earlier report", 8).await;
    replay.hub.note_human_input(id);
    let source = agents::Source::Chain(agents::Prov { origin: Origin::Human, hop: 1, msg_id: None });
    let send = crate::inject::send(&replay.hub, id, "Continue".into(), Default::default(), beta.name.clone(), source);
    let (sent, context) = tokio::join!(send, replay.submitted_turn(&alpha));
    assert!(sent.unwrap().delivered);
    assert!(String::from_utf8_lossy(&context).contains("Earlier report"));
    assert_eq!(replay.hub.agents.prov(id).unwrap().hop, 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_human_first_prompt_passed_on_the_command_line_keeps_hop_zero() {
    use muster_terminal_protocol::{Command, Request, Response, TerminalStatus, wire::{self, Frame}};
    let (host, directory, server) = crate::terminal::testing::fake_host("first-prompt", |listener| {
        let mut subscriptions = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request: Request = wire::read(&mut stream).unwrap().decode().unwrap();
            let response = match request.command {
                Command::Inventory => Response::Inventory(vec![]),
                Command::Events | Command::InputStream => {
                    wire::write(&mut stream, &Frame::json(&Response::Attached).unwrap()).unwrap();
                    subscriptions.push(stream);
                    continue;
                }
                Command::Spawn(spec) => {
                    assert_eq!(spec.args.last().unwrap(), "Continue");
                    let status = TerminalStatus { run: spec.run, pid: Some(1), alive: true, drained: false,
                        has_processes: true, exit_code: None, title: None, cols: spec.cols, rows: spec.rows,
                        output_seq: 0, last_output_at: 0, application_cursor: false, log_persisted: true, cwd: spec.cwd };
                    wire::write(&mut stream, &Frame::json(&Response::Status(status)).unwrap()).unwrap();
                    return spec.env["MUSTER_TOKEN"].clone();
                }
                _ => panic!("unexpected terminal request"),
            };
            wire::write(&mut stream, &Frame::json(&response).unwrap()).unwrap();
        }
        unreachable!()
    });
    let hub = fixture(Some(host));
    let req = json!({"channel_id": 1, "kind": "claude", "cwd": directory, "prompt": "Continue"});
    let session = hub.spawn_session(serde_json::from_value(req).unwrap()).await.unwrap();
    let token = server.join().unwrap();
    let route = Route { origin: Origin::Human, hop: 8, reply_to: None };
    crate::quiet::send_session(&hub, &session, "alpha".into(), None, route, "Earlier report".into(), None, crate::quiet::Carrier::Message).unwrap();
    let offered = crate::quiet::take(&hub, session.id, None).await.unwrap();
    assert!(offered["context"].as_str().unwrap().contains("Earlier report"));
    hub.handle_hook(&token, "UserPromptSubmit", json!({"prompt": "Continue"})).unwrap();
    assert_eq!(hub.agents.prov(session.id).unwrap().hop, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proof_b_a_final_message_answering_a_waking_tell_reaches_the_sender() {
    let replay = Replay::new().await;
    let hub = &replay.hub;
    let [alpha, beta] = ["alpha", "beta"].map(|name| hub.agents.get(name).unwrap());
    let st = crate::mcp::McpState::new(crate::mcp::backend::HubBackend(hub.clone()));
    let args = json!({"agent": "beta", "text": "Ready?", "wake": true});
    let (sent, _) = tokio::join!(crate::mcp::tools::call_tool(&st, 1, "tell_agent", &args), replay.submitted_turn(&beta));
    let sent = sent.unwrap();
    assert!(!sent.is_error, "{}", sent.text);
    let delivery: serde_json::Value = serde_json::from_str(&sent.text).unwrap();
    let id = delivery["msg_id"].as_i64().unwrap();
    let hop = delivery["hop"].as_u64().unwrap() as u32;
    replay.hook("beta", "Stop", json!({"last_assistant_message": "Ready for review"})).await;
    let FinalDelivery::Agent { msg } = replay.final_delivery(id).await else { panic!("expected a quiet note") };
    let row = hub.store.agent_message(id).unwrap().unwrap();
    assert_eq!(row.reply.as_deref(), Some("Ready for review"));
    assert!(row.answer.is_none());
    let notes = hub.store.agent_messages(Some(alpha.id), None, 10).unwrap();
    assert_eq!(notes.len(), 1);
    let note = &notes[0];
    assert_eq!((note.id, note.quiet, note.reply_to, note.hop), (msg, true, Some(id), hop + 1));
    assert_eq!(note.text.as_ref().unwrap(), &format!("Answer to your message {id} (its turn's final message):\nReady for review"));
    assert!(replay.input.inputs.lock().is_empty());
    assert!(hub.store.waiting_quiet_for_agent(alpha.id, 0).unwrap().is_empty(), "a switch must never turn this note into a waking message");
    let late = agent_reply::reply(hub, 2, id, "The review is complete".into(), false).await.unwrap();
    assert_eq!(late["status"], "delivered");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proof_a_a_reply_to_a_hop_1_question_is_never_refused_for_depth() {
    let replay = Replay::new().await;
    let hub = &replay.hub;
    let [alpha, beta, gamma] = ["alpha", "beta", "gamma"].map(|name| hub.agents.get(name).unwrap());
    replay.note(&gamma, &alpha, "Earlier report", 6).await;
    let question = replay.note(&alpha, &gamma, "Please check the report", 1).await;
    hub.note_human_input(1);
    let context = replay.hook("alpha", "UserPromptSubmit", json!({"prompt": "Continue", "permission_mode": "default"})).await;
    assert!(String::from_utf8_lossy(&context).contains("Earlier report"));
    assert_eq!(hub.agents.send_prov(1).unwrap().hop, 0);

    let (first, _) = tokio::join!(replay.send(&alpha, &beta), replay.submitted_turn(&beta));
    let (second, context) = tokio::join!(replay.send(&beta, &gamma), replay.submitted_turn(&gamma));
    assert_eq!((first.unwrap().1.hop, second.unwrap().1.hop), (1, 2));
    assert!(String::from_utf8_lossy(&context).contains("Please check the report"));
    replay.hook("gamma", "PreToolUse", json!({"tool_name": "Read"})).await;
    // The hook helper delivered the context. Confirm it independently of this fixture's
    // scheduling of subsequent tool callbacks.
    hub.store.set_agent_message_delivered(question, now_ms()).unwrap();
    let reply = agent_reply::reply(hub, 3, question, "Checked".into(), true).await.unwrap();
    crate::inject::clear_queue(hub, 1).unwrap();
    assert_eq!((reply["status"].as_str(), reply["hop"].as_u64()), (Some("delivered"), Some(2)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_timed_out_ask_gets_a_quiet_final_message() {
    for waiting in [true, false] {
        let replay = Replay::new().await;
        let hub = &replay.hub;
        let beta = hub.agents.get("beta").unwrap();
        let ask = agents::ask(hub, "beta", "Status?".into(), Some(1), None,
            if waiting { Duration::from_secs(10) } else { Duration::ZERO });
        let stop = || replay.hook("beta", "Stop", json!({"last_assistant_message": "Complete"}));
        let (result, _) = tokio::join!(ask, async {
            replay.submitted_turn(&beta).await;
            if waiting { stop().await; }
        });
        let result = result.unwrap();
        let question = result["msg_id"].as_i64().unwrap();
        if waiting {
            assert_eq!(result["reply"], "Complete");
            assert_eq!(replay.final_delivery(question).await, FinalDelivery::Returned);
            assert_eq!(hub.store.quiet_count(None, 1, Some(1), 0).unwrap(), 0);
        } else {
            assert_eq!(result["timed_out"], true);
            stop().await;
            assert!(matches!(replay.final_delivery(question).await, FinalDelivery::Session { .. }));
            let note = crate::quiet::take(hub, 1, None).await.unwrap();
            assert!(note["context"].as_str().unwrap().contains("Complete"));
            assert!(note["context"].as_str().unwrap().contains(&format!("hop={}", result["hop"].as_u64().unwrap()+1)));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_final_on_the_last_hop_reaches_a_waiting_ask_or_returns_as_a_quiet_note() {
    for tool in ["ask_agent", "tell_agent"] {
        let replay = Replay::new().await;
        let hub = &replay.hub;
        let beta = hub.agents.get("beta").unwrap();
        hub.agents.set_prov(1, Some(agents::Prov { origin: Origin::Human, hop: 23, msg_id: None })).unwrap();
        let mut args = json!({"agent": "beta", "text": "Status?"});
        if tool == "tell_agent" { args["wake"] = json!(true); }
        else { args["timeout_seconds"] = json!(10); }
        let (sent, _) = tokio::join!(crate::mcp::call_as(hub, 1, tool, args), async {
            replay.submitted_turn(&beta).await;
            assert_eq!(hub.agents.prov(2).unwrap().hop, 24);
            let denied = crate::mcp::call_as(hub, 2, "tell_agent",
                json!({"agent":"alpha","text":"Done","wake":true})).await.unwrap_err();
            assert_eq!(denied, "agent message chain too deep: this would be hop 25 and the maximum is 24 for origin=human. Put your answer in this turn's final message for alpha: a waiting ask_agent gets it, and a Claude sender can get it as a quiet note after tell_agent(wake=true). For others, use note_append on a shared note or ask the human with post_to_channel (the human's next message starts at hop 0).");
            replay.hook("beta", "Stop", json!({"last_assistant_message":"Complete"})).await;
        });
        let sent: serde_json::Value = serde_json::from_str(&sent.unwrap()).unwrap();
        let id = sent["msg_id"].as_i64().unwrap();
        if tool == "ask_agent" {
            assert_eq!(sent["reply"], "Complete");
            assert_eq!(replay.final_delivery(id).await, FinalDelivery::Returned);
        } else {
            let FinalDelivery::Agent { msg } = replay.final_delivery(id).await else { panic!("expected a quiet note") };
            let row = hub.store.agent_message(msg).unwrap().unwrap();
            assert_eq!((row.quiet, row.hop, row.reply_to), (true, 25, Some(id)));
            let received = crate::quiet::take(hub, 1, None).await.unwrap();
            assert!(received["context"].as_str().unwrap().contains("Complete"));
            let human = crate::rpc::dispatch(hub, &crate::devices::Principal::Local, "session.send",
                json!({"id": 2, "text":"Please continue"}));
            let (sent, _) = tokio::join!(human, replay.submitted_turn(&beta));
            assert_eq!(sent.map_err(|e| e.0).unwrap()["delivered"], true);
            let gamma = hub.agents.get("gamma").unwrap();
            let (next, _) = tokio::join!(replay.send(&beta, &gamma), replay.submitted_turn(&gamma));
            assert_eq!(next.unwrap().1, Route { origin: Origin::Human, hop: 0, reply_to: None });
        }
    }
}

async fn working_on_the_last_hop() -> Replay {
    let replay = Replay::new().await;
    let [alpha, beta] = ["alpha", "beta"].map(|name| replay.hub.agents.get(name).unwrap());
    replay.hub.agents.set_prov(1, Some(agents::Prov { origin: Origin::Human, hop: 23, msg_id: None })).unwrap();
    let (sent, _) = tokio::join!(replay.send(&alpha, &beta), replay.submitted_turn(&beta));
    assert_eq!(sent.unwrap().1.hop, 24);
    assert_eq!(replay.hub.agents.prov(2).unwrap().hop, 24);
    replay
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_on_the_last_hop_can_write_and_append_a_note_another_agent_reads() {
    let replay = working_on_the_last_hop().await;
    let call = |sid, name, args| crate::mcp::call_as(&replay.hub, sid, name, args);
    let created = call(2, "note_write", json!({"title":"Results","text":"Build passed"})).await.unwrap();
    let note: serde_json::Value = serde_json::from_str(&created).unwrap();
    let id = &note["note_id"];
    call(2, "note_append", json!({"note_id":id,"text":"Ready for review"})).await.unwrap();
    let read = call(3, "note_read", json!({"note_id":id})).await.unwrap();
    let read: serde_json::Value = serde_json::from_str(&read).unwrap();
    assert_eq!(read["text"], "Build passed\nReady for review");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_on_the_last_hop_can_post_a_question_to_the_humans_timeline() {
    let replay = working_on_the_last_hop().await;
    let hub = &replay.hub;
    crate::mcp::call_as(hub, 2, "post_to_channel", json!({"text":"Please review"})).await.unwrap();
    assert!(hub.timeline(hub.session(2).unwrap().channel_id, None, 10).iter()
        .any(|e| e.kind == EventKind::AgentPost && e.data["text"] == "Please review"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_agent_can_reply_when_its_queued_prompt_starts_a_turn() {
    let replay = Replay::new().await;
    let hub = &replay.hub;
    let [alpha, beta] = ["alpha", "beta"].map(|name| hub.agents.get(name).unwrap());
    crate::inject::spawn_tasks(hub.clone());
    hub.set_state_for_test(2, AgentState::Working);
    let (delivery, _) = replay.send(&alpha, &beta).await.unwrap();
    let id = delivery.msg_id;
    assert!(!delivery.delivered && delivery.queued == 1);
    let answer = || agent_reply::reply(hub, 2, id, "Complete".into(), false);
    assert_eq!(answer().await.unwrap_err().to_string(), format!("message {id} hasn't reached you yet (it is still waiting in your input queue). Watch for [muster msg {id} …] when Muster starts its turn from the queue, then call reply with msg_id {id}."));
    replay.hook("beta", "Stop", json!({})).await;
    replay.submitted_turn(&beta).await;
    assert_eq!(hub.agents.prov(2).unwrap().msg_id, Some(id));
    assert_eq!(answer().await.unwrap()["status"], "delivered");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn final_messages_check_the_live_kind_and_antigravity_switch() {
    for (saved, kind, on) in [
        (SessionKind::Codex, SessionKind::Codex, false),
        (SessionKind::Antigravity, SessionKind::Antigravity, false),
        (SessionKind::Antigravity, SessionKind::Antigravity, true),
        (SessionKind::Claude, SessionKind::Antigravity, false),
    ] {
        let replay = Replay::with_sender_kind(saved).await;
        let hub = &replay.hub;
        let [alpha, beta] = ["alpha", "beta"].map(|name| hub.agents.get(name).unwrap());
        hub.edit_session_for_test(1, |s| s.kind = kind);
        crate::agy_switch::set(hub, on, true).unwrap();
        for sender in ["alpha", "session:1"] {
            let m = agents::message_record(&beta, sender, Some(1),
                Route { origin: Origin::Human, hop: 2, reply_to: None }, "Status?");
            let id = hub.store.insert_agent_message(&m).unwrap();
            let prov = agents::Prov { origin: m.origin, hop: m.hop, msg_id: Some(id) };
            hub.agents.on_delivered(2, agents::Source::Chain(prov), now_ms()).unwrap();
            hub.handle_hook("beta", "Stop", json!({"last_assistant_message": "Complete"})).unwrap();
            let FinalDelivery::Log { reason } = replay.final_delivery(id).await else { panic!("expected log only") };
            if kind == SessionKind::Antigravity && !on {
                assert!(reason.contains(crate::agy_switch::REFUSAL), "{reason}");
            } else {
                assert!(reason.contains("only Claude sessions can"), "{reason}");
            }
            assert_eq!(hub.store.agent_message(id).unwrap().unwrap().reply.as_deref(), Some("Complete"));
        }
        assert!(hub.store.agent_messages(Some(alpha.id), None, 10).unwrap().is_empty());
        assert_eq!(hub.store.quiet_count(None, 1, Some(1), 0).unwrap(), 0);
        assert!(replay.input.inputs.lock().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_finishes_each_pending_final_once_and_keeps_the_explicit_reply_separate() {
    let replay = Replay::new().await;
    let hub = &replay.hub;
    let [alpha, beta] = ["alpha", "beta"].map(|name| hub.agents.get(name).unwrap());
    for sender in ["alpha", "session:1"] {
        let m = agents::message_record(&beta, sender, Some(1),
            Route { origin: Origin::Human, hop: 24, reply_to: None }, "Status?");
        let id = hub.store.insert_agent_message(&m).unwrap();
        hub.store.commit_hook(&json!({}), Some((id, "Complete")), None, None, None, None).unwrap();
        assert!(agent_reply::unfinished(hub).is_empty());
        assert!(hub.store.pending_final_messages().unwrap().contains(&id));
        tokio::join!(agent_reply::resume_finals(hub, vec![id]), agent_reply::resume_finals(hub, vec![id]));
        let final_note = replay.final_delivery(id).await;
        assert!(!hub.store.pending_final_messages().unwrap().contains(&id));
        let late = agent_reply::reply(hub, 2, id, "Follow-up".into(), true).await.unwrap();
        assert_eq!(late["status"], "delivered", "{late}");
        if sender == "alpha" {
            let FinalDelivery::Agent { msg } = final_note else { panic!("expected an agent note") };
            assert_ne!(Some(msg), late["delivered_as"].as_i64());
            assert_eq!(hub.store.quiet_count_agent(alpha.id, 0).unwrap(), 2);
        } else {
            let FinalDelivery::Session { quiet_id } = final_note else { panic!("expected a session note") };
            assert_ne!(quiet_id, hub.store.quiet_session_carrier(1, id).unwrap().unwrap().id);
            assert_eq!(hub.store.quiet_count(None, 1, Some(1), 0).unwrap(), 2);
        }
    }
    assert!(replay.input.inputs.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn twenty_four_waking_links_end_with_one_unanswerable_quiet_note() {
    let replay = Replay::new().await;
    let hub = &replay.hub;
    let [alpha, beta] = ["alpha", "beta"].map(|name| hub.agents.get(name).unwrap());
    hub.agents.set_prov(1, Some(agents::Prov { origin: Origin::Human, hop: 0, msg_id: None })).unwrap();
    let (first, _) = tokio::join!(replay.send(&alpha, &beta), replay.submitted_turn(&beta));
    let (sent, route) = first.unwrap();
    assert_eq!(route.hop, 1);
    let mut id = sent.msg_id;
    for hop in 2..=24 {
        let (from, to) = if hop % 2 == 0 { (&beta, &alpha) } else { (&alpha, &beta) };
        replay.hook(&to.name, "Stop", json!({})).await;
        let (result, _) = tokio::join!(
            agent_reply::reply(hub, from.session_id.unwrap(), id, "Next?".into(), true),
            replay.submitted_turn(to)
        );
        let result = result.unwrap();
        assert_eq!(result["hop"], hop);
        let carried = result["delivered_as"].as_i64().unwrap();
        let row = hub.store.agent_message(carried).unwrap().unwrap();
        assert_eq!((row.reply_to, row.quiet), (Some(id), false));
        id = carried;
    }
    let end = agent_reply::reply(hub, 1, id, "Done".into(), true).await.unwrap();
    assert_eq!(end["hop"], 25);
    assert!(end["note"].as_str().unwrap().contains("delivered as an end-of-chain note"));
    // Beta was to be woken and isn't. The timeline says so once, and nothing before the last hop did.
    let notices: Vec<_> = hub.timeline(hub.session(2).unwrap().channel_id, None, 1000).into_iter()
        .filter(|e| e.kind == EventKind::System && e.data.get("hop_limit").is_some()).map(|e| e.data).collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["hop_limit"], json!({"from": "alpha", "from_session": 1, "to": "beta", "tool": "reply",
        "origin": "human", "hop": 25, "max": 24, "quiet": true}));
    assert!(notices[0]["text"].as_str().unwrap().contains("wakes nobody") && notices[0]["level"] == "warn");
    let note = end["delivered_as"].as_i64().unwrap();
    assert!(hub.store.agent_message(note).unwrap().unwrap().quiet);
    assert!(replay.input.inputs.lock().is_empty());
    assert!(agent_reply::reply(hub, 2, note, "More?".into(), true).await.unwrap_err().to_string().contains("end-of-chain"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_blocked_stop_keeps_an_ask_active_until_the_accepted_reply() {
    for via_notify in [false, true] {
        let replay = Replay::with_sender_kind(SessionKind::Codex).await;
        let hub = &replay.hub;
        let alpha = hub.agents.get("alpha").unwrap();
        let ask = agents::ask(hub, "alpha", "Status?".into(), Some(2), None, Duration::from_secs(10));
        let (answer, id) = tokio::join!(ask, async {
            replay.submitted_turn(&alpha).await;
            let id = hub.agents.prov(1).unwrap().msg_id.unwrap();
            let turn = || hub.inner.lock().sessions[&1].turn_seq;
            let before = turn();
            // Even an older sender that includes the rejected text must not deliver it.
            hub.handle_hook("alpha", "Stop", json!({"guard_blocked":true, "last_assistant_message":"Rejected"})).unwrap();
            assert_eq!(turn(), before);
            let info = hub.session(1).unwrap();
            assert_eq!(info.state, AgentState::Working);
            assert!(hub.timeline(info.channel_id, None, 10).iter().any(|e| e.kind == EventKind::Hook
                && e.data["event"] == "Stop" && e.data["summary"]["guard_blocked"] == true));
            assert!(hub.agents.msg_status(&hub.store, id).active);
            let row = hub.store.agent_message(id).unwrap().unwrap();
            assert!(row.reply.is_none() && row.final_delivery.is_none());
            hub.handle_hook("alpha", "PreToolUse", json!({"tool_name":"Bash"})).unwrap();
            if !via_notify {
                hub.handle_hook("alpha", "Stop", json!({"stop_hook_active":true,"last_assistant_message":"Accepted"})).unwrap();
            }
            hub.handle_hook("alpha", "notify", json!({"type":"agent-turn-complete","last-assistant-message":"Accepted"})).unwrap();
            id
        });
        let answer = answer.unwrap();
        assert_eq!(answer["msg_id"], id);
        assert_eq!(answer["reply"], "Accepted");
        assert_eq!(hub.session(1).unwrap().state, AgentState::Idle);
        assert_eq!(replay.final_delivery(id).await, FinalDelivery::Returned);
        assert_eq!(hub.store.agent_message(id).unwrap().unwrap().reply.as_deref(), Some("Accepted"));
        assert_eq!(hub.store.quiet_count(None, 2, Some(2), 0).unwrap(), 0);
    }
}
