//! The automation editor dialog, drawn in the app's window against a host that
//! lists no automations.

use std::{collections::HashSet, rc::Rc, time::Duration};

use chrono::NaiveDate;
use desktop_core::connection::automation::AutomationCommand;
use futures::future::{BoxFuture, FutureExt};
use gpui_kit::{
    AppContext, HeadlessAppContext,
    test::{TestQueryExt, TestWindowExt},
};
use muxflow_gpui::automations::{
    Automations,
    panel::{AutomationTransport, AutomationsPanel, PanelHost},
};
use serde_json::{Value, json};

struct Host;

impl AutomationTransport for Host {
    fn request(
        &self,
        _: String,
        command: AutomationCommand,
    ) -> BoxFuture<'static, Result<Value, String>> {
        let answer = match command.action.as_str() {
            "list" => Ok(json!({
                "automations": [], "fileError": "", "generation": "g1", "stateDir": "/state",
            })),
            action => Err(format!("{action} is not scripted")),
        };
        async move { answer }.boxed()
    }
}

pub fn run(theme: &str) {
    let dir = tempfile::tempdir().unwrap();
    let state = super::write_state(dir.path(), theme, 1.0);
    let mut cx: HeadlessAppContext = super::context(&state);
    let today = NaiveDate::from_ymd_opt(2026, 10, 13).unwrap();
    let panel = cx.update(|cx| {
        let panel = cx.new(|_| AutomationsPanel::new(Rc::new(Host), Rc::new(move || (0, today))));
        cx.set_global(Automations {
            panel: panel.clone(),
        });
        panel
    });
    let handle = super::open(&mut cx, 1280., 800.);
    cx.update(|cx| {
        panel.update(cx, |panel, cx| {
            panel.set_hosts(
                vec![PanelHost {
                    profile_id: "local".into(),
                    label: "omarchy".into(),
                    client_id: Some("client".into()),
                    server_identity: Some("tmux".into()),
                    panes: HashSet::new(),
                    start_directory: Some("~/dev".into()),
                }],
                "local".into(),
                cx,
            );
        })
    });
    cx.run_until_parked();
    cx.update(|cx| panel.update(cx, |panel, cx| panel.open_editor(None, cx)));
    // Past the dialog's entrance animation.
    cx.advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    let frame = cx.capture_screenshot(handle).expect("offscreen rendering");
    save!(frame, format!("automation-editor-{theme}"));

    // The prompt's right border is drawn like its left one, not hidden under
    // the scrollbar's track. The headless renderer draws at 2x.
    let prompt = cx
        .update_window(handle, |_, window, _| {
            window.find_by_label("Prompt").bounds()
        })
        .unwrap();
    let (left, right) = (f32::from(prompt.left()), f32::from(prompt.right()));
    let px = |x: f32| (x * 2.) as u32;
    let at = |x: u32, y: f32| frame.get_pixel(x, px(y)).0;
    let row = f32::from(prompt.center().y);
    let inside = at(px(f32::from(prompt.center().x)), row);
    // A few pixels either side of each edge, since the border may sit just outside.
    let near = |x: f32, y: f32| (px(x) - 6..px(x) + 6).map(|x| at(x, y)).collect::<Vec<_>>();
    // Neither the field's fill nor the dialog's, outside it.
    let fill = at(px(left - 8.), row);
    let border = *near(left, row)
        .iter()
        .find(|pixel| **pixel != inside && **pixel != fill)
        .expect("the prompt's left border");
    let edge = near(right, row);
    assert!(
        edge.contains(&border),
        "{theme}: the prompt's right border is hidden ({border:?} not in {edge:?})"
    );

    // The focused name field's ring shows on both sides, as it does above it.
    // Every field shares the prompt's left and right edges.
    let name = cx
        .update_window(handle, |_, window, _| window.find_by_label("Name").bounds())
        .unwrap();
    let (x, row) = (px(f32::from(name.center().x)), f32::from(name.center().y));
    // Down from the dialog above it to the ring's top edge, then a pixel in.
    let top = px(f32::from(name.top()) - 15.);
    let ring_top = (top..px(row))
        .find(|y| frame.get_pixel(x, *y).0 != fill)
        .expect("the name field's ring");
    let ring = frame.get_pixel(x, ring_top + 1).0;
    for (side, pixels) in [
        (
            "left",
            (px(left - 5.)..px(left))
                .map(|x| at(x, row))
                .collect::<Vec<_>>(),
        ),
        (
            "right",
            (px(right)..px(right + 5.)).map(|x| at(x, row)).collect(),
        ),
    ] {
        assert!(
            pixels.contains(&ring),
            "{theme}: the name field's ring is cut off on the {side} ({ring:?} not in {pixels:?})"
        );
    }
}
