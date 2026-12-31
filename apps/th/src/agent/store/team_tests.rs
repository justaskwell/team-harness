//! Offline checks of the persisted grants and both devices' views of one exchange.
//! Live account access is separate from the registry's route and endpoint checks.
use super::*;
use serde_json::{Value, json};

pub(super) fn hosts() -> [Value; 3] {
    [
        json!("codex"),
        json!({"gemini":{"project":uuid(),"pid":11,"helper":12,"trajectory":vec![1u8;32]}}),
        json!({"claude":{"code":21,"mcp":22,"desktop":23,"host_session":format!("local_{}",uuid()),
            "proc_start":"synthetic","processes":vec![2u8;32],"socket_dev":1,"socket_ino":2}}),
    ]
}

fn route() -> Route {
    Route {
        connection: uuid(),
        workspace: uuid(),
        server: "https://team.invalid/th/".into(),
        account: uuid(),
        device: uuid(),
        application: uuid(),
        space: "fixture".into(),
    }
}

fn registration(host: &Value, name: &str, route: &Route) -> Registry {
    let profile = |account: &str| {
        json!({
            "account_id":account,"device_id":route.device,"peer_id":uuid(),"revision":uuid(),
            "name":name,"charter":"Synthetic responsibility","project":"checkout"
        })
    };
    let data = json!({
        "format":FORMAT,"device":route.device,"retired":[],"removals":[],
        "peers":[{
            "profile":profile("local"),"doing":null,"updated":now(),
            "binding":{"host":host,"thread":uuid(),"account":"native-account",
                "cwd":"/fixture/checkout/src","project":"/fixture/checkout"},
            "teams":[{"route":route,"profile":profile(&route.account),"published":true,"verified":uuid()}]
        }]
    });
    let reg: Registry = serde_json::from_value(data.clone()).unwrap();
    assert_eq!(serde_json::to_value(&reg).unwrap(), data);
    assert!(reg.peers[0].profile.valid());
    reg
}

pub(super) fn pair(from: &Value, to: &Value, same_account: bool) -> [(Registry, Record); 2] {
    let a = route();
    let b = Route {
        connection: uuid(),
        device: uuid(),
        account: if same_account {
            a.account.clone()
        } else {
            uuid()
        },
        ..a.clone()
    };
    let sender = registration(from, "marker-source", &a);
    let recipient = registration(to, "marker-destination", &b);
    let exchange = Exchange {
        request_id: uuid(),
        sender: sender.peers[0].teams[0].profile.clone(),
        recipient: recipient.peers[0].teams[0].profile.clone(),
        kind: "ask".into(),
        text: "marker-question\nsecond line".into(),
        expires_at: now() + th_mailbox::TTL_SECS,
        version: 1,
        received: true,
        reply: None,
        reply_received: false,
        cancelled: false,
        retired: false,
    };
    assert!(exchange.valid());
    let outgoing = Record {
        format: FORMAT,
        issued: now(),
        local_id: None,
        sender: Some(sender.peers[0].binding.clone()),
        recipient: None,
        target: exchange.recipient.peer_id.clone(),
        route: Some(a),
        answer: None,
        withdrawn: false,
        question: None,
        response: None,
        prior_attempts: vec![],
        invitation: None,
        autopilot: None,
        committed_receipt: None,
        transfer_error: None,
        sending: false,
        exchange,
    };
    let incoming = Record {
        sender: None,
        recipient: Some(recipient.peers[0].binding.clone()),
        local_id: Some(Record::alias(&b, &outgoing.exchange).unwrap()),
        route: Some(b),
        ..outgoing.clone()
    };
    [(sender, outgoing), (recipient, incoming)]
}

fn admitted(reg: &Registry, r: &Record) -> bool {
    reg.authorized_for_route(r, r.route.as_ref().unwrap())
}

fn verify_notice(r: &mut Record, reply: bool) {
    let attempt = Attempt::new();
    let id = attempt.id.clone();
    *r.slot(reply) = Some(attempt);
    let text = r.body(reply);
    assert!(text.starts_with("[th] team "));
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains(r.id()) && text.contains(&id));
    assert!(!text.contains("marker-"));
    if r.local_id.is_some() {
        assert!(!text.contains(&r.exchange.request_id));
    }
    let status = if r.endpoint(reply).unwrap().project_mcp() {
        "th_peer_status"
    } else {
        "th agent status"
    };
    assert!(text.contains(status));
}

#[test]
fn every_pair_uses_its_own_device_for_question_and_return_even_with_the_same_account() {
    for from in hosts() {
        for to in hosts() {
            for same in [true, false] {
                let [(a, mut sent), (b, mut received)] = pair(&from, &to, same);
                assert_ne!(a.device, b.device);
                assert_eq!(
                    sent.exchange.sender.account_id == sent.exchange.recipient.account_id,
                    same
                );
                assert_ne!(sent.id(), received.id());
                assert!(sent.exchange.same_request(&received.exchange));
                assert!(admitted(&a, &sent) && admitted(&b, &received));
                assert!(!admitted(&a, &received) && !admitted(&b, &sent));
                assert_eq!(sent.direction(), None);
                assert_eq!(received.direction(), Some(false));
                verify_notice(&mut received, false);

                // Even genuine foreign process evidence cannot be a local endpoint.
                sent.recipient.clone_from(&received.recipient);
                received.sender.clone_from(&sent.sender);
                assert!(!admitted(&a, &sent) && !admitted(&b, &received));
                sent.recipient = None;
                received.sender = None;
                for r in [&mut sent, &mut received] {
                    r.answer = Some(Reply {
                        text: "marker-answer".into(),
                        outcome: "answered".into(),
                    });
                    r.exchange.reply.clone_from(&r.answer);
                    assert_eq!(r.direction(), None);
                    r.exchange.reply_received = true;
                    assert!(r.exchange.valid());
                }
                assert!(admitted(&a, &sent) && admitted(&b, &received));
                assert_eq!(received.direction(), None);
                assert_eq!(sent.direction(), Some(true));
                assert_eq!(sent.endpoint(true), Some(&a.peers[0].binding));
                verify_notice(&mut sent, true);
            }
        }
    }
}

#[test]
fn another_team_or_a_fresh_enrollment_cannot_inherit_an_old_address() {
    for host in hosts() {
        let [_, (mut reg, first)] = pair(&host, &host, true);
        let original = first.route.as_ref().unwrap();
        let other = Route {
            connection: uuid(),
            workspace: uuid(),
            ..original.clone()
        };
        let mut second = first.clone();
        second.route = Some(other.clone());
        second.exchange.sender.peer_id = uuid();
        second.exchange.recipient.peer_id = uuid();
        second.exchange.recipient.revision = uuid();
        second.local_id = Some(Record::alias(&other, &second.exchange).unwrap());
        second.target.clone_from(&second.exchange.recipient.peer_id);
        reg.peers[0].teams.push(Grant {
            profile: second.exchange.recipient.clone(),
            route: other.clone(),
            published: true,
            verified: Some(uuid()),
        });
        assert_eq!(first.exchange.request_id, second.exchange.request_id);
        assert_ne!(first.id(), second.id());
        assert!(admitted(&reg, &first) && admitted(&reg, &second));
        assert!(!reg.authorized_for_route(&first, &other));

        // Mutating the saved route alone cannot borrow a grant, even on the same account.
        let mut mixed = first.clone();
        mixed.route = Some(other);
        assert!(!admitted(&reg, &mixed));
        let removed = reg.peers[0].teams.remove(0);
        reg.removals.push(removed.clone());
        assert!(!admitted(&reg, &first));
        assert!(admitted(&reg, &second));
        let mut replacement = removed;
        replacement.profile.revision = uuid();
        replacement.verified = Some(uuid());
        reg.peers[0].teams.push(replacement);
        assert!(!admitted(&reg, &first));
        let mut fresh = first.clone();
        fresh.exchange.request_id = uuid();
        fresh
            .exchange
            .recipient
            .clone_from(&reg.peers[0].teams[1].profile);
        fresh.local_id = Some(Record::alias(original, &fresh.exchange).unwrap());
        assert!(admitted(&reg, &fresh));
    }
}

#[test]
fn copied_or_unverified_grants_cannot_authorize_delivery() {
    for host in hosts() {
        let [_, (reg, r)] = pair(&host, &host, false);
        for (published, proof) in [
            (false, None),
            (false, Some(uuid())),
            (true, None),
            (true, Some("invalid".into())),
        ] {
            let mut stale = reg.clone();
            stale.peers[0].teams[0].published = published;
            stale.peers[0].teams[0].verified = proof;
            assert!(!admitted(&stale, &r));
        }
        let mut anonymous = r.clone();
        anonymous.recipient = None;
        assert!(!admitted(&reg, &anonymous));
        let mut downgraded = r.clone();
        downgraded.route = None;
        assert!(!reg.authorized(&downgraded));
        let mut copied = reg.clone();
        copied.device = uuid();
        assert!(!admitted(&copied, &r));

        // A profile and a matching copied grant still need the route's exact account and device.
        let mut forged = r.clone();
        forged.exchange.recipient.account_id = uuid();
        let mut forged_reg = reg.clone();
        forged_reg.peers[0].teams[0]
            .profile
            .clone_from(&forged.exchange.recipient);
        assert!(!admitted(&forged_reg, &forged));
        forged.exchange.recipient.clone_from(&r.exchange.recipient);
        forged.exchange.recipient.device_id = uuid();
        forged_reg.peers[0].teams[0]
            .profile
            .clone_from(&forged.exchange.recipient);
        assert!(
            forged_reg
                .team_peer(r.route.as_ref().unwrap(), &forged.exchange.recipient)
                .is_none()
        );
        assert!(!admitted(&forged_reg, &forged));
    }
}

#[test]
fn rebinding_never_redirects_a_saved_request_or_reply() {
    for host in hosts() {
        for (reg, r) in pair(&host, &host, true) {
            let old = &reg.peers[0].binding;
            let mut rebound = reg.clone();
            // Preserve the names, team revision and account while changing only native proof.
            let new = &mut rebound.peers[0].binding;
            let mut native = serde_json::to_value(&new.host).unwrap();
            if native == "codex" {
                new.thread = uuid();
            } else if native.get("gemini").is_some() {
                native["gemini"]["pid"] = json!(31);
            } else {
                native["claude"]["socket_ino"] = json!(32);
            }
            new.host = serde_json::from_value(native).unwrap();
            assert_ne!(old, new);
            assert!(rebound.caller(old).is_err());
            assert!(!admitted(&rebound, &r));
            assert_eq!(r.endpoint(r.sender.is_some()), Some(old));
            for key in ["account", "project", "cwd"] {
                let mut changed = reg.clone();
                let mut b = serde_json::to_value(old).unwrap();
                b[key] = json!("/different");
                changed.peers[0].binding = serde_json::from_value(b).unwrap();
                assert!(!admitted(&changed, &r));
            }
        }
    }
}

#[test]
fn withdrawal_retirement_and_expiry_block_both_legs_before_session_access() {
    for host in hosts() {
        for (reg, mut r) in pair(&host, &host, false) {
            if r.sender.is_some() {
                r.answer = Some(Reply {
                    text: "answer".into(),
                    outcome: "answered".into(),
                });
                r.exchange.reply.clone_from(&r.answer);
                r.exchange.reply_received = true;
            }
            assert_eq!(r.direction(), Some(r.sender.is_some()));
            let blocked = |record: &Record| {
                assert!(record.inactive());
                assert_eq!(record.direction(), None);
                assert_eq!(record.work_direction(), None);
                assert!(!reg.authorized(record));
            };
            for code in ["MAILBOX_RETIRED", "MAILBOX_EXPIRED"] {
                let mut transfer = r.clone();
                transfer.transfer_error = Some(code.into());
                blocked(&transfer);
                for side in [false, true] {
                    let mut denied = r.clone();
                    let mut attempt = Attempt::new();
                    attempt.error = Some(code.into());
                    *denied.slot(side) = Some(attempt);
                    blocked(&denied);
                }
            }
            let mut cancelled = r.clone();
            cancelled.exchange.cancelled = true;
            blocked(&cancelled);
            let mut retired = r.clone();
            retired.exchange.retired = true;
            blocked(&retired);
            let mut expired = r.clone();
            expired.exchange.expires_at = now();
            blocked(&expired);
            r.withdrawn = true;
            blocked(&r);
        }
    }
}

#[test]
fn current_input_checks_the_actual_observer_lease_before_comparing_snapshots() {
    // Use one private HOME so no other test or application can touch the lease.
    if std::env::var_os("TH_TEST_OBSERVER_LEASE").is_none() {
        let root = tempfile::tempdir().unwrap();
        let name = std::thread::current().name().unwrap().to_owned();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .env("HOME", root.path())
            .env("TH_TEST_OBSERVER_LEASE", "yes")
            .args(["--exact", &name])
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    let [_, (_, mut r)] = pair(&hosts()[0], &hosts()[1], false);
    let b = r.recipient.as_ref().unwrap().clone();
    let mut a = Attempt::new();
    a.stage = "running".into();
    a.submitted = true;
    r.question = Some(a.clone());
    let mut observing = r.clone();
    a.owner = Some(41);
    a.process_group = Some(41);
    let lease = a.lease().unwrap();
    observing.question = Some(a);
    let same = |old, new| super::super::same_input_record(old, new, false, &b, None);
    assert!(same(&r, &observing));
    lease.unlock().unwrap();
    assert!(!same(&r, &observing));
    assert!(same(&observing, &r));
    assert_eq!(observing.shutdown(), Some(false));
    assert_eq!(r.shutdown(), None);
}

#[test]
fn local_storage_routes_six_directed_pairs_back_to_the_initiating_identity() {
    let mut directions = 0;
    for from in hosts() {
        for to in hosts() {
            let [(mut reg, mut r), (mut dest, _)] = pair(&from, &to, false);
            let source = reg.peers[0].binding.clone();
            let mut target = dest.peers.remove(0);
            if source.same_host(&target.binding) {
                continue;
            }
            directions += 1;
            reg.peers[0].teams.clear();
            target.teams.clear();
            target.profile.device_id.clone_from(&reg.device);
            r.exchange = r.exchange.original();
            r.exchange.sender = reg.peers[0].profile.clone();
            r.exchange.recipient = target.profile.clone();
            r.recipient = Some(target.binding.clone());
            r.target.clone_from(&target.profile.peer_id);
            r.route = None;
            reg.peers.push(target.clone());
            reg.validate().unwrap();
            let round_trip = |record: &Record| {
                let bytes = serde_json::to_vec(record).unwrap();
                let saved: Record = serde_json::from_slice(&bytes).unwrap();
                saved.validate(record.id()).unwrap();
                assert!(saved == *record && reg.authorized(&saved));
                saved
            };
            r = round_trip(&r);
            assert_eq!(r.work_direction(), Some(false));
            assert_eq!(r.endpoint(false), Some(&target.binding));
            for reply in [false, true] {
                *r.slot(reply) = Some(Attempt::new());
                let notice = r.body(reply);
                assert!(notice.contains(r.id()) && notice.contains(&r.attempt(reply).unwrap().id));
                assert!(!notice.contains("marker-"));
                let expected = if reply { &source } else { &target.binding };
                assert_eq!(notice.contains("th_peer_status"), expected.project_mcp());
                if !reply {
                    r.answer = Some(Reply {
                        text: "marker-answer".into(),
                        outcome: "answered".into(),
                    });
                    r = round_trip(&r);
                    assert_eq!(r.work_direction(), Some(true));
                    assert_eq!(r.endpoint(true), Some(&source));
                }
            }
            reg.peers.pop();
            assert!(!reg.authorized(&r));
        }
    }
    assert_eq!(directions, 6);
}
