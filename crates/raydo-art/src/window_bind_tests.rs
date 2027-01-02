//! Every test feeds real guest probe lines, real `IWindowSession` calls and real
//! C1 buffer transactions to `wait_for_settled_observation`. A blocked state is
//! checked first (the wait must end without a bind and name the reason), then
//! the missing event is applied and the same action must bind.

use super::*;

#[path = "../../raydo-services/tests/support/c1_rig.rs"]
#[allow(dead_code)]
mod c1_rig;

use raydo_parcel::BinderId;
use raydo_services::window_bind::{
    FOREGROUND_CHANGED, WINDOW_FRAME_BEHIND, WINDOW_OPENED_SINCE, WINDOW_UNDRAWN,
};
use c1_rig::{buffered, connect, transaction, Buf, Rig};

const BOTH: [SettleMode; 2] = [SettleMode::Fast, SettleMode::Strict];

/// One app window: the guest's own draw state, plus its C1 layers.
#[derive(Clone)]
struct Window {
    id: u64,
    root: BinderId,
    layer: i32,
    ui: (BinderId, i32),
    content: &'static str,
    queued: u64,
    replaced: usize,
    pending: bool,
    surface_ns: i64,
}

/// The state an action starts from, as the input path captures it.
struct Action {
    generation: u64,
    seq: u64,
    baseline: Option<ProbeSample>,
    publish_ms: u64,
    removal: Option<(BinderId, u64)>,
}

struct Scene {
    rig: Rig,
    live: raydo_services::registry::LiveHandles,
    probes: Arc<std::sync::Mutex<ProbeState>>,
    child: std::process::Child,
    cgroup: crate::cgroup::RunCgroup,
    pool: SecondaryPool,
    seq: u64,
    draws: u64,
    draw_ms: u64,
    token: u64,
}

impl Drop for Scene {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn empty_pool(live: &raydo_services::registry::LiveHandles) -> SecondaryPool {
    let none = PathBuf::new();
    let shared = SecondaryShared {
        shared_mounts: None,
        root: ArtRoot {
            repo_root: none.clone(),
            sysroot: none.clone(),
            data: none.clone(),
            modules: Vec::new(),
        },
        image: None,
        art_boot: None,
        substrate: none.clone(),
        art_shim: none.clone(),
        driver: none.clone(),
        guest_dex: none.clone(),
        gralloc: none.clone(),
        sockets: none.clone(),
        listeners: raydo_binder_peer::AuthorizedListeners::new().expect("listeners"),
        overlays: String::new(),
        resume_ms: 0,
        geometry: ["", "", "", "", ""].map(|key| (key.to_string(), 0)),
        screen_layout: 0,
        animations: "on",
        theme: "light",
        live_probe: false,
        session_apks: Vec::new(),
        keystore_env: None,
        control_session: String::new(),
        rotation: Arc::new(AtomicU8::new(0)),
        media_bridge: None,
        session_props: None,
        app_data: none.clone(),
        app_stage: none.clone(),
        app_installed: none.clone(),
        net_session: None,
        net_join_token_file: None,
        net_join_token_cache: Arc::new(Mutex::new(None)),
        relay_root: none.clone(),
        webview_dir: none.clone(),
        locale: Arc::clone(&live.locale),
        wms: Arc::clone(&live.wms),
    };
    SecondaryPool::new(
        Vec::new(),
        shared,
        Arc::clone(&live.atms),
        Arc::clone(&live.intents),
        "dev.acos.fixtures.app".to_string(),
        None,
        none.clone(),
        none,
        None,
    )
}

impl Scene {
    fn new() -> Self {
        let mut host = raydo_services::ServiceHost::new();
        let live = raydo_services::registry::install_with_handles(&mut host);
        let rig = connect(host, Arc::clone(&live.compositor));
        let probes = Arc::new(std::sync::Mutex::new(ProbeState {
            top_process: Arc::clone(&live.top_process),
            ..ProbeState::default()
        }));
        Self {
            pool: empty_pool(&live),
            rig,
            live,
            probes,
            child: Command::new("sleep").arg("600").spawn().expect("sleep"),
            cgroup: crate::cgroup::RunCgroup::idle_for_test(),
            seq: 0,
            draws: 0,
            draw_ms: 0,
            token: 0x100,
        }
    }

    /// A session of Guest App Process `tag`.
    fn session(&self, tag: u32) -> u64 {
        let mut wms = self.live.wms.lock().unwrap();
        let session = wms.allocate_session();
        wms.record_session_process(session, tag);
        session
    }

    /// `addToDisplay` + `relayout` + the BLAST child: a window that has not drawn.
    fn open(&mut self, session: u64, name: &str) -> Window {
        self.open_type(session, name, 2)
    }

    fn open_type(&mut self, session: u64, name: &str, type_: i32) -> Window {
        self.token += 1;
        let mut params = raydo_wm::codec::LayoutParams::application("dev.acos.fixtures.app", name);
        params.type_ = type_;
        let (id, root, layer) = {
            let mut wms = self.live.wms.lock().unwrap();
            let id = wms
                .add_to_display_as_user_for(session, BinderId(self.token), params.clone(), 0)
                .expect("addToDisplay")
                .window;
            let mut surface = wms
                .relayout_for(session, id, params, -1)
                .expect("relayout")
                .surface;
            let binding = wms
                .bind_surface_layer(&mut surface, &self.live.compositor)
                .expect("a layer is bound");
            wms.publish_layer_placement(binding, id, &self.live.compositor);
            (id, binding.handle, binding.layer_id as i32)
        };
        Window {
            id,
            root,
            layer,
            ui: self.rig.create_surface("bbq-wrapper", Some(root)),
            content: "visible",
            queued: 0,
            replaced: 0,
            pending: true,
            surface_ns: 0,
        }
    }

    fn store(&mut self, layer: (BinderId, i32), frame: u64) {
        let mut buffer = Buf::solid(8, 8, 8, 0x77_0000_0000 + self.draws, [9, 9, 9, 255]);
        buffer.frame = frame;
        self.rig
            .apply(&mut transaction(&[buffered(layer.0, layer.1, 1, &buffer)]));
    }

    /// The app draws `window`: the pending tree is now in its next buffer.
    fn draw(&mut self, window: &mut Window) {
        self.draw_with_color(window, [9, 9, 9, 255]);
    }

    fn draw_with_color(&mut self, window: &mut Window, rgba: [u8; 4]) {
        window.queued += 1;
        window.pending = false;
        self.draws += 1;
        self.draw_ms = host_ms();
        let mut buffer = Buf::solid(8, 8, 8, 0x77_0000_0000 + self.draws, rgba);
        buffer.frame = window.queued;
        self.rig
            .apply(&mut transaction(&[buffered(window.ui.0, window.ui.1, 1, &buffer)]));
    }

    fn close(&mut self, window: &Window) {
        let mut wms = self.live.wms.lock().unwrap();
        wms.destroy_surface_layer(window.id, &self.live.compositor);
        let session = wms.session_of_window(window.id).expect("open window");
        wms.remove_for(session, window.id).expect("remove");
    }

    /// One guest probe line of process `tag` whose tree is `tree`.
    fn sample(&mut self, tag: u32, tree: &str, windows: &[&Window]) {
        let draws: Vec<_> = windows
            .iter()
            .map(|w| {
                serde_json::json!({"layer": w.layer, "content": w.content, "queued": w.queued,
                    "pending": w.pending, "replaced": w.replaced, "surface_ns": w.surface_ns})
            })
            .collect();
        let walk = raydo_services::display_events::now_ns();
        self.line(tag, tree, serde_json::json!({"walk_ns": walk, "window_draws": draws}));
    }

    fn line(&mut self, tag: u32, tree: &str, mut line: serde_json::Value) {
        self.seq += 1;
        let map = line.as_object_mut().unwrap();
        map.insert("seq".into(), self.seq.into());
        map.insert("time".into(), host_ms().into());
        map.insert("process_tag".into(), tag.into());
        map.insert("windows".into(), serde_json::json!([]));
        map.insert("tree".into(), serde_json::json!({"nodes": [{"id": tree}]}));
        map.insert(
            "settle".into(),
            serde_json::json!({"settled": true, "pending": [], "draw_ms": self.draw_ms,
                "draw_seq": self.draws}),
        );
        drain_stdout_lines(
            std::io::Cursor::new(format!("RAYDOPROBE {line}\n").into_bytes()),
            4096,
            Arc::clone(&self.probes),
            Some(Arc::clone(&self.live.compositor)),
            tag,
        );
    }

    /// Take the baseline, as the input path does before it publishes.
    fn act(&self) -> Action {
        let baseline = latest_probe(&self.probes);
        Action {
            generation: latest_generation(&self.live),
            seq: baseline.as_ref().map_or(0, |sample| sample.seq),
            baseline,
            publish_ms: host_ms(),
            removal: None,
        }
    }

    fn settle(&mut self, mode: SettleMode, action: &Action) -> SettleEnd {
        self.settle_for(mode, action, Duration::from_millis(400))
    }

    fn settle_for(&mut self, mode: SettleMode, action: &Action, timeout: Duration) -> SettleEnd {
        wait_for_settled_observation(
            &mut self.child,
            &mut self.cgroup,
            &self.live,
            &self.probes,
            &mut SettleContext {
                guest_stdin: &mut None,
                secondary: &mut self.pool,
                pending_spawns: None,
            },
            Instant::now() + timeout,
            action.generation,
            action.seq,
            None,
            mode,
            action.baseline.clone(),
            action.publish_ms,
            None,
            None,
            action.removal,
            None,
        )
    }

    /// The wait must end without a bind and say why.
    fn blocked(&mut self, mode: SettleMode, action: &Action, reason: &str) {
        match self.settle(mode, action) {
            SettleEnd::Timeout { timing, .. } => {
                assert_eq!(timing.reason.as_deref(), Some(reason), "{}", mode.as_str());
            }
            SettleEnd::Settled(settled) => panic!(
                "{} bound tree {} by {} at C1 generation {}",
                mode.as_str(),
                settled.probe.tree,
                settled.timing.bound,
                settled.generation
            ),
            _ => panic!("the guest did not run"),
        }
    }

    /// The wait must bind the tree `tree`.
    fn binds(&mut self, mode: SettleMode, action: &Action, tree: &str) {
        match self.settle(mode, action) {
            SettleEnd::Settled(settled) => {
                assert_eq!(settled.probe.tree["nodes"][0]["id"], tree, "{}", mode.as_str());
            }
            SettleEnd::Timeout { timing, .. } => {
                panic!("{} did not bind {tree}: {:?}", mode.as_str(), timing.reason)
            }
            _ => panic!("the guest did not run"),
        }
    }

    /// Activity A, drawn and sampled.
    fn first_screen(&mut self, session: u64) -> Window {
        let mut a = self.open(session, "A");
        self.draw(&mut a);
        self.sample(0, "a", &[&a]);
        a
    }
}

#[test]
fn a_cached_baseline_is_captured_again_when_c1_moved_on() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    let mut cache = None;
    let (first, _, _, first_gen) =
        action_baseline(&s.live, &s.probes, &mut cache, SettleMode::Strict);
    assert_eq!(first, Some(cache.expect("cached baseline").1));
    s.draw_with_color(&mut a, [200, 10, 10, 255]);
    let (second, _, _, second_gen) =
        action_baseline(&s.live, &s.probes, &mut cache, SettleMode::Strict);
    assert!(second_gen > first_gen);
    assert_ne!(second, first);
    let expected = s
        .live
        .compositor
        .lock()
        .unwrap()
        .capture_latest()
        .map(|frame| frame.pixel_hash);
    assert_eq!(second, expected);
    assert_eq!(
        cache.map(|(revision, _)| revision),
        Some(composite_revision(&s.live))
    );
}

/// A toast that vanishes stores no buffer. The picture from before must not be
/// the baseline of the next action, or a no-op tap would "change" the screen.
#[test]
fn a_window_that_vanished_is_not_in_the_next_baseline() {
    let mut s = Scene::new();
    let app = s.session(0);
    s.first_screen(app);
    let mut cache = None;
    let (plain, _, _, _) = action_baseline(&s.live, &s.probes, &mut cache, SettleMode::Strict);
    let mut toast = s.open_type(app, "Toast", 2005);
    s.draw_with_color(&mut toast, [200, 10, 10, 255]);
    let (shown, _, _, stores) =
        action_baseline(&s.live, &s.probes, &mut cache, SettleMode::Strict);
    assert_ne!(shown, plain);

    s.close(&toast);
    let (fast, _, _, _) = action_baseline(&s.live, &s.probes, &mut cache, SettleMode::Fast);
    assert_eq!(fast, None, "fast takes no capture, so it knows no hash");
    let (after, _, _, stores_after) =
        action_baseline(&s.live, &s.probes, &mut cache, SettleMode::Strict);
    assert_eq!(stores_after, stores, "no buffer was stored");
    assert_eq!(after, plain);
    assert_eq!(pixels_changed_since(&s.live, after), Some(false));
}

#[test]
fn the_live_view_shows_a_window_that_vanished_and_skips_an_unmoved_screen() {
    let mut s = Scene::new();
    let app = s.session(0);
    s.first_screen(app);
    let mut toast = s.open_type(app, "Toast", 2005);
    s.draw_with_color(&mut toast, [200, 10, 10, 255]);
    let source = live_view_source(
        Arc::clone(&s.live.compositor),
        Arc::new(std::sync::OnceLock::new()),
    );
    let shown = source().expect("the first picture");
    assert!(source().is_none(), "nothing moved");
    s.close(&toast);
    let gone = source().expect("the picture without the toast");
    assert!(gone.seq > shown.seq);
    assert_eq!(gone.generation, shown.generation, "no buffer was stored");
    assert_ne!(gone.rgba, shown.rgba);
}

#[test]
fn an_unmoved_screen_keeps_the_captured_baseline() {
    let mut s = Scene::new();
    let app = s.session(0);
    s.first_screen(app);
    let mut cache = Some((composite_revision(&s.live), 42));
    for mode in BOTH {
        let (hash, _, _, _) = action_baseline(&s.live, &s.probes, &mut cache, mode);
        assert_eq!(hash, Some(42), "no new capture: {}", mode.as_str());
    }
}

fn pip_rule(goal: PipGoal, pinned: &Window) -> PipRule {
    PipRule {
        pinned: 0,
        windows: vec![pinned.id],
        goal,
        mode: SettleMode::Strict,
        walk_floor_ns: raydo_services::display_events::now_ns(),
        publish_ms: host_ms(),
        min_seq: 0,
        removed: false,
    }
}

impl Scene {
    fn settle_pip(&mut self, rule: PipRule) -> PipSettle {
        settle_host_pip(
            &self.live,
            &self.probes,
            &mut self.child,
            &mut SettleContext {
                guest_stdin: &mut None,
                secondary: &mut self.pool,
                pending_spawns: None,
            },
            rule,
            Instant::now() + Duration::from_millis(120),
        )
        .unwrap_or_else(|status| panic!("the guest did not run: {status}"))
    }
}

#[test]
fn a_pip_action_is_not_settled_before_the_app_reacts() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    let mut cache = None;
    let (before, _, _, _) = action_baseline(&s.live, &s.probes, &mut cache, SettleMode::Strict);
    std::thread::sleep(Duration::from_millis(3));
    let rule = pip_rule(PipGoal::Reaction, &a);
    s.sample(0, "a", &[&a]);
    let early = s.settle_pip(rule);
    assert_eq!(early.reason.as_deref(), Some("no-draw-after-action"));

    let rule = pip_rule(PipGoal::Reaction, &a);
    std::thread::sleep(Duration::from_millis(3));
    s.draw_with_color(&mut a, [200, 10, 10, 255]);
    s.sample(0, "late", &[&a]);
    let late = s.settle_pip(rule);
    assert_eq!(late.reason, None);
    assert_eq!(late.sample.expect("a tree").tree["nodes"][0]["id"], "late");
    assert_ne!(late.frame.map(|frame| frame.change_hash), before);
}

#[test]
fn a_host_only_pip_gesture_binds_a_real_frame_with_no_draw() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    let rule = pip_rule(PipGoal::Frame, &a);
    let stale = s.settle_pip(rule);
    assert_eq!(
        stale.reason.as_deref(),
        Some("probe-floor"),
        "a tree from before the gesture"
    );

    let rule = pip_rule(PipGoal::Frame, &a);
    a.pending = true;
    s.sample(0, "a", &[&a]);
    let behind = s.settle_pip(rule);
    assert_eq!(behind.reason.as_deref(), Some(WINDOW_FRAME_BEHIND));

    let rule = pip_rule(PipGoal::Frame, &a);
    a.pending = false;
    s.sample(0, "a", &[&a]);
    let bound = s.settle_pip(rule);
    assert_eq!(bound.reason, None);
    assert!(bound.frame.is_some() && bound.sample.is_some());
}

#[test]
fn a_pip_close_settles_on_the_screen_below_the_removed_window() {
    let mut s = Scene::new();
    let app = s.session(0);
    let below = s.first_screen(app);
    let mut pinned = s.open(app, "P");
    s.draw(&mut pinned);
    s.sample(0, "both", &[&below, &pinned]);

    let rule = pip_rule(PipGoal::Removed, &pinned);
    s.sample(0, "both", &[&below, &pinned]);
    let early = s.settle_pip(rule);
    assert_eq!(early.reason.as_deref(), Some("window-not-removed"));

    s.close(&pinned);
    let mut rule = pip_rule(PipGoal::Removed, &pinned);
    rule.removed = true;
    s.sample(0, "below", &[&below]);
    let closed = s.settle_pip(rule);
    assert_eq!(closed.reason, None);
    assert_eq!(closed.sample.expect("a tree").tree["nodes"][0]["id"], "below");
}

#[test]
fn a_strict_timeout_without_a_baseline_reports_no_pixel_claim() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    let tap = s.act();
    let b = s.open(app, "B");
    s.draw(&mut a);
    s.sample(0, "b", &[&a, &b]);
    match s.settle_for(SettleMode::Strict, &tap, Duration::from_millis(80)) {
        SettleEnd::Timeout { timing, .. } => {
            assert_eq!(timing.reason.as_deref(), Some(WINDOW_UNDRAWN));
            assert_eq!(timing.pixels_changed, None);
        }
        SettleEnd::Settled(settled) => panic!(
            "bound tree by {} while B was undrawn",
            settled.timing.bound
        ),
        _ => panic!("the guest did not run"),
    }
}

#[test]
fn strict_wait_leaves_pixels_changed_to_the_returned_frame() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    let tap = s.act();
    s.draw(&mut a);
    s.sample(0, "a2", &[&a]);
    match s.settle(SettleMode::Strict, &tap) {
        SettleEnd::Settled(settled) => {
            assert_eq!(settled.timing.pixels_changed, None);
        }
        SettleEnd::Timeout { timing, .. } => {
            panic!("strict settle timed out: {:?}", timing.reason)
        }
        _ => panic!("the guest did not run"),
    }
}

#[test]
fn a_strict_result_after_the_deadline_is_a_timeout() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    let tap = s.act();
    s.draw(&mut a);
    s.sample(0, "a2", &[&a]);
    match s.settle_for(SettleMode::Strict, &tap, Duration::from_millis(26)) {
        SettleEnd::Timeout { timing, .. } => {
            assert_eq!(timing.bound, "timeout");
        }
        SettleEnd::Settled(settled) => panic!(
            "settled after the deadline via {} at {:?}",
            settled.timing.bound, settled.probe.tree
        ),
        _ => panic!("the guest did not run"),
    }
}

#[test]
fn a_failed_frame_check_is_never_settled_in_fast_observe() {
    let mut settle = serde_json::json!({
        "mode": "fast",
        "settled": true,
        "bound": "probe-fresh",
    });
    mark_frame_blocked(&mut settle, WINDOW_UNDRAWN);
    assert_eq!(settle["settled"], serde_json::json!(false));
    assert_eq!(settle["bound"], serde_json::json!("timeout"));
    assert_eq!(settle["frame_bound"], serde_json::json!(false));
    assert_eq!(settle["frame_block"], serde_json::json!(WINDOW_UNDRAWN));
    assert_eq!(settle["reason"], serde_json::json!(WINDOW_UNDRAWN));
}

#[test]
fn a_new_window_below_an_overlay_needs_its_own_frame() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let mut bubble = s.open_type(app, "Bubble", 2038);
        s.draw(&mut bubble);
        s.sample(0, "a", &[&a, &bubble]);
        let tap = s.act();
        let mut b = s.open(app, "B");
        s.draw(&mut a);
        s.sample(0, "b", &[&a, &b, &bubble]);
        s.blocked(mode, &tap, WINDOW_UNDRAWN);
        s.draw(&mut b);
        s.sample(0, "b", &[&a, &b, &bubble]);
        s.binds(mode, &tap, "b");
    }
}

#[test]
fn a_dialog_that_draws_first_does_not_prove_its_activity() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        let mut b = s.open(app, "B");
        let mut dialog = s.open(app, "Dialog of B");
        s.draw(&mut a);
        s.draw(&mut dialog);
        s.sample(0, "b", &[&a, &b, &dialog]);
        s.blocked(mode, &tap, WINDOW_UNDRAWN);
        s.draw(&mut b);
        s.sample(0, "b", &[&a, &b, &dialog]);
        s.binds(mode, &tap, "b");
    }
}

#[test]
fn a_window_that_android_never_draws_does_not_hold_the_reply() {
    for content in ["hidden", "empty"] {
        for mode in BOTH {
            let mut s = Scene::new();
            let app = s.session(0);
            let mut a = s.first_screen(app);
            let tap = s.act();
            let mut extra = s.open(app, "Extra");
            extra.content = content;
            s.draw(&mut a);
            s.sample(0, "a2", &[&a, &extra]);
            s.binds(mode, &tap, "a2");
        }
    }
}

/// An observe request binds only a sample newer than itself: repeat the newest
/// one under the next sequence number once the wait has started.
fn answer_the_entry_probe(s: &Scene) -> std::thread::JoinHandle<()> {
    let probes = Arc::clone(&s.probes);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        let mut state = probes.lock().unwrap();
        state.by_process.get_mut(&0).expect("sample").seq += 1;
    })
}

#[test]
fn strict_and_observe_do_not_bind_a_quiet_window_without_its_first_frame() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    let tap = s.act();
    let mut b = s.open(app, "B");
    s.draw(&mut a);
    s.sample(0, "b", &[&a, &b]);
    s.blocked(SettleMode::Strict, &tap, WINDOW_UNDRAWN);
    let observe = Action {
        generation: 0,
        seq: 0,
        baseline: None,
        publish_ms: 0,
        removal: None,
    };
    let guest = answer_the_entry_probe(&s);
    s.blocked(SettleMode::Strict, &observe, WINDOW_UNDRAWN);
    guest.join().unwrap();
    s.seq += 1;
    s.draw(&mut b);
    s.sample(0, "b", &[&a, &b]);
    let guest = answer_the_entry_probe(&s);
    s.binds(SettleMode::Strict, &observe, "b");
    guest.join().unwrap();
    s.binds(SettleMode::Strict, &tap, "b");
}

/// The block ends inside one wait: a second tree of B replaces the first one,
/// and only then C1 composites B.
#[test]
fn the_newest_tree_is_bound_after_a_block_ends() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        let mut b = s.open(app, "B");
        s.draw(&mut a);
        s.live.compositor.lock().unwrap().set_layer_hidden(b.root, true);
        s.draw(&mut b);
        s.sample(0, "b loading", &[&a, &b]);
        let (probes, compositor) = (Arc::clone(&s.probes), Arc::clone(&s.live.compositor));
        let guest = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            let mut state = probes.lock().unwrap();
            let sample = state.by_process.get_mut(&0).expect("sample");
            sample.seq += 1;
            sample.tree["nodes"][0]["id"] = "b loaded".into();
            drop(state);
            compositor.lock().unwrap().set_layer_hidden(b.root, false);
        });
        s.binds(mode, &tap, "b loaded");
        guest.join().unwrap();
    }
}

#[test]
fn a_window_drawn_after_the_sample_blocks_the_older_tree() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        s.draw(&mut a);
        s.sample(0, "a pressed", &[&a]);
        let mut b = s.open(app, "B");
        s.draw(&mut b);
        let seen = latest_generation(&s.live);
        for sample in s.probes.lock().unwrap().by_process.values_mut() {
            sample.generation = seen;
        }
        s.blocked(mode, &tap, WINDOW_OPENED_SINCE);
        s.sample(0, "b", &[&a, &b]);
        s.binds(mode, &tap, "b");
    }
}

#[test]
fn a_reshown_window_does_not_bind_its_old_buffer() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let mut panel = s.open(app, "Panel");
        s.draw(&mut panel);
        s.draw(&mut panel);
        panel.content = "hidden";
        s.sample(0, "a", &[&a, &panel]);
        let tap = s.act();
        panel.content = "visible";
        panel.pending = true;
        s.draw(&mut a);
        s.sample(0, "panel", &[&a, &panel]);
        s.blocked(mode, &tap, WINDOW_FRAME_BEHIND);

        panel.surface_ns = raydo_services::display_events::now_ns();
        panel.queued = 1;
        panel.pending = false;
        s.sample(0, "panel", &[&a, &panel]);
        s.blocked(mode, &tap, WINDOW_UNDRAWN);

        s.draws += 1;
        s.draw_ms = host_ms();
        s.store(panel.ui, 1);
        s.sample(0, "panel", &[&a, &panel]);
        s.binds(mode, &tap, "panel");
    }
}

/// A relayout after the last draw gives the window a new empty `Surface`, and
/// the framework redraws nothing: the last buffer stays on the screen.
#[test]
fn a_replaced_surface_without_a_redraw_keeps_the_last_frame() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        s.draw(&mut a);
        s.sample(0, "a", &[&a]);
        let split = s.act();

        a.ui = s.rig.create_surface("bbq-wrapper", Some(a.root));
        a.surface_ns = raydo_services::display_events::now_ns();
        a.queued = 1;
        a.pending = false;
        let drawn = a.ui;
        s.draws += 1;
        s.draw_ms = host_ms();
        a.ui = s.rig.create_surface("bbq-wrapper", Some(a.root));
        a.replaced = 1;
        s.sample(0, "a split", &[&a]);
        s.blocked(mode, &split, WINDOW_UNDRAWN);

        s.store(drawn, 1);
        s.sample(0, "a split", &[&a]);
        s.binds(mode, &split, "a split");

        a.queued = 0;
        a.replaced = 0;
        a.pending = true;
        s.sample(0, "a changed", &[&a]);
        s.blocked(mode, &split, WINDOW_UNDRAWN);
        a.surface_ns = raydo_services::display_events::now_ns();
        s.draw(&mut a);
        s.sample(0, "a changed", &[&a]);
        s.binds(mode, &split, "a changed");
    }
}

#[test]
fn a_replaced_surface_on_the_same_layer_keeps_the_last_frame() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        s.draw(&mut a);
        a.replaced = 1;
        s.sample(0, "same layer", &[&a]);
        s.binds(mode, &tap, "same layer");

        let next = s.act();
        a.queued += 1;
        s.sample(0, "newer draw not stored", &[&a]);
        s.blocked(mode, &next, WINDOW_FRAME_BEHIND);
    }
}

#[test]
fn a_window_without_a_recorded_draw_binds_its_newest_drawn_ui_layer() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.open(app, "A");
        let old = a.ui;
        s.draws += 1;
        s.draw_ms = host_ms();
        s.store(old, 1);

        a.ui = s.rig.create_surface("bbq-wrapper", Some(a.root));
        let newer = a.ui;
        let action = s.act();
        s.draws += 1;
        s.draw_ms = host_ms();
        s.store(newer, 1);

        a.ui = s.rig.create_surface("bbq-wrapper", Some(a.root));
        a.queued = 0;
        a.pending = false;
        a.replaced = 0;
        a.surface_ns = 0;
        s.sample(0, "a unknown draw", &[&a]);
        s.binds(mode, &action, "a unknown draw");

        let pending = s.act();
        a.pending = true;
        s.sample(0, "a unknown pending", &[&a]);
        s.blocked(mode, &pending, WINDOW_UNDRAWN);

        let mut none = Scene::new();
        let app = none.session(0);
        let mut w = none.open(app, "B");
        let action = none.act();
        w.queued = 0;
        w.pending = false;
        w.replaced = 0;
        w.surface_ns = 0;
        none.sample(0, "b unknown empty", &[&w]);
        none.blocked(mode, &action, WINDOW_UNDRAWN);
    }
}

#[test]
fn a_recreated_activity_needs_a_frame_of_the_new_tree() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        s.draw(&mut a);
        a.pending = true;
        s.sample(0, "a recreated", &[&a]);
        s.blocked(mode, &tap, WINDOW_FRAME_BEHIND);
        s.draw(&mut a);
        s.sample(0, "a recreated", &[&a]);
        s.binds(mode, &tap, "a recreated");
    }
}

#[test]
fn a_store_of_the_closing_window_does_not_prove_a_later_tree() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        let mut b = s.open(app, "B");
        s.draw(&mut b);
        b.pending = true;
        s.sample(0, "b loaded", &[&a, &b]);
        s.draw(&mut a);
        s.sample(0, "b loaded", &[&a, &b]);
        s.blocked(mode, &tap, WINDOW_FRAME_BEHIND);
        s.draw(&mut b);
        s.sample(0, "b loaded", &[&a, &b]);
        s.binds(mode, &tap, "b loaded");
    }
}

#[test]
fn a_surface_view_child_is_not_the_window_frame() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let a = s.first_screen(app);
        let tap = s.act();
        let mut b = s.open(app, "B");
        let bounds = s.rig.create_surface("Bounds for - B", Some(b.root));
        for parent in [b.root, bounds.0] {
            let video = s
                .rig
                .create_surface("SurfaceView[B](BLAST)", Some(parent));
            s.store(video, 7);
        }
        s.draws += 1;
        s.draw_ms = host_ms();
        s.sample(0, "b", &[&a, &b]);
        s.blocked(mode, &tap, WINDOW_UNDRAWN);
        s.draw(&mut b);
        s.sample(0, "b", &[&a, &b]);
        s.binds(mode, &tap, "b");
    }
}

#[test]
fn a_permission_dialog_of_another_process_binds_its_own_tree() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        s.draw(&mut a);
        s.sample(0, "a pressed", &[&a]);
        let controller = s.session(1);
        let mut dialog = s.open(controller, "GrantPermissions");
        s.draw(&mut dialog);
        s.live
            .top_process
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let seen = latest_generation(&s.live);
        if let Some(sample) = s.probes.lock().unwrap().latest.as_mut() {
            sample.generation = seen;
        }
        s.blocked(mode, &tap, FOREGROUND_CHANGED);
        s.sample(1, "permission", &[&dialog]);
        s.binds(mode, &tap, "permission");
    }
}

#[test]
fn a_sample_without_window_facts_never_binds() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        s.draw(&mut a);
        for facts in [
            serde_json::json!({}),
            serde_json::json!({"walk_ns": 1, "window_draws": [{"layer": a.layer}]}),
        ] {
            s.line(0, "a2", facts);
            s.blocked(mode, &tap, "window-draws-unreported");
        }
    }
}

#[test]
fn ordinary_actions_bind_at_once() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);

        let tap = s.act();
        s.draw(&mut a);
        s.sample(0, "a2", &[&a]);
        s.binds(mode, &tap, "a2");

        let tap = s.act();
        let mut dialog = s.open(app, "Dialog");
        s.draw(&mut dialog);
        s.sample(0, "dialog", &[&a, &dialog]);
        s.binds(mode, &tap, "dialog");

        let ime = s.session(2);
        let mut keyboard = s.open(ime, "InputMethod");
        s.draw(&mut keyboard);
        let key = s.act();
        s.draw(&mut dialog);
        s.sample(0, "typed", &[&a, &dialog]);
        s.binds(mode, &key, "typed");

        let mut back = s.act();
        let token = BinderId(dialog.id);
        let input = Arc::clone(s.live.input.state());
        input.lock().unwrap().register_window(token, "Dialog").expect("channel");
        back.removal = Some((token, s.live.input.removal_mark()));
        s.close(&dialog);
        assert!(input.lock().unwrap().remove(token));
        s.sample(0, "a2", &[&a]);
        s.binds(mode, &back, "a2");
    }
}

#[test]
fn an_app_that_only_animates_still_binds_in_fast() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    let tap = s.act();
    for frame in 0..3 {
        s.draw(&mut a);
        a.pending = true;
        s.sample(0, &format!("frame {frame}"), &[&a]);
    }
    s.blocked(SettleMode::Fast, &tap, WINDOW_FRAME_BEHIND);
    s.draw(&mut a);
    s.binds(SettleMode::Fast, &tap, "frame 2");
}

/// The reply reads C1 under the lock of the check: a dialog that closes after
/// the wait ended must block the read, not lend its tree to the pixels below.
#[test]
fn a_window_that_closes_after_the_wait_blocks_the_capture() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        let mut dialog = s.open(app, "Dialog");
        s.draw(&mut a);
        s.draw(&mut dialog);
        s.sample(0, "dialog", &[&a, &dialog]);
        let SettleEnd::Settled(settled) = s.settle(mode, &tap) else {
            panic!("{} did not bind the open dialog", mode.as_str());
        };
        let read = |s: &Scene| {
            read_bound(&s.live, &settled.probe, |state| state.latest_frame_metadata())
        };
        let (block, frame) = read(&s);
        assert_eq!(block, None);
        assert_eq!(frame.map(|f| f.layer_id), Some(dialog.ui.1));
        s.close(&dialog);
        assert_eq!(read(&s).0, Some(WINDOW_UNDRAWN), "{}", mode.as_str());
    }
}

/// Another process takes the foreground and draws while the reply waits for
/// C1. The check must use the foreground of the pixels it reads.
#[test]
fn a_foreground_change_during_the_lock_wait_blocks_the_capture() {
    for mode in BOTH {
        let mut s = Scene::new();
        let app = s.session(0);
        let mut a = s.first_screen(app);
        let tap = s.act();
        s.draw(&mut a);
        s.sample(0, "a pressed", &[&a]);
        let SettleEnd::Settled(settled) = s.settle(mode, &tap) else {
            panic!("{} did not bind the app", mode.as_str());
        };
        let other = s.session(1);
        let mut b = s.open(other, "Other");
        s.draw(&mut b);
        let (live, probe) = (&s.live, &settled.probe);
        let block = std::thread::scope(|scope| {
            let c1 = live.compositor.lock().unwrap();
            let reader = scope.spawn(|| read_bound(live, probe, |_| ()).0);
            while live.wms.try_lock().is_ok() {
                std::thread::yield_now();
            }
            live.top_process
                .store(1, std::sync::atomic::Ordering::Relaxed);
            drop(c1);
            reader.join().expect("reader")
        });
        assert_eq!(block, Some(FOREGROUND_CHANGED), "{}", mode.as_str());
    }
}

/// The windows of an ended process are gone, so C1 has no frame. That is the end
/// of the guest, not a frame that is still to come.
#[test]
fn an_ended_primary_process_is_told_from_a_missing_frame() {
    let s = Scene::new();
    let mut atms = s.live.atms.lock().unwrap();
    atms.attach_application_for(0, 1, 1, "dev.acos.fixtures.app");
    drop(atms);
    assert!(!primary_process_gone(&s.live));
    s.live.atms.lock().unwrap().process_died(0);
    assert!(primary_process_gone(&s.live));
}

/// A fast launch asks while its first draw is still on its way to C1.
#[test]
fn a_fast_launch_waits_for_the_frame_of_its_first_tree() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.open(app, "A");
    s.sample(0, "a", &[&a]);
    let mut ask = |await_frame, draw: bool| {
        let Scene { rig, child, cgroup, live, probes, pool, .. } = &mut s;
        let buffer = Buf::solid(8, 8, 8, 0x77_0000_0001, [9, 9, 9, 255]);
        std::thread::scope(|scope| {
            if draw {
                a.queued = 1;
                let ui = a.ui;
                scope.spawn(move || {
                    std::thread::sleep(Duration::from_millis(30));
                    rig.apply(&mut transaction(&[buffered(ui.0, ui.1, 1, &buffer)]));
                });
            }
            let end = wait_for_fast_tree(
                child,
                cgroup,
                live,
                probes,
                &mut SettleContext {
                    guest_stdin: &mut None,
                    secondary: pool,
                    pending_spawns: None,
                },
                Instant::now() + Duration::from_millis(if draw { 5_000 } else { 60 }),
                0,
                await_frame,
                false,
            );
            match end {
                FastTreeEnd::Ready(probe, read) => (probe.seq, read),
                _ => panic!("the sample is usable"),
            }
        })
    };
    assert!(ask(false, false).1.is_none(), "other fast trees do not wait");
    let (seq, missed) = ask(true, false);
    assert_eq!(missed.expect("read").0, Some(WINDOW_UNDRAWN));
    let (same, bound) = ask(true, true);
    let (block, frame) = bound.expect("read");
    assert_eq!((same, block), (seq, None));
    assert_eq!(frame.map(|f| f.frame_number), Some(1));
}

#[test]
fn a_timed_out_tree_waits_for_its_own_frame() {
    let mut s = Scene::new();
    let app = s.session(0);
    let mut a = s.first_screen(app);
    a.pending = true;
    s.sample(0, "spinner", &[&a]);
    let (_, block) = latest_probe_with_frame(&s.live, &s.probes).expect("a sample");
    assert_eq!(block, Some(WINDOW_FRAME_BEHIND), "no frame comes");

    let live = s.live.clone();
    let probes = Arc::clone(&s.probes);
    let waiter = std::thread::spawn(move || latest_probe_with_frame(&live, &probes));
    std::thread::sleep(Duration::from_millis(10));
    s.draw(&mut a);
    let (sample, block) = waiter.join().expect("waiter").expect("a sample");
    assert_eq!(block, None);
    assert_eq!(sample.tree["nodes"][0]["id"], "spinner");
}
