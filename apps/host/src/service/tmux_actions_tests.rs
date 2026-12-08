use super::*;

fn session(id: &str, name: &str, order: u32) -> tmux_control::Session {
    tmux_control::Session {
        id: id.into(),
        name: name.into(),
        window_count: 2,
        attached_clients: 0,
        order,
        pinned: false,
    }
}

fn window(id: &str, index: u32, active: bool) -> tmux_control::Window {
    tmux_control::Window {
        id: id.into(),
        session_id: "$1".into(),
        index,
        name: id.into(),
        active,
        layout: format!("layout-{id}"),
        zoomed: false,
        pinned: false,
    }
}

fn pane(id: &str, window_id: &str, active: bool) -> tmux_control::Pane {
    tmux_control::Pane {
        id: id.into(),
        session_id: "$1".into(),
        window_id: window_id.into(),
        index: 0,
        active,
        width: 80,
        height: 24,
        left: 0,
        top: 0,
        current_path: String::new(),
        current_command: "bash".into(),
        pane_pid: 0,
        start_command: String::new(),
        title: String::new(),
        chat_adapter_id: String::new(),
    }
}

fn topology() -> tmux_control::TmuxSnapshot {
    tmux_control::TmuxSnapshot {
        sessions: vec![session("$1", "one", 0), session("$2", "two", 1)],
        windows: vec![window("@1", 0, true), window("@2", 1, false)],
        panes: vec![pane("%1", "@1", true), pane("%2", "@2", true)],
    }
}

/// A pin writes a private sidecar rather than touching tmux, so the target
/// check and the read-back *are* the action: nothing else would notice a pin
/// written for a window in somebody else's workspace.
#[test]
fn a_pin_names_a_live_session_and_only_its_own_window() {
    let snapshot = topology();
    let pin = |session_id: &str, window_id: &str| v1::TmuxAction {
        kind: v1::TmuxActionKind::SetPinned.into(),
        session_id: session_id.into(),
        window_id: window_id.into(),
        pinned: true,
        ..Default::default()
    };
    let validate = |action: &v1::TmuxAction| {
        validate_targets(v1::TmuxActionKind::SetPinned, action, &snapshot)
    };
    // A workspace pin names no window; a tab pin names one of that workspace's.
    validate(&pin("$1", "")).unwrap();
    validate(&pin("$1", "@2")).unwrap();
    assert!(
        validate(&pin("$9", ""))
            .unwrap_err()
            .to_string()
            .contains("session no longer exists")
    );
    assert!(
        validate(&pin("$2", "@1"))
            .unwrap_err()
            .to_string()
            .contains("not linked")
    );
    assert!(validate(&pin("$1", "%1")).is_err());

    // The postcondition reads the flag back off the re-discovered snapshot,
    // which is the same overlay the app will draw from.
    let result = v1::TmuxActionResult::default();
    let postcondition = |action: &v1::TmuxAction, after: &tmux_control::TmuxSnapshot| {
        action_postcondition(
            v1::TmuxActionKind::SetPinned,
            action,
            &result,
            &snapshot,
            after,
        )
    };
    let mut after = snapshot.clone();
    after.sessions[0].pinned = true;
    after.windows[1].pinned = true;
    assert!(postcondition(&pin("$1", ""), &after));
    assert!(postcondition(&pin("$1", "@2"), &after));
    assert!(!postcondition(&pin("$1", ""), &snapshot));
    assert!(!postcondition(&pin("$1", "@2"), &snapshot));
}

/// The refusal loop this exempts selections from: on a slow link every switch
/// resizes the visible session, the resize bumps the generation, and the
/// snapshot carrying it is still on the wire when the next switch is sent - so
/// the switch that would have fixed the screen was refused for being "stale".
/// Selections are idempotent and validated by target id, so an older generation
/// tells nothing about them. Everything that acts on the topology the caller
/// reasoned about keeps its guard.
#[test]
fn a_stale_generation_refuses_every_action_but_a_selection() {
    let stale = |kind: v1::TmuxActionKind| {
        staleness_refusal(
            kind,
            &v1::TmuxAction {
                kind: kind.into(),
                expected_generation: 4,
                ..Default::default()
            },
            9,
            "tmux:live",
        )
    };
    for kind in [
        v1::TmuxActionKind::SelectSession,
        v1::TmuxActionKind::SelectWindow,
        v1::TmuxActionKind::FocusPane,
        v1::TmuxActionKind::FocusPaneInPlace,
    ] {
        assert_eq!(stale(kind), None, "{kind:?}");
        assert!(selection_only(kind), "{kind:?}");
    }
    for kind in [
        v1::TmuxActionKind::CloseSession,
        v1::TmuxActionKind::CloseWindow,
        v1::TmuxActionKind::ClosePane,
        v1::TmuxActionKind::CreateSession,
        v1::TmuxActionKind::CreateWindow,
        v1::TmuxActionKind::RenameWindow,
        v1::TmuxActionKind::ReorderWindow,
        v1::TmuxActionKind::ReorderSession,
        v1::TmuxActionKind::SplitPaneRight,
        v1::TmuxActionKind::SplitPaneDown,
        v1::TmuxActionKind::ResizePaneLeft,
        v1::TmuxActionKind::ZoomPane,
        v1::TmuxActionKind::SetPinned,
        v1::TmuxActionKind::MoveWindow,
        v1::TmuxActionKind::JoinPane,
        v1::TmuxActionKind::BreakPane,
    ] {
        assert_eq!(
            stale(kind),
            Some("stale topology: generation changed"),
            "{kind:?}"
        );
        assert!(!selection_only(kind), "{kind:?}");
    }
}

/// A different tmux server is real staleness for everything: nothing the caller
/// named exists on it, and a selection is no exception. A missing target still
/// fails through `validate_targets`, which the exemption above leaves in place.
#[test]
fn a_selection_still_refuses_another_server_and_a_target_that_is_gone() {
    let select_window = |identity: &str| v1::TmuxAction {
        kind: v1::TmuxActionKind::SelectWindow.into(),
        window_id: "@9".into(),
        expected_server_identity: identity.into(),
        expected_generation: 4,
        ..Default::default()
    };
    assert_eq!(
        staleness_refusal(
            v1::TmuxActionKind::SelectWindow,
            &select_window("tmux:other"),
            9,
            "tmux:live",
        ),
        Some("stale topology: tmux server identity changed")
    );
    assert_eq!(
        staleness_refusal(
            v1::TmuxActionKind::SelectWindow,
            &select_window("tmux:live"),
            9,
            "tmux:live",
        ),
        None
    );
    let missing = validate_targets(
        v1::TmuxActionKind::SelectWindow,
        &select_window("tmux:live"),
        &topology(),
    )
    .unwrap_err();
    assert_eq!(missing.to_string(), "window no longer exists");
}

#[test]
fn creating_the_first_session_is_the_only_action_allowed_with_no_tmux_server() {
    assert!(bootstraps_server(
        v1::TmuxActionKind::CreateSession,
        "tmux:none"
    ));
    // With a server already running this is an ordinary create, not a
    // bootstrap, and must still go through consistent discovery.
    assert!(!bootstraps_server(
        v1::TmuxActionKind::CreateSession,
        "tmux:12345"
    ));
    for kind in [
        v1::TmuxActionKind::CreateWindow,
        v1::TmuxActionKind::SplitPaneRight,
        v1::TmuxActionKind::RenameSession,
        v1::TmuxActionKind::SelectSession,
        v1::TmuxActionKind::CloseSession,
    ] {
        assert!(!bootstraps_server(kind, "tmux:none"), "{kind:?}");
    }
}

#[test]
fn every_painted_workflow_resolves_one_authoritative_pane() {
    let snapshot = topology();
    let cases = [
        (
            v1::TmuxActionKind::CreateSession,
            v1::TmuxAction::default(),
            v1::TmuxActionResult {
                session_id: "$1".into(),
                ..Default::default()
            },
            "%1",
        ),
        (
            v1::TmuxActionKind::CreateWindow,
            v1::TmuxAction::default(),
            v1::TmuxActionResult {
                window_id: "@2".into(),
                ..Default::default()
            },
            "%2",
        ),
        (
            v1::TmuxActionKind::SelectWindow,
            v1::TmuxAction {
                window_id: "@1".into(),
                ..Default::default()
            },
            v1::TmuxActionResult::default(),
            "%1",
        ),
        (
            v1::TmuxActionKind::SplitPaneRight,
            v1::TmuxAction::default(),
            v1::TmuxActionResult {
                pane_id: "%2".into(),
                ..Default::default()
            },
            "%2",
        ),
    ];
    for (kind, action, result, expected) in cases {
        assert_eq!(
            interaction_pane_id(kind, &action, &result, &snapshot).as_deref(),
            Some(expected),
            "{kind:?}"
        );
    }
}

#[test]
fn action_discovery_probes_identity_only_for_failed_create_session_discovery() {
    let discovered = (topology(), "tmux:live".to_owned());
    let resolved = normalize_pre_action_discovery(
        v1::TmuxActionKind::CreateWindow,
        Ok(discovered.clone()),
        || panic!("successful discovery must not fork an identity probe"),
    )
    .unwrap();
    assert_eq!(resolved, discovered);

    let resolved = normalize_pre_action_discovery(
        v1::TmuxActionKind::CreateSession,
        Err(anyhow::anyhow!("server unavailable")),
        || "tmux:none".into(),
    )
    .unwrap();
    assert_eq!(
        resolved,
        (tmux_control::TmuxSnapshot::default(), "tmux:none".into())
    );

    let rejected = normalize_pre_action_discovery(
        v1::TmuxActionKind::CreateWindow,
        Err(anyhow::anyhow!("server unavailable")),
        || panic!("a non-bootstrap action must not fork an identity probe"),
    );
    assert!(rejected.is_err());
}

#[test]
fn action_epoch_barrier_precedes_the_single_post_discovery() {
    let order = std::cell::RefCell::new(Vec::new());
    let expected = topology();
    order.borrow_mut().push("action-epoch-barrier");
    let epoch = Some(7);
    let (snapshot, identity) = finalize_action(
        v1::TmuxActionKind::CreateWindow,
        || {
            order.borrow_mut().push("post-discovery");
            Ok((expected.clone(), "tmux:live".into()))
        },
        || panic!("successful post-discovery must not fork an identity probe"),
    )
    .unwrap();
    assert_eq!(*order.borrow(), ["action-epoch-barrier", "post-discovery"]);
    assert_eq!(snapshot, expected);
    assert_eq!(identity, "tmux:live");
    assert_eq!(epoch, Some(7));
}

#[test]
fn failed_epoch_capture_still_runs_authoritative_post_discovery() {
    let discovered = std::cell::Cell::new(false);
    let expected = topology();
    let epoch: Option<u64> = None;
    let (snapshot, identity) = finalize_action(
        v1::TmuxActionKind::CreateWindow,
        || {
            discovered.set(true);
            Ok((expected.clone(), "tmux:live".into()))
        },
        || panic!("successful post-discovery must not fork an identity probe"),
    )
    .unwrap();
    assert!(discovered.get());
    assert_eq!(snapshot, expected);
    assert_eq!(identity, "tmux:live");
    assert_eq!(epoch, None);
}

#[test]
fn post_command_discovery_failures_are_outcome_unknown() {
    let discovery_error = finalize_action(
        v1::TmuxActionKind::CreateWindow,
        || Err(anyhow::anyhow!("tmux unavailable")),
        || "tmux:still-running".into(),
    )
    .unwrap_err();
    assert!(discovery_error.to_string().starts_with("outcome unknown"));
}

#[test]
fn only_bootstrap_and_last_close_may_change_the_server_identity() {
    // The bootstrap goes from no server to a real one.
    assert!(identity_transition_allowed(
        v1::TmuxActionKind::CreateSession,
        true,
        "tmux:none",
        "tmux:12345"
    ));
    // A bootstrap that left no server behind failed, however tmux exited.
    assert!(!identity_transition_allowed(
        v1::TmuxActionKind::CreateSession,
        true,
        "tmux:none",
        "tmux:none"
    ));
    // Closing the last object legitimately ends the server.
    assert!(identity_transition_allowed(
        v1::TmuxActionKind::CloseSession,
        false,
        "tmux:12345",
        "tmux:none"
    ));
    // Any other identity change means the outcome is unknown.
    assert!(!identity_transition_allowed(
        v1::TmuxActionKind::RenameSession,
        false,
        "tmux:12345",
        "tmux:67890"
    ));
    assert!(!identity_transition_allowed(
        v1::TmuxActionKind::CreateSession,
        false,
        "tmux:12345",
        "tmux:67890"
    ));
    // An unchanged identity is always fine.
    assert!(identity_transition_allowed(
        v1::TmuxActionKind::RenameWindow,
        false,
        "tmux:12345",
        "tmux:12345"
    ));
}

#[test]
fn destructive_actions_require_explicit_confirmation() {
    assert!(require_confirmation(v1::TmuxActionKind::ClosePane, false).is_err());
    assert!(require_confirmation(v1::TmuxActionKind::ClosePane, true).is_ok());
    assert!(require_confirmation(v1::TmuxActionKind::RenameWindow, true).is_ok());
}

#[test]
fn closing_the_last_tmux_object_commits_authoritative_empty_topology() {
    for kind in [
        v1::TmuxActionKind::CloseSession,
        v1::TmuxActionKind::CloseWindow,
        v1::TmuxActionKind::ClosePane,
    ] {
        let (snapshot, identity) =
            normalize_post_action(kind, Err(anyhow::anyhow!("no server")), || {
                "tmux:none".into()
            })
            .unwrap();
        assert_eq!(snapshot, tmux_control::TmuxSnapshot::default());
        assert_eq!(identity, "tmux:none");
    }
    assert!(
        normalize_post_action(
            v1::TmuxActionKind::RenameSession,
            Err(anyhow::anyhow!("no server")),
            || "tmux:none".into(),
        )
        .is_err()
    );
    assert!(
        normalize_post_action(
            v1::TmuxActionKind::CloseSession,
            Err(anyhow::anyhow!("discovery failed")),
            || "tmux:still-running".into(),
        )
        .is_err()
    );
}

#[test]
fn sparse_window_indices_use_relative_identity_not_numeric_gaps() {
    // Presentation indices [1, 3, 5] correspond to positions [0, 1, 2].
    assert_eq!(
        relative_reorder_position(2, 1, 3, v1::WindowRelativePosition::Before).unwrap(),
        1
    );
    assert_eq!(
        relative_reorder_position(0, 1, 3, v1::WindowRelativePosition::After).unwrap(),
        1
    );
    assert!(relative_reorder_position(0, 1, 3, v1::WindowRelativePosition::Unspecified).is_err());
}

#[test]
fn external_interleave_fails_reorder_postcondition() {
    let committed = tmux_control::TmuxSnapshot {
        windows: vec![
            window("@1", 1, false),
            window("@2", 3, false),
            window("@3", 5, false),
        ],
        ..Default::default()
    };
    assert!(window_reorder_postcondition(
        &committed,
        "$1",
        "@2",
        "@3",
        v1::WindowRelativePosition::Before,
    ));
    let interleaved = tmux_control::TmuxSnapshot {
        windows: vec![
            window("@1", 1, false),
            window("@2", 3, false),
            window("@4", 4, false),
            window("@3", 5, false),
        ],
        ..Default::default()
    };
    assert!(!window_reorder_postcondition(
        &interleaved,
        "$1",
        "@2",
        "@3",
        v1::WindowRelativePosition::Before,
    ));
    let command = window_reorder_command("@2", &["@3", "@4"], Some("$1:@1")).unwrap();
    let arguments: Vec<_> = command
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        arguments.iter().filter(|argument| *argument == ";").count(),
        2
    );
    // The swaps move which window is current; the tab on screen is
    // selected again at the end.
    assert_eq!(
        arguments[arguments.len() - 3..],
        ["select-window", "-t", "$1:@1"]
    );
    assert_eq!(
        arguments
            .iter()
            .filter(|argument| *argument == "swap-window")
            .count(),
        2,
        "all swaps must be submitted as one tmux command list"
    );
}

#[test]
fn every_action_has_an_identity_relative_authoritative_postcondition() {
    let before = topology();
    let check = |kind, action: v1::TmuxAction, result, after| {
        assert!(action_postcondition(
            kind, &action, &result, &before, &after
        ));
    };

    let mut after = before.clone();
    after.sessions.push(session("$3", "new", 2));
    check(
        v1::TmuxActionKind::CreateSession,
        v1::TmuxAction {
            name: "new".into(),
            ..Default::default()
        },
        v1::TmuxActionResult {
            session_id: "$3".into(),
            ..Default::default()
        },
        after,
    );
    // A create that asked to be born pinned is judged on the read-back flag,
    // through the same overlay the app draws from.
    let pinned_create = v1::TmuxAction {
        name: "new".into(),
        pinned: true,
        ..Default::default()
    };
    let pinned_result = v1::TmuxActionResult {
        session_id: "$3".into(),
        ..Default::default()
    };
    let mut after = before.clone();
    let mut created = session("$3", "new", 2);
    created.pinned = true;
    after.sessions.push(created);
    check(
        v1::TmuxActionKind::CreateSession,
        pinned_create.clone(),
        pinned_result.clone(),
        after,
    );
    let mut after = before.clone();
    after.sessions.push(session("$3", "new", 2));
    assert!(
        !action_postcondition(
            v1::TmuxActionKind::CreateSession,
            &pinned_create,
            &pinned_result,
            &before,
            &after,
        ),
        "a session read back unpinned must fail a pinned create"
    );
    let mut after = before.clone();
    after.sessions[0].name = "renamed".into();
    check(
        v1::TmuxActionKind::RenameSession,
        v1::TmuxAction {
            session_id: "$1".into(),
            name: "renamed".into(),
            ..Default::default()
        },
        Default::default(),
        after,
    );
    let mut after = before.clone();
    after.sessions[0].order = 1;
    after.sessions[1].order = 0;
    check(
        v1::TmuxActionKind::ReorderSession,
        v1::TmuxAction {
            session_id: "$2".into(),
            index: 0,
            ..Default::default()
        },
        Default::default(),
        after,
    );
    check(
        v1::TmuxActionKind::SelectSession,
        v1::TmuxAction {
            session_id: "$1".into(),
            ..Default::default()
        },
        Default::default(),
        before.clone(),
    );
    let mut after = before.clone();
    after.sessions.retain(|item| item.id != "$2");
    check(
        v1::TmuxActionKind::CloseSession,
        v1::TmuxAction {
            session_id: "$2".into(),
            ..Default::default()
        },
        Default::default(),
        after,
    );

    let mut after = before.clone();
    after.windows[0].active = false;
    let mut created = window("@3", 2, true);
    created.name = "new".into();
    after.windows.push(created);
    check(
        v1::TmuxActionKind::CreateWindow,
        v1::TmuxAction {
            session_id: "$1".into(),
            name: "new".into(),
            ..Default::default()
        },
        v1::TmuxActionResult {
            window_id: "@3".into(),
            ..Default::default()
        },
        after,
    );
    let mut after = before.clone();
    after.windows[0].name = "renamed".into();
    check(
        v1::TmuxActionKind::RenameWindow,
        v1::TmuxAction {
            window_id: "@1".into(),
            name: "renamed".into(),
            ..Default::default()
        },
        Default::default(),
        after,
    );
    let mut after = before.clone();
    after.windows[0].index = 1;
    after.windows[1].index = 0;
    check(
        v1::TmuxActionKind::ReorderWindow,
        v1::TmuxAction {
            session_id: "$1".into(),
            window_id: "@1".into(),
            target_window_id: "@2".into(),
            relative_position: v1::WindowRelativePosition::After.into(),
            ..Default::default()
        },
        Default::default(),
        after,
    );
    let mut after = before.clone();
    after.windows[0].active = false;
    after.windows[1].active = true;
    check(
        v1::TmuxActionKind::SelectWindow,
        v1::TmuxAction {
            window_id: "@2".into(),
            ..Default::default()
        },
        Default::default(),
        after,
    );
    let mut after = before.clone();
    after.windows.retain(|item| item.id != "@2");
    check(
        v1::TmuxActionKind::CloseWindow,
        v1::TmuxAction {
            window_id: "@2".into(),
            ..Default::default()
        },
        Default::default(),
        after,
    );

    for (kind, left, top) in [
        (v1::TmuxActionKind::SplitPaneRight, 40, 0),
        (v1::TmuxActionKind::SplitPaneDown, 0, 12),
    ] {
        let mut after = before.clone();
        after.panes[0].active = false;
        let mut created = pane("%3", "@1", true);
        created.left = left;
        created.top = top;
        after.panes.push(created);
        check(
            kind,
            v1::TmuxAction {
                pane_id: "%1".into(),
                ..Default::default()
            },
            v1::TmuxActionResult {
                pane_id: "%3".into(),
                ..Default::default()
            },
            after,
        );
    }
    // A focus is judged on its window being the one its workspace shows too.
    let focus = v1::TmuxAction {
        pane_id: "%2".into(),
        ..Default::default()
    };
    let focused = v1::TmuxActionResult {
        session_id: "$1".into(),
        window_id: "@2".into(),
        pane_id: "%2".into(),
        ..Default::default()
    };
    assert!(
        !action_postcondition(
            v1::TmuxActionKind::FocusPane,
            &focus,
            &focused,
            &before,
            &before
        ),
        "the pane is active in its window, but the workspace still shows @1"
    );
    let mut after = before.clone();
    after.windows[0].active = false;
    after.windows[1].active = true;
    assert!(action_postcondition(
        v1::TmuxActionKind::FocusPaneInPlace,
        &focus,
        &focused,
        &before,
        &before
    ));
    let mut moved = after.clone();
    moved.panes[1].window_id = "@1".into();
    assert!(!action_postcondition(
        v1::TmuxActionKind::FocusPane,
        &focus,
        &focused,
        &before,
        &moved
    ));
    check(v1::TmuxActionKind::FocusPane, focus, focused, after);
    for kind in [
        v1::TmuxActionKind::ResizePaneLeft,
        v1::TmuxActionKind::ResizePaneRight,
        v1::TmuxActionKind::ResizePaneUp,
        v1::TmuxActionKind::ResizePaneDown,
    ] {
        let mut after = before.clone();
        after.panes[0].width = 79;
        check(
            kind,
            v1::TmuxAction {
                pane_id: "%1".into(),
                ..Default::default()
            },
            Default::default(),
            after,
        );
    }
    let mut after = before.clone();
    after.windows[0].zoomed = true;
    check(
        v1::TmuxActionKind::ZoomPane,
        v1::TmuxAction {
            pane_id: "%1".into(),
            zoomed: true,
            ..Default::default()
        },
        Default::default(),
        after,
    );
    let mut after = before.clone();
    after.panes.retain(|item| item.id != "%1");
    check(
        v1::TmuxActionKind::ClosePane,
        v1::TmuxAction {
            pane_id: "%1".into(),
            ..Default::default()
        },
        Default::default(),
        after,
    );
}

/// `$1` holds `@1` (`%1`, `%3` side by side) and `@2` (`%2`); `$2` holds `@3`
/// (`%4`) and nothing else, so it is the workspace a move must not empty.
fn move_topology() -> tmux_control::TmuxSnapshot {
    let mut snapshot = topology();
    let mut beside = pane("%3", "@1", false);
    beside.left = 41;
    snapshot.panes.push(beside);
    let mut lone_window = window("@3", 0, true);
    lone_window.session_id = "$2".into();
    snapshot.windows.push(lone_window);
    let mut lone_pane = pane("%4", "@3", true);
    lone_pane.session_id = "$2".into();
    snapshot.panes.push(lone_pane);
    snapshot
}

fn move_action(kind: v1::TmuxActionKind) -> v1::TmuxAction {
    v1::TmuxAction {
        kind: kind.into(),
        ..Default::default()
    }
}

#[test]
fn moves_refuse_to_land_in_place_or_empty_the_workspace_they_leave() {
    let snapshot = move_topology();
    let refusal = |kind, action: v1::TmuxAction| {
        validate_targets(kind, &action, &snapshot)
            .unwrap_err()
            .to_string()
    };

    let move_window = |session: &str, window: &str, target: &str| v1::TmuxAction {
        session_id: session.into(),
        window_id: window.into(),
        target_session_id: target.into(),
        ..move_action(v1::TmuxActionKind::MoveWindow)
    };
    validate_targets(
        v1::TmuxActionKind::MoveWindow,
        &move_window("$1", "@2", "$2"),
        &snapshot,
    )
    .unwrap();
    assert!(
        refusal(
            v1::TmuxActionKind::MoveWindow,
            move_window("$1", "@2", "$1")
        )
        .contains("different session")
    );
    assert!(
        refusal(
            v1::TmuxActionKind::MoveWindow,
            move_window("$2", "@3", "$1")
        )
        .contains("would close the workspace")
    );
    assert!(
        refusal(
            v1::TmuxActionKind::MoveWindow,
            move_window("$1", "@3", "$2")
        )
        .contains("not linked")
    );
    assert!(
        refusal(
            v1::TmuxActionKind::MoveWindow,
            move_window("$1", "@2", "$9")
        )
        .contains("target session no longer exists")
    );

    let join = |source: &str, target: &str, edge: v1::PaneEdge| v1::TmuxAction {
        pane_id: source.into(),
        target_pane_id: target.into(),
        pane_edge: edge.into(),
        ..move_action(v1::TmuxActionKind::JoinPane)
    };
    validate_targets(
        v1::TmuxActionKind::JoinPane,
        &join("%2", "%4", v1::PaneEdge::Left),
        &snapshot,
    )
    .unwrap();
    // Inside one window a join rearranges it; only joining a pane to itself
    // is refused.
    validate_targets(
        v1::TmuxActionKind::JoinPane,
        &join("%3", "%1", v1::PaneEdge::Left),
        &snapshot,
    )
    .unwrap();
    assert!(
        refusal(
            v1::TmuxActionKind::JoinPane,
            join("%3", "%3", v1::PaneEdge::Left)
        )
        .contains("to itself")
    );
    assert!(
        refusal(
            v1::TmuxActionKind::JoinPane,
            join("%2", "%4", v1::PaneEdge::Unspecified)
        )
        .contains("explicit edge")
    );
    assert!(
        refusal(
            v1::TmuxActionKind::JoinPane,
            join("%4", "%1", v1::PaneEdge::Right)
        )
        .contains("would close the workspace")
    );
    assert!(
        refusal(
            v1::TmuxActionKind::JoinPane,
            join("%2", "%9", v1::PaneEdge::Right)
        )
        .contains("target pane no longer exists")
    );

    let break_out = |source: &str, target: &str| v1::TmuxAction {
        pane_id: source.into(),
        target_session_id: target.into(),
        ..move_action(v1::TmuxActionKind::BreakPane)
    };
    // Breaking out into the pane's own workspace is a new tab there.
    validate_targets(
        v1::TmuxActionKind::BreakPane,
        &break_out("%3", "$1"),
        &snapshot,
    )
    .unwrap();
    validate_targets(
        v1::TmuxActionKind::BreakPane,
        &break_out("%3", "$2"),
        &snapshot,
    )
    .unwrap();
    assert!(refusal(v1::TmuxActionKind::BreakPane, break_out("%2", "$2")).contains("only pane"));

    // `@2` also linked as the only window of `$3`: any move of it could empty
    // `$3`, whichever session the counts were read from.
    let mut linked = snapshot.clone();
    linked.sessions.push(session("$3", "three", 2));
    let mut link = window("@2", 0, true);
    link.session_id = "$3".into();
    linked.windows.push(link);
    let mut linked_pane = pane("%2", "@2", true);
    linked_pane.session_id = "$3".into();
    linked.panes.push(linked_pane);
    for (kind, action) in [
        (
            v1::TmuxActionKind::MoveWindow,
            move_window("$1", "@2", "$2"),
        ),
        (
            v1::TmuxActionKind::JoinPane,
            join("%2", "%4", v1::PaneEdge::Left),
        ),
        (v1::TmuxActionKind::BreakPane, break_out("%2", "$2")),
    ] {
        assert!(
            validate_targets(kind, &action, &linked)
                .unwrap_err()
                .to_string()
                .contains("more than one workspace"),
            "{kind:?}"
        );
    }
}

#[test]
fn moves_are_judged_on_where_the_window_or_pane_landed() {
    let before = move_topology();
    let judge = |kind, action: &v1::TmuxAction, result: &v1::TmuxActionResult, after| {
        action_postcondition(kind, action, result, &before, after)
    };

    let moved = v1::TmuxAction {
        session_id: "$1".into(),
        window_id: "@2".into(),
        target_session_id: "$2".into(),
        ..move_action(v1::TmuxActionKind::MoveWindow)
    };
    let mut after = before.clone();
    after.windows[1].session_id = "$2".into();
    after.panes[1].session_id = "$2".into();
    let result = v1::TmuxActionResult::default();
    assert!(judge(
        v1::TmuxActionKind::MoveWindow,
        &moved,
        &result,
        &after
    ));
    assert!(!judge(
        v1::TmuxActionKind::MoveWindow,
        &moved,
        &result,
        &before
    ));

    // `%2` joins `@3` on `%4`'s left; every edge reads back as a side.
    let join = |edge: v1::PaneEdge| v1::TmuxAction {
        pane_id: "%2".into(),
        target_pane_id: "%4".into(),
        pane_edge: edge.into(),
        ..move_action(v1::TmuxActionKind::JoinPane)
    };
    let mut after = before.clone();
    after.windows.retain(|item| item.id != "@2");
    let joined = after.panes.iter_mut().find(|item| item.id == "%2").unwrap();
    joined.window_id = "@3".into();
    joined.session_id = "$2".into();
    joined.active = false;
    let target = after.panes.iter_mut().find(|item| item.id == "%4").unwrap();
    target.left = 41;
    assert!(judge(
        v1::TmuxActionKind::JoinPane,
        &join(v1::PaneEdge::Left),
        &result,
        &after
    ));
    assert!(!judge(
        v1::TmuxActionKind::JoinPane,
        &join(v1::PaneEdge::Right),
        &result,
        &after
    ));
    assert!(!judge(
        v1::TmuxActionKind::JoinPane,
        &join(v1::PaneEdge::Left),
        &result,
        &before
    ));
    // Joining from elsewhere never takes focus from the pane you were in.
    let mut stole_focus = after.clone();
    for item in &mut stole_focus.panes {
        if item.id == "%2" || item.id == "%4" {
            item.active = item.id == "%2";
        }
    }
    assert!(!judge(
        v1::TmuxActionKind::JoinPane,
        &join(v1::PaneEdge::Left),
        &result,
        &stole_focus
    ));

    // Rearranged inside `@1`: the active `%1` moves below `%3` and keeps focus.
    let rearrange = v1::TmuxAction {
        pane_id: "%1".into(),
        target_pane_id: "%3".into(),
        pane_edge: v1::PaneEdge::Bottom.into(),
        ..move_action(v1::TmuxActionKind::JoinPane)
    };
    let mut after = before.clone();
    for item in &mut after.panes {
        match item.id.as_str() {
            "%1" => (item.left, item.top) = (0, 21),
            "%3" => (item.left, item.top) = (0, 0),
            _ => {}
        }
    }
    assert!(judge(
        v1::TmuxActionKind::JoinPane,
        &rearrange,
        &result,
        &after
    ));
    let mut lost_focus = after.clone();
    for item in &mut lost_focus.panes {
        if item.window_id == "@1" {
            item.active = item.id == "%3";
        }
    }
    assert!(!judge(
        v1::TmuxActionKind::JoinPane,
        &rearrange,
        &result,
        &lost_focus
    ));

    // `%3` leaves `@1` for a new `@4` in `$2`, alone.
    let broken = v1::TmuxAction {
        pane_id: "%3".into(),
        target_session_id: "$2".into(),
        ..move_action(v1::TmuxActionKind::BreakPane)
    };
    let created = v1::TmuxActionResult {
        window_id: "@4".into(),
        ..Default::default()
    };
    let mut after = before.clone();
    let mut new_window = window("@4", 1, false);
    new_window.session_id = "$2".into();
    after.windows.push(new_window);
    let moved_pane = after.panes.iter_mut().find(|item| item.id == "%3").unwrap();
    moved_pane.window_id = "@4".into();
    moved_pane.session_id = "$2".into();
    assert!(judge(
        v1::TmuxActionKind::BreakPane,
        &broken,
        &created,
        &after
    ));
    assert!(!judge(
        v1::TmuxActionKind::BreakPane,
        &broken,
        &created,
        &before
    ));
}

#[test]
fn ordinary_client_undo_never_reports_false_success() {
    let before = topology();
    assert!(!action_postcondition(
        v1::TmuxActionKind::RenameWindow,
        &v1::TmuxAction {
            window_id: "@1".into(),
            name: "renamed".into(),
            ..Default::default()
        },
        &Default::default(),
        &before,
        &before,
    ));
    let mut focus_undone = before.clone();
    focus_undone.panes[0].active = false;
    assert!(!action_postcondition(
        v1::TmuxActionKind::FocusPane,
        &v1::TmuxAction {
            pane_id: "%1".into(),
            ..Default::default()
        },
        &v1::TmuxActionResult {
            session_id: "$1".into(),
            window_id: "@1".into(),
            pane_id: "%1".into(),
            ..Default::default()
        },
        &before,
        &focus_undone,
    ));
    assert!(!action_postcondition(
        v1::TmuxActionKind::ResizePaneRight,
        &v1::TmuxAction {
            pane_id: "%1".into(),
            ..Default::default()
        },
        &Default::default(),
        &before,
        &before,
    ));
    assert!(!action_postcondition(
        v1::TmuxActionKind::ZoomPane,
        &v1::TmuxAction {
            pane_id: "%1".into(),
            zoomed: true,
            ..Default::default()
        },
        &Default::default(),
        &before,
        &before,
    ));
}

#[test]
fn a_window_rename_locks_the_name_before_setting_it() {
    let mut command = std::process::Command::new("tmux");
    add_user_rename(&mut command, "@1", "Release notes");
    let arguments: Vec<_> = command
        .get_args()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        arguments,
        [
            "set-option",
            "-w",
            "-t",
            "@1",
            "@muxflow-name-locked",
            "1",
            ";",
            "rename-window",
            "-t",
            "@1",
            "Release notes",
        ]
    );
}

/// A window linked into two sessions lists its pane under each, and a focus
/// goes to the one in the session the caller named.
#[test]
fn a_focus_targets_the_pane_in_the_session_it_names() {
    let mut snapshot = topology();
    snapshot.panes.push(tmux_control::Pane {
        session_id: "$2".into(),
        ..pane("%2", "@2", true)
    });
    let target = |session: &str| {
        focus_target(
            &snapshot,
            &v1::TmuxAction {
                session_id: session.into(),
                pane_id: "%2".into(),
                ..Default::default()
            },
        )
        .map(|pane| pane.session_id.clone())
    };
    assert_eq!(target("$2").as_deref(), Some("$2"));
    assert_eq!(target("$1").as_deref(), Some("$1"));
    assert_eq!(target("").as_deref(), Some("$1"), "named none");
    assert_eq!(target("$9"), None, "the pane left the requested session");
    let moved = v1::TmuxAction {
        session_id: "$1".into(),
        window_id: "@1".into(),
        pane_id: "%2".into(),
        ..Default::default()
    };
    assert!(focus_target(&snapshot, &moved).is_none());
    let gone = v1::TmuxAction {
        pane_id: "%9".into(),
        ..Default::default()
    };
    assert!(focus_target(&snapshot, &gone).is_none());
}

#[test]
fn focusing_in_the_shown_window_only_selects_the_pane() {
    let mut snapshot = topology();
    snapshot.windows.insert(
        0,
        tmux_control::Window {
            session_id: "$2".into(),
            ..window("@1", 0, false)
        },
    );
    let mut command = std::process::Command::new("tmux");
    configure_focus_pane(&mut command, &snapshot, &snapshot.panes[0]);
    assert!(command.get_args().eq(["select-pane", "-t", "%1"]));
}

/// A tmux server of the test's own, on a private socket, with `/bin/sh` and
/// a scratch home so no profile of the user's runs in its panes.
struct PrivateTmux {
    socket: String,
    home: tempfile::TempDir,
}

impl PrivateTmux {
    fn new(name: &str) -> Self {
        Self {
            socket: format!("ade-{name}-{}", std::process::id()),
            home: tempfile::tempdir().unwrap(),
        }
    }

    fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new("tmux");
        command
            .args(["-L", &self.socket, "-f", "/dev/null"])
            .env_remove("TMUX")
            .env("SHELL", "/bin/sh")
            .env("HOME", self.home.path());
        command
    }

    fn run(&self, arguments: &[&str]) -> String {
        let output = self
            .command()
            .args(arguments)
            .output()
            .expect("tmux must be installed for this test");
        assert!(
            output.status.success(),
            "tmux {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn show(&self, target: &str, format: &str) -> String {
        self.run(&["display-message", "-p", "-t", target, format])
    }
}

impl Drop for PrivateTmux {
    fn drop(&mut self) {
        let _ = self.command().arg("kill-server").output();
    }
}

/// tmux on a private socket, for what only tmux decides: one focus, with no
/// selection before it, leaves the pane's workspace on the pane's window and
/// the pane active there.
#[test]
fn a_lone_focus_selects_the_window_of_a_pane_in_another_workspace() {
    let tmux = PrivateTmux::new("focus-test");
    tmux.run(&["new-session", "-d", "-s", "here"]);
    tmux.run(&["new-session", "-d", "-s", "there"]);
    // The first pane of `there`'s first window, which a split leaves inactive
    // and a newer window takes off screen.
    let target = tmux.show("there:", "#{pane_id}");
    tmux.run(&["split-window", "-t", &target]);
    tmux.run(&["new-window", "-t", "there:"]);
    let session = tmux.show(&target, "#{session_id}");
    let window = tmux.show(&target, "#{window_id}");
    let shown = |session: &str| tmux.show(&format!("{session}:"), "#{window_id}");
    assert_ne!(shown(&session), window);
    assert_eq!(tmux.show(&target, "#{pane_active}"), "0");

    let mut command = tmux.command();
    configure_focus_pane(
        &mut command,
        &tmux_control::discover_with_socket_name(&tmux.socket).unwrap(),
        &tmux_control::Pane {
            id: target.clone(),
            session_id: session.clone(),
            ..pane("", &window, false)
        },
    );
    assert!(command.status().unwrap().success());

    assert_eq!(shown(&session), window);
    assert_eq!(tmux.show(&target, "#{pane_active}"), "1");
}
