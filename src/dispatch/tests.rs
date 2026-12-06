use super::*;
use crate::{
    fakes::{FakeOps, FakeTelegram},
    telegram::{self, ApiError, Backoff, Cursor},
};
use serde_json::{json, Value};

const USER: i64 = 1001;
const CHAT: i64 = 1001;
const NOW: i64 = 1_700_000_000;

fn dispatcher(extra: &str) -> Dispatcher<FakeOps> {
    let toml = format!(
        "host_label = \"lab-01\"\nallowed_user_id = {USER}\nallowed_chat_id = {CHAT}\n{extra}"
    );
    Dispatcher::new(
        Config::parse(&toml).unwrap(),
        "arise_bot".into(),
        FakeOps::default(),
    )
}

fn message(text: &str, patch: Value) -> Value {
    let mut m = json!({
        "date": NOW,
        "chat": { "id": CHAT, "type": "private" },
        "from": { "id": USER, "is_bot": false },
        "text": text,
    });
    for (k, v) in patch.as_object().unwrap() {
        m[k] = v.clone();
    }
    m
}

fn update(id: i64, message: Value) -> Update {
    Update::from_value(json!({ "update_id": id, "message": message })).unwrap()
}

/// Handles one authorized message and returns the replies it produced.
async fn say(d: &mut Dispatcher<FakeOps>, t: &FakeTelegram, text: &str) -> String {
    let before = t.sent().len();
    d.handle(t, &update(1, message(text, json!({}))), NOW).await;
    t.sent()[before..].join("\n")
}

fn code_from(prompt: &str) -> String {
    prompt
        .lines()
        .find_map(|line| line.strip_prefix("To confirm, send: `/confirm "))
        .and_then(|rest| rest.strip_suffix('`'))
        .unwrap()
        .to_owned()
}

#[test]
fn parses_aliases_arity_and_bot_suffix() {
    let p = |s| parse(s, "arise_bot");
    assert_eq!(p("/start"), Parsed::Command(Command::Help));
    assert_eq!(p("/help@Arise_Bot"), Parsed::Command(Command::Help));
    assert_eq!(
        p("/restart-service"),
        Parsed::Command(Command::RestartService)
    );
    assert_eq!(
        p("/restart_service"),
        Parsed::Command(Command::RestartService)
    );
    assert_eq!(
        p("/confirm AB12"),
        Parsed::Command(Command::Confirm("AB12".into()))
    );
    assert_eq!(p("/confirm"), Parsed::Usage("/confirm CODE"));
    assert_eq!(p("/confirm a b"), Parsed::Usage("/confirm CODE"));
    assert_eq!(p("/status now"), Parsed::Usage("/status"));
    assert_eq!(p("/status@other_bot"), Parsed::OtherBot);
    assert_eq!(p("/reboot"), Parsed::Unknown);
    assert_eq!(p("hello"), Parsed::Unknown);
    assert_eq!(p(""), Parsed::Unknown);
}

#[tokio::test]
async fn drops_unauthorized_and_non_original_messages() {
    let mut d = dispatcher("reboot_enabled = true");
    let t = FakeTelegram::default();
    for patch in [
        json!({ "from": { "id": 999, "is_bot": false } }),
        json!({ "chat": { "id": 999, "type": "private" } }),
        json!({ "chat": { "id": CHAT, "type": "group" } }),
        json!({ "from": { "id": USER, "is_bot": true } }),
        json!({ "from": null }),
        json!({ "forward_origin": { "type": "user" } }),
        json!({ "forward_date": NOW }),
        json!({ "edit_date": NOW }),
        json!({ "sender_chat": { "id": CHAT } }),
        json!({ "date": NOW - 121 }),
        json!({ "date": NOW + 31 }),
        json!({ "date": i64::MIN }),
        json!({ "date": i64::MAX }),
        json!({ "text": null }),
    ] {
        d.handle(&t, &update(1, message("/restart", patch.clone())), NOW)
            .await;
        assert!(t.sent().is_empty(), "replied to {patch}");
    }
    let edited = Update::from_value(
        json!({ "update_id": 2, "edited_message": message("/status", json!({})) }),
    );
    d.handle(&t, &edited.unwrap(), NOW).await;
    d.handle(&t, &update(3, message("/status@other_bot", json!({}))), NOW)
        .await;
    assert!(t.sent().is_empty());
    assert!(d.pending.is_none());

    for date in [NOW - 120, NOW + 30] {
        d.handle(
            &t,
            &update(4, message("/uptime", json!({ "date": date }))),
            NOW,
        )
        .await;
    }
    assert_eq!(t.sent().len(), 2);
}

#[tokio::test]
async fn help_status_uptime_and_usage() {
    let mut d = dispatcher("service_unit = \"xrdp.service\"");
    let t = FakeTelegram::default();
    let help = say(&mut d, &t, "/help").await;
    assert!(
        help.contains("/restart_service - restart `xrdp.service`")
            && help.contains("/restart - disabled")
            && help.contains("Hi! arise is watching over `lab-01`.\n(＾▽＾)")
    );
    let status = say(&mut d, &t, "/status").await;
    for want in [
        "Host: `lab-01`",
        "Daemon: arise ",
        "OS uptime: 1h 0m 0s",
        "Boot time: 2023-11-14 21:13:20 UTC",
        "Service `xrdp.service`: active (running)",
    ] {
        assert!(status.contains(want), "missing {want} in {status}");
    }
    assert_eq!(say(&mut d, &t, "/uptime").await, "OS uptime: 1h 0m 0s");
    assert_eq!(say(&mut d, &t, "/uptime now").await, "Please try: /uptime");
    assert_eq!(
        say(&mut d, &t, "hi").await,
        "Hmm, I didn’t recognize that command. Send /help and I’ll show you around."
    );

    d.ops.uptime = Err(OpError::Unavailable);
    d.ops.service_state = Err(OpError::Unavailable);
    let unavailable = say(&mut d, &t, "/status").await;
    for want in [
        "OS uptime: unavailable",
        "Boot time: unavailable",
        "Service `xrdp.service`: unavailable",
    ] {
        assert!(
            unavailable.contains(want),
            "missing {want} in {unavailable}"
        );
    }
    assert_eq!(
        say(&mut d, &t, "/uptime").await,
        "OS uptime is unavailable (cannot read /proc/uptime)."
    );
}

#[tokio::test]
async fn disabled_actions_never_execute() {
    let mut d = dispatcher("");
    let t = FakeTelegram::default();
    assert!(say(&mut d, &t, "/restart_service")
        .await
        .contains("disabled"));
    assert!(say(&mut d, &t, "/restart").await.contains("disabled"));
    assert_eq!(
        say(&mut d, &t, "/confirm ABCDEFGH").await,
        "There’s no active reboot request."
    );
    assert!(d.ops.mutations().is_empty());
}

#[tokio::test]
async fn lock_requires_fresh_authorized_text_and_uses_fixed_argv() {
    let t = FakeTelegram::default();
    let mut d = dispatcher("");
    assert!(say(&mut d, &t, "/lock").await.contains("disabled"));
    assert!(d.ops.mutations().is_empty());

    let mut d = dispatcher("lock_user = 'desktop'");
    assert!(say(&mut d, &t, "/status")
        .await
        .contains("Desktop lock: enabled"));
    for patch in [
        json!({"date": NOW - 121}),
        json!({"from": {"id": USER + 1, "is_bot": false}}),
        json!({"chat": {"id": CHAT + 1, "type": "private"}}),
    ] {
        let before = t.sent();
        d.handle(&t, &update(1, message("/lock", patch)), NOW).await;
        assert_eq!(t.sent(), before);
    }
    assert!(say(&mut d, &t, "/lock someone").await.contains("/lock"));
    assert!(say(&mut d, &t, "/lock@another_bot").await.is_empty());
    assert!(d.ops.mutations().is_empty());
    assert_eq!(
        say(&mut d, &t, "/lock@Arise_Bot").await,
        "Desktop lock requested."
    );
    d.ops.mutation_result = Err(OpError::Failed);
    assert_eq!(
        say(&mut d, &t, "/lock").await,
        "Could not request desktop lock."
    );
    let argv = [
        "/usr/bin/sudo",
        "-n",
        "--",
        "/usr/local/bin/arise",
        "--lock-session",
    ];
    assert_eq!(d.ops.mutations(), [argv, argv]);
}

#[tokio::test(start_paused = true)]
async fn app_buttons_are_single_use_until_the_latest_menus_original_deadline() {
    let t = FakeTelegram::default();
    let mut d = dispatcher(
        "app_user = 'desktop'\n\
         [[apps]]\nlabel = 'Zen'\ndesktop_id = 'zen.desktop'\n\
         [[apps]]\nlabel = 'GoLand'\ndesktop_id = 'goland.desktop'\n\
         [[apps]]\nlabel = 'Terminal'\ndesktop_id = 'terminal.desktop'\n",
    );
    assert_eq!(
        say(&mut d, &t, "/app").await,
        "Send the app you want to start"
    );
    say(&mut d, &t, "/app").await;
    let menus = t.menus.lock().unwrap().clone();
    let (old, current) = (&menus[0][0].callback_data, &menus[1][0].callback_data);
    assert_eq!(menus[1][0].text, "Zen");
    let click = |id, user, chat, kind, message_id, date, data: &str| {
        Update::from_value(json!({"update_id": id, "callback_query": {
            "id": "test-callback", "from": {"id": user, "is_bot": false}, "data": data,
            "message": {"message_id": message_id, "date": date, "chat": {"id": chat, "type": kind}},
        }}))
        .unwrap()
    };
    for u in [
        click(2, USER + 1, CHAT, "private", 2, NOW, current),
        click(3, USER, CHAT + 1, "private", 2, NOW, current),
        click(4, USER, CHAT, "group", 2, NOW, current),
    ] {
        d.handle(&t, &u, NOW).await;
    }
    assert!(t.answers.lock().unwrap().is_empty());
    for u in [
        click(5, USER, CHAT, "private", 1, NOW, current),
        click(6, USER, CHAT, "private", 2, NOW, old),
        click(7, USER, CHAT, "private", 2, NOW - 121, current),
        click(8, USER, CHAT, "private", 2, NOW, "zen.desktop"),
    ] {
        d.handle(&t, &u, NOW).await;
    }
    assert_eq!(t.answers.lock().unwrap().len(), 4);
    assert!(d.ops.mutations().is_empty());
    tokio::time::advance(MENU_TTL - Duration::from_secs(1)).await;
    let callback = |id| click(id, USER, CHAT, "private", 2, NOW, current);
    t.push(Ok(vec![callback(9), callback(9), callback(10)]));
    let updates = telegram::poll(&t, &mut Cursor::default(), &mut Backoff::default())
        .await
        .unwrap();
    for u in updates {
        d.handle(&t, &u, NOW).await;
    }
    assert_eq!(
        &t.answers.lock().unwrap()[4..],
        [
            "Requesting app launch…",
            "This app button has already been used."
        ]
    );
    let second = &menus[1][1].callback_data;
    d.handle(&t, &click(11, USER, CHAT, "private", 2, NOW, second), NOW)
        .await;
    assert_eq!(
        d.ops.mutations(),
        [
            [
                "/usr/bin/sudo",
                "-n",
                "--",
                "/usr/local/bin/arise",
                "--launch-app",
                "zen.desktop"
            ],
            [
                "/usr/bin/sudo",
                "-n",
                "--",
                "/usr/local/bin/arise",
                "--launch-app",
                "goland.desktop"
            ]
        ]
    );

    let unused = &menus[1][2].callback_data;
    tokio::time::advance(Duration::from_secs(1)).await;
    d.handle(&t, &click(12, USER, CHAT, "private", 2, NOW, unused), NOW)
        .await;
    assert_eq!(d.ops.mutations().len(), 2);
    assert_eq!(
        &t.answers.lock().unwrap()[6..],
        [
            "Requesting app launch…",
            "This app menu has expired. Send /app."
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn restart_menu_and_app_menu_are_independent() {
    let t = FakeTelegram::default();
    let mut d = dispatcher(
        "service_units = ['remote.service', 'worker@fallback.service']\n\
         app_user = 'desktop'\n[[apps]]\nlabel = 'Zen'\ndesktop_id = 'zen.desktop'",
    );
    assert!(say(&mut d, &t, "/help")
        .await
        .contains("choose a configured"));
    let status = say(&mut d, &t, "/status").await;
    assert!(status.contains("Service `remote.service`: active"));
    assert!(status.contains("Service `worker@fallback.service`: active"));
    say(&mut d, &t, "/restart-service").await;
    say(&mut d, &t, "/app").await;
    say(&mut d, &t, "/restart_service").await;
    assert!(d.ops.mutations().is_empty());
    let menus = t.menus.lock().unwrap().clone();
    assert_eq!(menus[2][1].text, "worker@fallback.service");
    assert_ne!(menus[2][1].callback_data, menus[2][1].text);
    let click = |user, chat, kind, message_id, data: &str| {
        Update::from_value(json!({"update_id": 1, "callback_query": {
            "id": "test-callback", "from": {"id": user, "is_bot": false}, "data": data,
            "message": {"message_id": message_id, "date": NOW, "chat": {"id": chat, "type": kind}},
        }}))
        .unwrap()
    };
    let service = &menus[2][1].callback_data;
    for u in [
        click(USER + 1, CHAT, "private", 3, service),
        click(USER, CHAT + 1, "private", 3, service),
        click(USER, CHAT, "group", 3, service),
    ] {
        d.handle(&t, &u, NOW).await;
    }
    assert!(t.answers.lock().unwrap().is_empty());
    for u in [
        click(USER, CHAT, "private", 1, &menus[0][1].callback_data),
        click(USER, CHAT, "private", 3, &menus[1][0].callback_data),
        click(USER, CHAT, "private", 3, "remote.service"),
    ] {
        d.handle(&t, &u, NOW).await;
    }
    assert_eq!(t.answers.lock().unwrap().len(), 3);
    assert!(d.ops.mutations().is_empty());
    d.handle(
        &t,
        &click(USER, CHAT, "private", 2, &menus[1][0].callback_data),
        NOW,
    )
    .await;
    tokio::time::advance(MENU_TTL - Duration::from_secs(1)).await;
    d.ops.mutation_result = Err(OpError::TimedOut);
    for _ in 0..2 {
        d.handle(&t, &click(USER, CHAT, "private", 3, service), NOW)
            .await;
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    d.handle(
        &t,
        &click(USER, CHAT, "private", 3, &menus[2][0].callback_data),
        NOW,
    )
    .await;
    assert_eq!(
        d.ops.mutations(),
        [
            ops::app_argv("zen.desktop"),
            ops::restart_argv(&ServiceUnit::parse("worker@fallback.service").unwrap())
        ]
    );

    let mut single = dispatcher("service_units = ['remote.service']");
    say(&mut single, &t, "/restart_service").await;
    assert_eq!(t.menus.lock().unwrap()[3].len(), 1);
    assert!(single.ops.mutations().is_empty());
}

#[tokio::test]
async fn restart_service_runs_exact_argv_once_per_request() {
    let mut d = dispatcher("service_unit = \"xrdp.service\"");
    let t = FakeTelegram::default();
    assert_eq!(
        say(&mut d, &t, "/restart-service").await,
        "Restarted `xrdp.service`."
    );
    d.ops.mutation_result = Err(OpError::TimedOut);
    assert!(say(&mut d, &t, "/restart_service")
        .await
        .contains("timed out"));
    d.ops.mutation_result = Err(OpError::Failed);
    assert_eq!(
        say(&mut d, &t, "/restart_service").await,
        "Restart of `xrdp.service` failed."
    );
    let argv = ops::restart_argv(&crate::config::ServiceUnit::parse("xrdp.service").unwrap());
    assert_eq!(
        argv,
        [
            "/usr/bin/sudo",
            "-n",
            "--",
            "/usr/bin/systemctl",
            "restart",
            "--",
            "xrdp.service"
        ]
    );
    assert_eq!(d.ops.mutations(), vec![argv.clone(), argv.clone(), argv]);
}

#[tokio::test]
async fn reboot_confirmation_matching_and_reuse() {
    let mut d = dispatcher("reboot_enabled = true");
    let t = FakeTelegram::default();
    let prompt = say(&mut d, &t, "/restart").await;
    assert!(prompt.contains("lab-01") && prompt.contains("Expires in 60 seconds"));
    let code = code_from(&prompt);
    assert_eq!(code.len(), CODE_LEN);

    let wrong = say(&mut d, &t, "/confirm WRONG000").await;
    assert!(wrong.contains("doesn’t match") && !wrong.contains(&code));
    assert!(d.ops.mutations().is_empty());

    let ok = say(&mut d, &t, &format!("/confirm {}", code.to_lowercase())).await;
    assert!(ok.contains("Requesting reboot of `lab-01`") && !ok.contains(&code));
    assert_eq!(d.ops.mutations(), vec![ops::reboot_argv()]);
    assert_eq!(
        ops::reboot_argv(),
        ["/usr/bin/sudo", "-n", "--", "/usr/bin/systemctl", "reboot"]
    );

    assert_eq!(
        say(&mut d, &t, &format!("/confirm {code}")).await,
        "There’s no active reboot request."
    );
    assert_eq!(d.ops.mutations().len(), 1);
}

#[tokio::test]
async fn replacement_and_cancel_invalidate_codes() {
    let mut d = dispatcher("reboot_enabled = true");
    let t = FakeTelegram::default();
    let first = code_from(&say(&mut d, &t, "/restart").await);
    let second = code_from(&say(&mut d, &t, "/restart").await);
    if first != second {
        assert!(say(&mut d, &t, &format!("/confirm {first}"))
            .await
            .contains("doesn’t match"));
    }
    assert_eq!(
        say(&mut d, &t, "/cancel").await,
        "Reboot request cancelled."
    );
    assert_eq!(
        say(&mut d, &t, &format!("/confirm {second}")).await,
        "There’s no active reboot request."
    );
    assert_eq!(
        say(&mut d, &t, "/cancel").await,
        "There’s no active reboot request."
    );
    assert!(d.ops.mutations().is_empty());
}

#[tokio::test(start_paused = true)]
async fn expired_request_cannot_be_confirmed() {
    let mut d = dispatcher("reboot_enabled = true\nconfirmation_ttl_secs = 15");
    let t = FakeTelegram::default();
    let code = code_from(&say(&mut d, &t, "/restart").await);
    tokio::time::advance(Duration::from_secs(15)).await;
    assert_eq!(
        say(&mut d, &t, &format!("/confirm {code}")).await,
        "There’s no active reboot request."
    );
    assert!(d.ops.mutations().is_empty());
}

#[tokio::test]
async fn prompt_send_failure_leaves_no_request() {
    let mut d = dispatcher("reboot_enabled = true");
    let t = FakeTelegram::default();
    t.set_fail_sends(true);
    say(&mut d, &t, "/restart").await;
    t.set_fail_sends(false);
    assert!(d.pending.is_none());
    assert_eq!(
        say(&mut d, &t, "/confirm ABCDEFGH").await,
        "There’s no active reboot request."
    );
}

#[tokio::test]
async fn reboot_runs_once_on_failure_timeout_or_failed_reply() {
    for (result, fail_reply, expect) in [
        (Err(OpError::Failed), false, "Reboot request failed."),
        (Err(OpError::TimedOut), false, "may have been accepted"),
        (Ok(()), true, ""),
    ] {
        let mut d = dispatcher("reboot_enabled = true");
        d.ops.mutation_result = result;
        let t = FakeTelegram::default();
        let code = code_from(&say(&mut d, &t, "/restart").await);
        t.set_fail_sends(fail_reply);
        let reply = say(&mut d, &t, &format!("/confirm {code}")).await;
        t.set_fail_sends(false);
        assert!(reply.contains(expect), "{reply}");
        assert_eq!(d.ops.mutations(), vec![ops::reboot_argv()]);
        assert_eq!(
            say(&mut d, &t, &format!("/confirm {code}")).await,
            "There’s no active reboot request."
        );
        assert_eq!(d.ops.mutations().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn full_poll_to_dispatch_flow() {
    let t = FakeTelegram::default();
    let status = |id| update(id, message("/status", json!({})));
    // Startup drain: queued requests from downtime are discarded, never executed.
    t.push(Ok(vec![
        update(1, message("/restart_service", json!({}))),
        status(2),
    ]));
    t.push(Ok(vec![]));
    // Live polling: a transient error, then a batch with a duplicate and an intruder.
    t.push(Err(ApiError::Transient("transport")));
    let intruder = update(
        5,
        message(
            "/restart_service",
            json!({ "from": { "id": 7, "is_bot": false } }),
        ),
    );
    t.push(Ok(vec![status(4), intruder, status(3), status(3)]));
    t.push(Ok(vec![]));

    let mut d = dispatcher("service_unit = \"xrdp.service\"");
    let (mut cursor, mut backoff) = (Cursor::default(), Backoff::default());
    assert_eq!(
        telegram::bot_username(&t, &mut backoff).await.unwrap(),
        "arise_bot"
    );
    assert_eq!(
        telegram::drain(&t, &mut cursor, &mut backoff)
            .await
            .unwrap(),
        2
    );
    for _ in 0..3 {
        for u in telegram::poll(&t, &mut cursor, &mut backoff).await.unwrap() {
            d.handle(&t, &u, NOW).await;
        }
    }
    assert_eq!(t.sent().len(), 2, "one reply per unique authorized update");
    assert!(d.ops.mutations().is_empty());
    let offsets: Vec<_> = t.calls().into_iter().map(|(o, _)| o).collect();
    assert_eq!(offsets, [None, Some(3), None, None, Some(6)]);
}

#[test]
fn formatting_helpers() {
    assert_eq!(fmt_utc(0), "1970-01-01 00:00:00 UTC");
    assert_eq!(fmt_utc(NOW), "2023-11-14 22:13:20 UTC");
    assert_eq!(fmt_duration(Duration::from_secs(90_061)), "1d 1h 1m");
    assert_eq!(bounded(&"x".repeat(5_000)).chars().count(), MAX_REPLY_CHARS);
    assert!(codes_equal("ABCD2345", "abcd2345") && !codes_equal("ABCD2345", "ABCD234"));
    assert!(new_code().bytes().all(|b| CODE_ALPHABET.contains(&b)));
}

#[tokio::test]
async fn slow_mutation_edits_progress_or_falls_back_to_a_new_message() {
    let mut d = dispatcher("service_unit = \"xrdp.service\"");
    let t = FakeTelegram::default();
    assert_eq!(
        say(&mut d, &t, "/restart_service").await,
        "Restarted `xrdp.service`."
    );
    assert_eq!(*t.edits.lock().unwrap(), ["Restarted `xrdp.service`."]);
    assert_eq!(d.ops.mutations().len(), 1);

    *t.fail_edits.lock().unwrap() = true;
    assert_eq!(
        say(&mut d, &t, "/restart_service").await,
        "⏳ Restarting `xrdp.service`…\n⬜⬜⬜⬜⬜⬜⬜⬜⬜⬜\nRestarted `xrdp.service`."
    );
    assert_eq!(t.edits.lock().unwrap().len(), 1);
    assert_eq!(d.ops.mutations().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn slow_mutation_animates_the_loader_until_it_finishes() {
    let mut d = dispatcher("service_unit = \"xrdp.service\"");
    d.ops.mutation_delay = Duration::from_millis(3_500);
    let t = FakeTelegram::default();
    assert_eq!(
        say(&mut d, &t, "/restart_service").await,
        "Restarted `xrdp.service`."
    );
    let edits = t.edits.lock().unwrap().clone();
    assert_eq!(edits.len(), 4, "{edits:?}");
    assert_eq!(
        edits[0],
        "⏳ Restarting `xrdp.service`…\n🟩⬜⬜⬜⬜⬜⬜⬜⬜⬜"
    );
    assert_eq!(
        edits[2],
        "⏳ Restarting `xrdp.service`…\n🟩🟩🟩⬜⬜⬜⬜⬜⬜⬜"
    );
    assert_eq!(edits[3], "Restarted `xrdp.service`.");
    assert_eq!(d.ops.mutations().len(), 1);
}

#[test]
fn loader_refills_after_the_bar_is_full() {
    assert_eq!(loader_frame("x", 10), format!("⏳ x\n{}", "🟩".repeat(10)));
    assert_eq!(loader_frame("x", 11), loader_frame("x", 0));
}
